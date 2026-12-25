//! A separately presented XRB layer. Reuse the reference spline and vertex
//! lighting, but send only mesh vertices to D3D11 instead of a raster image.
use super::{GRID, PARTICLES, Wave, XrbLook, sheet, sparkle_vertices};
use crate::liquid_glass::d3d11 as d3d;
use anyhow::{Context, Result, ensure};
use gpui_renderer_d3d11::external;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::HWND,
    Graphics::{
        Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
        Direct3D11::*,
        Dxgi::{Common::*, *},
    },
};
use windows::core::Interface;

const SHADER: &str = r#"
struct Vertex { float4 pos : SV_Position; centroid float3 light : TEXCOORD; };
Vertex vertex(int2 p : POSITION, float alpha : COLOR, int2 uv : TEXCOORD) {
    Vertex v;
    v.pos = float4(p / 8192.0, 0, 1);
    v.light = float3(alpha, uv);
    return v;
}
Texture2D washes : register(t0);
SamplerState linearSampler : register(s0);
Texture2D<float> coverage : register(t1);
float bayer(uint2 p) {
    uint x = p.x & 3, y = p.y & 3, z = x ^ y;
    return (float)(((z & 1) << 3) | ((y & 1) << 2) | (z & 2) | ((y & 2) >> 1));
}
float4 bg_only(Vertex v) : SV_Target {
    float4 c = washes.Sample(linearSampler, v.light.yz);
    c.rgb += (bayer(uint2(v.pos.xy)) - 7.5) / 255. / 8.;
    return c;
}
float4 wave_out(Vertex v) : SV_Target {
    float2 uv = v.light.yz;
    float2 p = fwidth(uv);
    float2 d = float2(0.75, 0.75) * p;
    float c = coverage.Sample(linearSampler, uv);
    float a = 0.25 * c
            + 0.125 * (coverage.Sample(linearSampler, uv + float2(p.x, 0))
                     + coverage.Sample(linearSampler, uv - float2(p.x, 0))
                     + coverage.Sample(linearSampler, uv + float2(0, p.y))
                     + coverage.Sample(linearSampler, uv - float2(0, p.y)))
            + 0.0625 * (coverage.Sample(linearSampler, uv + d)
                      + coverage.Sample(linearSampler, uv - d)
                      + coverage.Sample(linearSampler, uv + float2(d.x, -d.y))
                      + coverage.Sample(linearSampler, uv + float2(-d.x, d.y)));
    return float4(a, a, a, a);
}
float4 wave(Vertex v) : SV_Target { return float4(1, 1, 1, v.light.x); }
float4 sparkle(Vertex v) : SV_Target {
    clip(1 - dot(v.light.yz, v.light.yz));
    return float4(1, 1, 1, v.light.x);
}
"#;

// Fixed-point clip coordinates keep subpixel precision and fit the full-screen
// triangle (-3..3). The other attributes are opacity and integer UV corners.
#[repr(C)]
#[derive(Clone, Copy)]
struct Vertex {
    pos: [i16; 2],
    alpha: u16,
    uv: [i8; 2],
}

impl Vertex {
    fn new(x: f32, y: f32, a: f32, u: f32, v: f32) -> Self {
        Self {
            pos: [x, y].map(|p| (p * 8192.).round() as i16),
            alpha: (a * 65535.).round() as u16,
            uv: [u as i8, v as i8],
        }
    }
}
const STRIDE: u32 = std::mem::size_of::<Vertex>() as u32;

const INDEX_COUNT: usize = (GRID - 1) * (GRID - 1) * 6;
const MAX_VERTICES: usize = 3 + GRID * GRID + PARTICLES * 2 * 6;

fn indices() -> Vec<u16> {
    let mut out = Vec::with_capacity(INDEX_COUNT);
    for y in 0..GRID - 1 {
        for x in 0..GRID - 1 {
            let a = (y * GRID + x) as u16;
            let b = a + GRID as u16;
            out.extend_from_slice(&[a, b, a + 1, a + 1, b, b + 1]);
        }
    }
    out
}

