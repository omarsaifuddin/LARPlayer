//! Aero on its own DirectComposition layers (Windows), so the window's UI needn't redraw
//! for the bubbles to move: the wallpaper and the bubbles behind the UI on an underlay
//! beneath GPUI's visual, and the bubbles over album covers and the settings pane on an
//! overlay above it, each clipped to what it lies over.
//!
//! Both are lists of textured quads drawn the way GPUI draws images: straight alpha over
//! what's under, into premultiplied composition swap chains. A quad is the glass a panel
//! rendered (a texture on GPUI's device), the wallpaper, or a bubble's soap film.

mod composition;
mod films;

use crate::liquid_glass::d3d11 as d3d;
use anyhow::{Context, Result};
use gpui_renderer_d3d11::external;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::collections::HashMap;
use windows::Win32::{
    Foundation::{HWND, RECT},
    Graphics::{
        Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
        Direct3D11::*,
        Dxgi::{Common::*, *},
    },
};
use windows::core::Interface;

const SHADER: &str = r#"
cbuffer Quad : register(b0) { float4 rect; float4 uv; float4 opacity; float4 circle; };
struct V { float4 pos : SV_Position; float2 uv : TEXCOORD; };
V vertex(uint id : SV_VertexID) {
    float2 t = float2(id & 1, id >> 1);
    V v;
    v.pos = float4(lerp(rect.xy, rect.zw, t), 0, 1);
    v.uv = lerp(uv.xy, uv.zw, t);
    return v;
}
Texture2D tex : register(t0);
SamplerState linearSampler : register(s0);
float4 pixel(V v) : SV_Target {
    float4 c = tex.Sample(linearSampler, v.uv);
    c.a *= opacity.x;
    // Inside a round picture only, its edge as smooth as the picture's own.
    if (circle.z > 0) c.a *= saturate(circle.z - distance(v.pos.xy, circle.xy) + 0.5);
    return c;
}
"#;

/// What a quad shows.
pub enum Tex<'a> {
    /// A texture on GPUI's device, with a clear texel round its picture (a glass canvas).
    Padded(&'a ID3D11ShaderResourceView),
    /// A picture (BGRA, top row first) known by `key`, uploaded again when `stamp` changes,
    /// drawn edge to edge (the wallpaper).
    Picture { key: u64, stamp: usize, bgra: &'a image::RgbaImage },
    /// A bubble's soap film, `side` device pixels across, at `dim` (`aero::sprite`).
    Film { side: u32, dim: f32 },
}

/// A quad: `tex` over `rect` (logical x, y, w, h) at `opacity`, inside `clip` (logical
/// x0, y0, x1, y1) if any.
pub struct Quad<'a> {
    pub tex: Tex<'a>,
    pub rect: [f32; 4],
    pub opacity: f32,
    pub clip: Option<[f32; 4]>,
    /// And inside this circle (logical centre x, y and radius), if any.
    pub circle: Option<[f32; 3]>,
}

struct Chain {
    chain: IDXGISwapChain1,
    /// None only while its buffers are resized.
    rtv: Option<ID3D11RenderTargetView>,
}

pub struct Layers {
    hwnd: HWND,
    generation: u64,
    device: ID3D11Device,
    context: ID3D11DeviceContext1,
    state: ID3DDeviceContextState,
    under: Chain,
    over: Option<(Chain, external::Overlay)>,
    /// The overlay was last presented clear.
    over_clear: bool,
    pub size: (u32, u32),
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    blend: ID3D11BlendState,
    raster: ID3D11RasterizerState,
    constants: ID3D11Buffer,
    pictures: HashMap<u64, (usize, ID3D11ShaderResourceView, (u32, u32))>,
    films: HashMap<(u32, u32), (ID3D11ShaderResourceView, (u32, u32))>,
    soap: Option<films::Films>,
    wallpaper: Option<std::sync::Arc<image::RgbaImage>>,
    attached: bool,
    timing: Option<d3d::Timing>,
}

impl Drop for Layers {
    fn drop(&mut self) {
        if self.attached && self.current() {
            let _ = external::set_underlay(self.hwnd, None);
        }
    }
}

fn chain(device: &ID3D11Device, size: (u32, u32)) -> Result<Chain> {
    let (chain, rtv) = d3d::make_output(device, size)?;
    Ok(Chain { chain, rtv: Some(rtv) })
}