// Keep full vertical pixels (up to 1080p) so horizontal ribbon folds stay sharp,
// while capping horizontal width at 1280 to bound MSAA fill cost on 1440p/4K screens.
fn extent((w, h): (u32, u32)) -> (u32, u32) {
    (w.clamp(1, 1920), h.clamp(1, 1080))
}

fn scale_chain(chain: &IDXGISwapChain1, buffer: (u32, u32), size: (u32, u32)) -> Result<()> {
    let transform = DXGI_MATRIX_3X2_F {
        _11: size.0 as f32 / buffer.0 as f32,
        _22: size.1 as f32 / buffer.1 as f32,
        ..Default::default()
    };
    // SAFETY: this is a composition chain and both dimensions are positive.
    unsafe {
        chain
            .cast::<IDXGISwapChain2>()?
            .SetMatrixTransform(&transform)?;
    }
    Ok(())
}

pub struct Layer {
    hwnd: HWND,
    generation: u64,
    device: ID3D11Device,
    context: ID3D11DeviceContext1,
    state: ID3DDeviceContextState,
    bg_chain: IDXGISwapChain1,
    bg_output: ID3D11RenderTargetView,
    bg_attached: bool,
    bg_presented: bool,
    chain: IDXGISwapChain1,
    visual: Option<external::Overlay>,
    retiring: Option<(external::Overlay, Instant)>,
    output: ID3D11RenderTargetView,
    mask: Mask,
    pub size: (u32, u32),
    buffer_size: (u32, u32),
    band_y: i32,
    band_h: u32,
    resize_at: Option<Instant>,
    bg: Option<((u32, u32), d3d::Target)>,
    vs: ID3D11VertexShader,
    input: ID3D11InputLayout,
    bg_ps: ID3D11PixelShader,
    wave_ps: ID3D11PixelShader,
    wave_out_ps: ID3D11PixelShader,
    sparkle: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    raster: ID3D11RasterizerState,
    blend: ID3D11BlendState,
    vertices: ID3D11Buffer,
    indices: ID3D11Buffer,
    data: Vec<Vertex>,
    timing: Option<d3d::Timing>,
}

impl Drop for Layer {
    fn drop(&mut self) {
        if self.bg_attached && self.current() {
            let _ = external::set_underlay(self.hwnd, None);
        }
    }
}

struct Mask {
    samples: ID3D11Texture2D,
    view: ID3D11RenderTargetView,
    resolved: d3d::Target,
}

fn mask_width(width: u32) -> u32 {
    width.max(1)
}

fn output(
    device: &ID3D11Device,
    size: (u32, u32),
) -> Result<(IDXGISwapChain1, ID3D11RenderTargetView, IDXGISwapChain1, ID3D11RenderTargetView, Mask, u32)> {
    let window = size;
    let size = extent(window);
    let (bg_chain, bg_output) = d3d::make_output(device, size)?;
    let band_h = ((size.1 * 11) / 20).max(1);
    let (chain, output) = d3d::make_output(device, (size.0, band_h))?;
    if size != window {
        scale_chain(&bg_chain, size, window)?;
        scale_chain(&chain, size, window)?;
    }
    let width = mask_width(size.0);
    let resolved = d3d::target(device, width as i32, band_h as i32, DXGI_FORMAT_R8_UNORM)?;
    // SAFETY: the multisample and resolve targets have matching dimensions and format.
    unsafe {
        let back = chain.GetBuffer::<ID3D11Texture2D>(0)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        back.GetDesc(&mut desc);
        desc.Format = DXGI_FORMAT_R8_UNORM;
        desc.Width = width;
        desc.Height = band_h;
        desc.SampleDesc.Count = [4, 2]
            .into_iter()
            .find(|&n| {
                device
                    .CheckMultisampleQualityLevels(desc.Format, n)
                    .unwrap_or(0)
                    > 0
            })
            .context("no antialiased wave target")?;
        desc.MiscFlags = 0;
        desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
        let mut samples = None;
        device.CreateTexture2D(&desc, None, Some(&mut samples))?;
        let samples = samples.context("missing multisample texture")?;
        let mut view = None;
        device.CreateRenderTargetView(&samples, None, Some(&mut view))?;
        Ok((
            bg_chain,
            bg_output,
            chain,
            output,
            Mask {
                view: view.context("missing multisample view")?,
                samples,
                resolved,
            },
            band_h,
        ))
    }
}

impl Layer {
    pub fn resize_due(&self) -> bool {
        self.resize_at.is_some_and(|at| Instant::now() >= at)
            || self
                .retiring
                .as_ref()
                .is_some_and(|(_, at)| Instant::now() >= *at)
    }

    pub fn resize(&mut self, size: (u32, u32)) -> Result<()> {
        if self
            .retiring
            .as_ref()
            .is_some_and(|(_, at)| Instant::now() >= *at)
        {
            self.retiring = None;
        }
        if self.size != size {
            if scale_chain(&self.bg_chain, self.buffer_size, size).is_ok()
                && scale_chain(&self.chain, self.buffer_size, size).is_ok()
            {
                self.size = size;
                self.resize_at = (extent(size) != self.buffer_size)
                    .then(|| Instant::now() + Duration::from_millis(120));
                return Ok(());
            }
        } else if !self.resize_at.is_some_and(|at| Instant::now() >= at) {
            return Ok(());
        }
        // Settle at the new buffer size, or resize immediately on older DXGI versions.
        let (bg_chain, bg_output, chain, output, targets, band_h) = output(&self.device, size)?;
        self.retiring = self
            .visual
            .take()
            .map(|v| (v, Instant::now() + Duration::from_millis(50)));
        self.bg_chain = bg_chain;
        self.bg_output = bg_output;
        self.bg_attached = false;
        self.bg_presented = false;
        self.chain = chain;
        self.output = output;
        self.mask = targets;
        self.size = size;
        self.buffer_size = extent(size);
        self.band_h = band_h;
        self.resize_at = None;
        Ok(())
    }

    pub fn current(&self) -> bool {
        external::device().is_some_and(|(_, _, g)| g == self.generation)
    }