impl Layers {
    pub fn new(window: &gpui::Window, size: (u32, u32)) -> Result<Self> {
        let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window)?.as_raw() else {
            anyhow::bail!("missing HWND")
        };
        let hwnd = HWND(handle.hwnd.get() as _);
        let (device, c, generation) = external::device().context("no D3D11 renderer")?;
        let context: ID3D11DeviceContext1 = c.cast()?;
        // SAFETY: everything is made on GPUI's current device; creation copies the shader
        // bytes before they're dropped.
        unsafe {
            let mut state = None;
            device.cast::<ID3D11Device1>()?.CreateDeviceContextState(
                0,
                &[device.GetFeatureLevel()],
                D3D11_SDK_VERSION,
                &ID3D11Device1::IID,
                None,
                Some(&mut state),
            )?;
            let mut vs = None;
            device.CreateVertexShader(&d3d::compile(SHADER, "vertex", "vs_5_0")?, None, Some(&mut vs))?;
            let mut ps = None;
            device.CreatePixelShader(&d3d::compile(SHADER, "pixel", "ps_5_0")?, None, Some(&mut ps))?;
            let mut sampler = None;
            device.CreateSamplerState(
                &D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MaxLOD: f32::MAX,
                    ..Default::default()
                },
                Some(&mut sampler),
            )?;
            let mut raster = None;
            device.CreateRasterizerState(
                &D3D11_RASTERIZER_DESC {
                    FillMode: D3D11_FILL_SOLID,
                    CullMode: D3D11_CULL_NONE,
                    ScissorEnable: true.into(),
                    ..Default::default()
                },
                Some(&mut raster),
            )?;
            let mut constants = None;
            device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: 64,
                    Usage: D3D11_USAGE_DYNAMIC,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut constants),
            )?;
            Ok(Self {
                hwnd,
                generation,
                under: chain(&device, size)?,
                over: None,
                over_clear: false,
                size,
                vs: vs.context("no vertex shader")?,
                ps: ps.context("no pixel shader")?,
                sampler: sampler.context("no sampler")?,
                blend: d3d::blend(&device, D3D11_BLEND_ONE)?,
                raster: raster.context("no rasterizer")?,
                constants: constants.context("no constants")?,
                state: state.context("no context state")?,
                timing: d3d::Timing::enabled(&device, "aero layer"),
                device,
                context,
                pictures: HashMap::new(),
                films: HashMap::new(),
                soap: None,
                wallpaper: None,
                attached: false,
            })
        }
    }

    /// Whether GPUI's device is still the one these were made on.
    pub fn current(&self) -> bool {
        external::device().is_some_and(|(_, _, g)| g == self.generation)
    }

    pub fn resize(&mut self, size: (u32, u32)) -> Result<()> {
        if size == self.size {
            return Ok(());
        }
        // A composition chain resized in place keeps its visual; a new view of its buffer.
        // SAFETY: the old view is released before the buffers are resized.
        unsafe {
            for c in std::iter::once(&mut self.under).chain(self.over.as_mut().map(|(c, _)| c)) {
                c.rtv = None;
                c.chain.ResizeBuffers(0, size.0, size.1, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
                let buffer = c.chain.GetBuffer::<ID3D11Texture2D>(0)?;
                let mut rtv = None;
                self.device.CreateRenderTargetView(&buffer, None, Some(&mut rtv))?;
                c.rtv = Some(rtv.context("no view")?);
            }
        }
        self.wallpaper = None;
        self.size = size;
        self.over_clear = false;
        Ok(())
    }

    /// Only redraw the wallpaper on change. Steady-state motion updates visual
    /// offsets and clips, with no window-sized draws or presents.
    pub fn present_soap(
        &mut self,
        wall: &std::sync::Arc<image::RgbaImage>,
        background: &[Quad],
        fading: bool,
        bubbles: &[crate::aero::Bubble],
        clips: &[[f32; 4]],
        scale: f32,
        dim: f32,
    ) -> Result<()> {
        self.drop_over();
        if fading || !self.wallpaper.as_ref().is_some_and(|p| std::sync::Arc::ptr_eq(p, wall)) {
            self.present_under([0., 0., 0., 1.], background, scale)?;
            self.wallpaper = (!fading).then(|| wall.clone());
        }
        if self.soap.is_none() {
            self.soap = Some(films::Films::new(self.hwnd)?);
        }
        self.soap.as_mut().unwrap().update(&self.context, bubbles, clips, scale, dim)
    }

    pub fn clear_soap(&mut self) {
        self.soap = None;
        self.wallpaper = None;
    }

    /// The underlay: `clear` (straight RGBA) then `quads`, beneath GPUI's visual.
    pub fn present_under(&mut self, clear: [f32; 4], quads: &[Quad], scale: f32) -> Result<()> {
        let rtv = self.under.rtv.clone().context("no underlay view")?;
        self.draw(&rtv, clear, quads, scale)?;
        // SAFETY: presenting the chain this layer owns.
        unsafe { self.under.chain.Present(0, DXGI_PRESENT(0)).ok()? };
        if !self.attached {
            external::set_underlay(self.hwnd, Some(&self.under.chain))?;
            self.attached = true;
        }
        Ok(())
    }

    /// The overlay: `quads` over a clear layer, above GPUI's visual. Empty, it's cleared
    /// once and then left alone.
    pub fn present_over(&mut self, quads: &[Quad], scale: f32) -> Result<()> {
        if quads.is_empty() && (self.over.is_none() || self.over_clear) {
            return Ok(());
        }
        self.over_clear = quads.is_empty();
        if self.over.is_none() {
            let c = chain(&self.device, self.size)?;
            let overlay = external::Overlay::above(self.hwnd, &c.chain, (0, 0))?;
            self.over = Some((c, overlay));
        }
        let rtv = self.over.as_ref().and_then(|(c, _)| c.rtv.clone()).context("no overlay")?;
        self.draw(&rtv, [0.; 4], quads, scale)?;
        // SAFETY: presenting the chain this layer owns.
        unsafe { self.over.as_ref().unwrap().0.chain.Present(0, DXGI_PRESENT(0)).ok()? };
        Ok(())
    }

    /// Takes the overlay away (another theme, or GPUI drawing those bubbles for now).
    pub fn drop_over(&mut self) {
        self.over = None;
    }

    fn picture(&mut self, key: u64, stamp: usize, bgra: &image::RgbaImage) -> Result<(ID3D11ShaderResourceView, (u32, u32))> {
        if let Some((s, srv, size)) = self.pictures.get(&key)
            && *s == stamp
        {
            return Ok((srv.clone(), *size));
        }
        let srv = upload(&self.device, bgra)?;
        let size = bgra.dimensions();
        self.pictures.insert(key, (stamp, srv.clone(), size));
        Ok((srv, size))
    }

    fn film(&mut self, side: u32, dim: f32) -> Result<(ID3D11ShaderResourceView, (u32, u32))> {
        let key = (side, (dim * 1000.).round() as u32);
        if let Some((srv, size)) = self.films.get(&key) {
            return Ok((srv.clone(), *size));
        }
        let sprite = crate::aero::sprite(side, dim);
        let size = sprite.size(0);
        let (w, h) = (size.width.0 as u32, size.height.0 as u32);
        let bytes = sprite.as_bytes(0).context("no film pixels")?;
        let image = image::RgbaImage::from_raw(w, h, bytes.to_vec()).context("film size")?;
        let srv = upload(&self.device, &image)?;
        self.films.insert(key, (srv.clone(), (w, h)));
        Ok((srv, (w, h)))
    }

    fn draw(&mut self, rtv: &ID3D11RenderTargetView, clear: [f32; 4], quads: &[Quad], scale: f32) -> Result<()> {
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        // Resolve textures first (uploads), then draw with this layer's own state.
        let mut draws = Vec::with_capacity(quads.len());
        for q in quads {
            let (srv, size, padded) = match &q.tex {
                Tex::Padded(srv) => {
                    let mut desc = D3D11_TEXTURE2D_DESC::default();
                    // SAFETY: the view is of a 2D texture GPUI's device made.
                    unsafe { srv.GetResource()?.cast::<ID3D11Texture2D>()?.GetDesc(&mut desc) };
                    ((*srv).clone(), (desc.Width, desc.Height), true)
                }
                Tex::Picture { key, stamp, bgra } => {
                    let (srv, size) = self.picture(*key, *stamp, bgra)?;
                    (srv, size, false)
                }
                Tex::Film { side, dim } => {
                    let (srv, size) = self.film(*side, *dim)?;
                    (srv, size, true)
                }
            };
            // A padded picture's border lies a texel outside `rect`, as `icons::paint` does.
            let [x, y, rw, rh] = q.rect;
            let (ox, oy) = if padded {
                (rw / (size.0 as f32 - 2.).max(1.), rh / (size.1 as f32 - 2.).max(1.))
            } else {
                (0., 0.)
            };
            let (x0, y0, x1, y1) = ((x - ox) * scale, (y - oy) * scale, (x + rw + ox) * scale, (y + rh + oy) * scale);
            let ndc = [x0 / w * 2. - 1., 1. - y0 / h * 2., x1 / w * 2. - 1., 1. - y1 / h * 2.];
            let clip = q.clip.map_or([0., 0., w, h], |[a, b, c, d]| [a * scale, b * scale, c * scale, d * scale]);
            // `icons::paint` clips a padded picture to its rect; a quad's own clip too.
            let clip = if padded && matches!(q.tex, Tex::Film { .. }) {
                [clip[0].max(x * scale), clip[1].max(y * scale), clip[2].min((x + rw) * scale), clip[3].min((y + rh) * scale)]
            } else {
                clip
            };
            let scissor = RECT {
                left: clip[0].floor().max(0.) as i32,
                top: clip[1].floor().max(0.) as i32,
                right: clip[2].ceil().min(w) as i32,
                bottom: clip[3].ceil().min(h) as i32,
            };
            if scissor.right > scissor.left && scissor.bottom > scissor.top {
                draws.push((srv, ndc, q.opacity, scissor, q.circle.map_or([0.; 4], |[x, y, r]| [x * scale, y * scale, r * scale, 0.])));
            }
        }
        let c: &ID3D11DeviceContext = &self.context;
        let _context = d3d::context::ContextGuard::enter(&self.context, &self.state);
        // SAFETY: all resources belong to GPUI's device and the guard restores GPUI's state.
        unsafe {
            let timed = self.timing.as_mut().map(|t| t.begin(c));
            let premultiplied = [clear[0] * clear[3], clear[1] * clear[3], clear[2] * clear[3], clear[3]];
            c.ClearRenderTargetView(rtv, &premultiplied);
            c.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            c.OMSetBlendState(&self.blend, Some(&[0.; 4]), 0xffff_ffff);
            c.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0., TopLeftY: 0., Width: w, Height: h, MinDepth: 0., MaxDepth: 1. }]));
            c.RSSetState(&self.raster);
            c.IASetInputLayout(None);
            c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            c.VSSetShader(&self.vs, None);
            c.PSSetShader(&self.ps, None);
            c.VSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            c.PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            c.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            for (srv, ndc, opacity, scissor, circle) in &draws {
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                c.Map(&self.constants, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
                let [cx, cy, r, _] = *circle;
                let data: [f32; 16] = [ndc[0], ndc[1], ndc[2], ndc[3], 0., 0., 1., 1., *opacity, 0., 0., 0., cx, cy, r, 0.];
                std::ptr::copy_nonoverlapping(data.as_ptr(), mapped.pData as *mut f32, 16);
                c.Unmap(&self.constants, 0);
                c.RSSetScissorRects(Some(&[*scissor]));
                c.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
                c.Draw(4, 0);
            }
            // Nothing of the chains stays bound in this state, so they can be resized.
            c.PSSetShaderResources(0, Some(&[None]));
            c.OMSetRenderTargets(None, None);
            if let (Some(t), Some(i)) = (self.timing.as_mut(), timed) {
                t.end(c, i, draws.len());
            }
        }
        Ok(())
    }
}

/// A BGRA picture (top row first) as a texture on `device`.
fn upload(device: &ID3D11Device, bgra: &image::RgbaImage) -> Result<ID3D11ShaderResourceView> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: bgra.width(),
        Height: bgra.height(),
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_IMMUTABLE,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..Default::default()
    };
    let init = D3D11_SUBRESOURCE_DATA { pSysMem: bgra.as_raw().as_ptr() as *const _, SysMemPitch: bgra.width() * 4, SysMemSlicePitch: 0 };
    // SAFETY: `init` points at `bgra`'s pixels, which outlive the call.
    unsafe {
        let mut texture = None;
        device.CreateTexture2D(&desc, Some(&init), Some(&mut texture))?;
        let mut srv = None;
        device.CreateShaderResourceView(&texture.context("no texture")?, None, Some(&mut srv))?;
        srv.context("no view")
    }
}