    pub fn new(window: &gpui::Window, size: (u32, u32)) -> Result<Self> {
        let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window)?.as_raw()
        else {
            anyhow::bail!("missing HWND")
        };
        let hwnd = HWND(handle.hwnd.get() as _);
        let (device, c, generation) = external::device().context("no D3D11 renderer")?;
        let context: ID3D11DeviceContext1 = c.cast()?;
        // SAFETY: resources and state belong to GPUI's current device; creation copies
        // the initial index data and shader bytes before their owners are dropped.
        unsafe {
            let (bg_chain, bg_output, chain, output, targets, band_h) = output(&device, size)?;
            let mut state = None;
            device.cast::<ID3D11Device1>()?.CreateDeviceContextState(
                0,
                &[device.GetFeatureLevel()],
                D3D11_SDK_VERSION,
                &ID3D11Device1::IID,
                None,
                Some(&mut state),
            )?;
            let code = d3d::compile(SHADER, "vertex", "vs_5_0")?;
            let mut vs = None;
            device.CreateVertexShader(&code, None, Some(&mut vs))?;
            let mut input = None;
            device.CreateInputLayout(
                &[
                    D3D11_INPUT_ELEMENT_DESC {
                        SemanticName: windows::core::s!("POSITION"),
                        Format: DXGI_FORMAT_R16G16_SINT,
                        ..Default::default()
                    },
                    D3D11_INPUT_ELEMENT_DESC {
                        SemanticName: windows::core::s!("COLOR"),
                        Format: DXGI_FORMAT_R16_UNORM,
                        AlignedByteOffset: 4,
                        ..Default::default()
                    },
                    D3D11_INPUT_ELEMENT_DESC {
                        SemanticName: windows::core::s!("TEXCOORD"),
                        Format: DXGI_FORMAT_R8G8_SINT,
                        AlignedByteOffset: 6,
                        ..Default::default()
                    },
                ],
                &code,
                Some(&mut input),
            )?;
            let pixel = |entry| -> Result<ID3D11PixelShader> {
                let mut ps = None;
                device.CreatePixelShader(
                    &d3d::compile(SHADER, entry, "ps_5_0")?,
                    None,
                    Some(&mut ps),
                )?;
                ps.context("no pixel shader")
            };
            let mut sampler = None;
            device.CreateSamplerState(
                &D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT,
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
                    MultisampleEnable: true.into(),
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                Some(&mut raster),
            )?;
            let mut vertices = None;
            device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: MAX_VERTICES as u32 * STRIDE,
                    Usage: D3D11_USAGE_DYNAMIC,
                    BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
                    CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut vertices),
            )?;
            let ids = indices();
            let mut indices = None;
            device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: (ids.len() * 2) as u32,
                    Usage: D3D11_USAGE_IMMUTABLE,
                    BindFlags: D3D11_BIND_INDEX_BUFFER.0 as u32,
                    ..Default::default()
                },
                Some(&D3D11_SUBRESOURCE_DATA {
                    pSysMem: ids.as_ptr().cast(),
                    ..Default::default()
                }),
                Some(&mut indices),
            )?;
            Ok(Self {
                hwnd,
                generation,
                context,
                bg_chain,
                bg_output,
                bg_attached: false,
                bg_presented: false,
                chain,
                visual: None,
                retiring: None,
                size,
                buffer_size: extent(size),
                band_y: 0,
                band_h,
                resize_at: None,
                bg: None,
                output,
                mask: targets,
                state: state.context("no context state")?,
                vs: vs.context("no vertex shader")?,
                input: input.context("no input layout")?,
                bg_ps: pixel("bg_only")?,
                wave_ps: pixel("wave")?,
                wave_out_ps: pixel("wave_out")?,
                sparkle: pixel("sparkle")?,
                sampler: sampler.context("no sampler")?,
                raster: raster.context("no rasterizer")?,
                vertices: vertices.context("no vertices")?,
                indices: indices.context("no indices")?,
                blend: d3d::blend(&device, D3D11_BLEND_ONE)?,
                timing: d3d::Timing::enabled(&device, "XRB underlay"),
                data: Vec::with_capacity(MAX_VERTICES),
                device,
            })
        }
    }

    pub fn draw(
        &mut self,
        wave: &mut Wave,
        t: f32,
        look: XrbLook,
        bg: Option<image::RgbaImage>,
    ) -> Result<()> {
        #[cfg(test)]
        let verify = self.visual.is_none()
            && std::env::var("LARPLAYER_RENDER_BENCH").as_deref() == Ok("verify");
        #[cfg(test)]
        let (look, bg) = if verify {
            let black = image::RgbaImage::from_pixel(2, 2, image::Rgba([0, 0, 0, 255]));
            (
                XrbLook {
                    sparkles: 0.,
                    ..look
                },
                Some(black),
            )
        } else {
            (look, bg)
        };
        let c = &self.context;
        let bg_dirty = bg.is_some() || !self.bg_presented;
        if let Some(image) = bg {
            let size = image.dimensions();
            if self.bg.as_ref().is_none_or(|(s, _)| *s != size) {
                self.bg = Some((
                    size,
                    d3d::target(
                        &self.device,
                        size.0 as i32,
                        size.1 as i32,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                    )?,
                ));
            }
            // SAFETY: the target exactly matches the supplied packed BGRA image.
            unsafe {
                let texture = self.bg.as_ref().unwrap().1.srv.GetResource()?;
                c.UpdateSubresource(&texture, 0, None, image.as_ptr().cast(), size.0 * 4, 0);
            }
        }
        let (_, bg) = self.bg.as_ref().context("no XRB backdrop")?;
        let (w, h) = (self.buffer_size.0 as f32, self.buffer_size.1 as f32);
        let bh = self.band_h as f32;
        let (mesh, alpha) = sheet(wave, t, look);
        let (min_y, max_y) = mesh.iter().fold((1.0f32, -1.0f32), |(lo, hi), p| (lo.min(p[1]), hi.max(p[1])));
        let mid_px = ((1.0 - (min_y + max_y) * 0.5) * 0.5 * h).round() as i32;
        let band_y_buf = (mid_px - (self.band_h as i32) / 2).clamp(0, (self.buffer_size.1 - self.band_h) as i32);
        let band_y_win = ((band_y_buf as f32 / h) * self.size.1 as f32).round() as i32;
        self.band_y = band_y_buf;
        let map_y = |clip_y: f32| -> f32 {
            let px_y = (1.0 - clip_y) * 0.5 * h - band_y_buf as f32;
            1.0 - 2.0 * px_y / bh
        };
        let data = &mut self.data;
        data.clear();
        data.extend([
            Vertex::new(-1., 1., 0., 0., 0.),
            Vertex::new(3., 1., 0., 2., 0.),
            Vertex::new(-1., -3., 0., 0., 2.),
        ]);
        data.extend(
            mesh.iter()
                .zip(alpha)
                .map(|(p, a)| Vertex::new(p[0], map_y(p[1]), a, 0., 0.)),
        );
        let dots = sparkle_vertices(
            t,
            look.sparkles.clamp(0., 1.),
            self.size.0 as f32,
            self.size.1 as f32,
            1.,
        );
        data.extend(
            dots.chunks_exact(5)
                .map(|v| Vertex::new(v[0], map_y(v[1]), v[2], v[3], v[4])),
        );
        ensure!(data.len() <= MAX_VERTICES, "XRB vertex overflow");
        // SAFETY: sizes and strides are checked above; resources live on `self.device`.
        unsafe {
            let resolved = self.mask.resolved.srv.GetResource()?;
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            c.Map(&self.vertices, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), mapped.pData.cast(), data.len());
            c.Unmap(&self.vertices, 0);

            let _context = d3d::context::ContextGuard::enter(&self.context, &self.state);
            let start = self.timing.as_mut().map(|timer| timer.begin(c));

            c.IASetInputLayout(&self.input);
            c.IASetVertexBuffers(0, 1, Some(&Some(self.vertices.clone())), Some(&STRIDE), Some(&0));
            c.IASetIndexBuffer(&self.indices, DXGI_FORMAT_R16_UINT, 0);
            c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.VSSetShader(&self.vs, None);
            c.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            c.RSSetState(&self.raster);

            if bg_dirty {
                c.OMSetRenderTargets(Some(&[Some(self.bg_output.clone())]), None);
                c.RSSetViewports(Some(&[D3D11_VIEWPORT {
                    Width: w,
                    Height: h,
                    MaxDepth: 1.,
                    ..Default::default()
                }]));
                c.PSSetShaderResources(0, Some(&[Some(bg.srv.clone())]));
                c.OMSetBlendState(None, None, u32::MAX);
                c.PSSetShader(&self.bg_ps, None);
                c.Draw(3, 0);
                c.PSSetShaderResources(0, Some(&[None]));
                c.OMSetRenderTargets(None, None);
            }

            c.ClearRenderTargetView(&self.mask.view, &[0.; 4]);
            c.OMSetRenderTargets(Some(&[Some(self.mask.view.clone())]), None);
            c.RSSetViewports(Some(&[D3D11_VIEWPORT {
                Width: mask_width(self.buffer_size.0) as f32,
                Height: bh,
                MaxDepth: 1.,
                ..Default::default()
            }]));
            c.OMSetBlendState(&self.blend, None, u32::MAX);
            c.PSSetShader(&self.wave_ps, None);
            c.DrawIndexed(INDEX_COUNT as u32, 0, 3);
            c.OMSetRenderTargets(None, None);
            c.ResolveSubresource(&resolved, 0, &self.mask.samples, 0, DXGI_FORMAT_R8_UNORM);

            c.ClearRenderTargetView(&self.output, &[0.; 4]);
            c.OMSetRenderTargets(Some(&[Some(self.output.clone())]), None);
            c.RSSetViewports(Some(&[D3D11_VIEWPORT {
                Width: w,
                Height: bh,
                MaxDepth: 1.,
                ..Default::default()
            }]));
            c.PSSetShaderResources(0, Some(&[None, Some(self.mask.resolved.srv.clone())]));
            c.OMSetBlendState(None, None, u32::MAX);
            c.PSSetShader(&self.wave_out_ps, None);
            c.Draw(3, 0);
            c.PSSetShaderResources(0, Some(&[None, None]));

            if !dots.is_empty() {
                c.OMSetBlendState(&self.blend, None, u32::MAX);
                c.PSSetShader(&self.sparkle, None);
                c.Draw((dots.len() / 5) as u32, (3 + GRID * GRID) as u32);
            }
            c.OMSetRenderTargets(None, None);

            if let (Some(timer), Some(i)) = (&mut self.timing, start) {
                timer.end(c, i, 1);
            }
            drop(_context);
            #[cfg(test)]
            if verify {
                self.check_pixels(t, look)?;
            }
            if bg_dirty {
                self.bg_chain.Present(0, DXGI_PRESENT(0)).ok()?;
                self.bg_presented = true;
            }
            self.chain.Present(0, DXGI_PRESENT(0)).ok()?;
        }
        if !self.bg_attached {
            external::set_underlay(self.hwnd, Some(&self.bg_chain))?;
            self.bg_attached = true;
        }
        if let Some(visual) = &mut self.visual {
            visual.move_to((0, band_y_win))?;
        } else {
            self.visual = Some(external::Overlay::new(self.hwnd, &self.chain, (0, band_y_win))?);
        }
        Ok(())
    }
}

#[cfg(test)]
impl Layer {
    // Compare the white mesh on black with the software rasterizer's alpha.
    // Readback stalls the GPU, so only do it in the separate verification run.
    fn check_pixels(&self, t: f32, look: XrbLook) -> Result<()> {
        let (w, h) = self.buffer_size;
        let (first, reference) =
            super::cpu_sheet(&mut Wave::default(), t, look, w as usize, h as usize)
                .context("empty wave reference")?;
        // SAFETY: this layer owns the BGRA swap chain.
        let output = unsafe { self.chain.GetBuffer::<ID3D11Texture2D>(0)? };
        let image = d3d::read_bgra(&self.device, &self.context, &output)?;
        let mut error = 0u64;
        let mut light = 0u64;
        for (x, y, p) in reference.enumerate_pixels() {
            let row = (y as i32 + first as i32 - self.band_y).clamp(0, self.band_h as i32 - 1) as u32;
            let actual = image.get_pixel(x, row)[0];
            error += actual.abs_diff(p[3]) as u64;
            light += p[3] as u64;
        }
        // Compare like-sized frames at the same phase and intensity. Count
        // abrupt changes of slope along each row, ignoring the 1-level dither.
        let steps = image
            .rows()
            .map(|row| {
                let mut last = None;
                let mut slope = None;
                let mut count = 0usize;
                for pixel in row {
                    let value = i32::from(pixel[0]);
                    if let Some(prev) = last.replace(value) {
                        let delta = value - prev;
                        if slope
                            .replace(delta)
                            .is_some_and(|old| delta.abs_diff(old) > 10)
                        {
                            count += 1;
                        }
                    }
                }
                count
            })
            .sum::<usize>();
        eprintln!("XRB {w}x{h} at t={t:.3}: {steps} horizontal second differences above 10");
        image.save("target/xrb-mesh.png")?;
        eprintln!(
            "XRB absolute pixel error / reference light: {:.2}%",
            100. * error as f64 / light as f64
        );
        ensure!(
            light > 0 && error * 8 < light,
            "XRB diverged from CPU reference"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn background_extent_matches_native_pixels() {
        assert_eq!(extent((3840, 2160)), (1920, 1080));
        assert_eq!(extent((901, 601)), (901, 601));
        assert_eq!(extent((1920, 540)), (1920, 540));
    }

    #[test]
    fn wave_mesh_and_shaders() {
        let ids = indices();
        assert_eq!(ids.len(), INDEX_COUNT);
        assert_eq!(ids.iter().copied().max().unwrap() as usize, GRID * GRID - 1);
        d3d::compile(SHADER, "vertex", "vs_5_0").unwrap();
        for name in ["bg_only", "wave_out", "wave", "sparkle"] {
            d3d::compile(SHADER, name, "ps_5_0").unwrap();
        }
    }
}
