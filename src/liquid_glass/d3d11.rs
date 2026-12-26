//! Direct3D 11 helpers shared by the native layers (Aero's, the XRB's): render targets,
//! blend states, GPU timing, composition swap chains; and the glass drawn on GPUI's device
//! outside its frame, for the Aero layers that present themselves.

use anyhow::{Context as _, Result};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::core::Interface as _;

pub(crate) mod context;

/// HLSL compiled with the system's D3DCompiler (gpui-webgl's).
pub(crate) use gpui_webgl::backend::d3d11::compile;

/// A texture read from; its view keeps it alive.
pub(crate) struct Target {
    pub(crate) srv: ID3D11ShaderResourceView,
}

/// GPU timestamps round each batch (`LARPLAYER_GPU_TIMING=1`): how long the GPU spends on
/// a layer, averaged and printed every 120 batches. Read a few batches late, so nothing
/// waits on them.
pub(crate) struct Timing {
    label: &'static str,
    ring: Vec<(ID3D11Query, ID3D11Query, ID3D11Query)>,
    next: usize,
    pending: std::collections::VecDeque<usize>,
    total_ms: f64,
    panels: usize,
    count: usize,
}

impl Timing {
    pub(crate) fn enabled(device: &ID3D11Device, label: &'static str) -> Option<Self> {
        std::env::var_os("LARPLAYER_GPU_TIMING")?;
        Self::new(device, label)
    }

    pub(crate) fn new(device: &ID3D11Device, label: &'static str) -> Option<Self> {
        let query = |kind| {
            let mut q = None;
            unsafe { device.CreateQuery(&D3D11_QUERY_DESC { Query: kind, MiscFlags: 0 }, Some(&mut q)).ok()? };
            q
        };
        let ring = (0..8).map(|_| Some((query(D3D11_QUERY_TIMESTAMP_DISJOINT)?, query(D3D11_QUERY_TIMESTAMP)?, query(D3D11_QUERY_TIMESTAMP)?))).collect::<Option<Vec<_>>>()?;
        Some(Self { label, ring, next: 0, pending: Default::default(), total_ms: 0., panels: 0, count: 0 })
    }

    pub(crate) fn begin(&mut self, c: &ID3D11DeviceContext) -> usize {
        if self.pending.len() == self.ring.len() {
            self.pending.pop_front();
        }
        let i = self.next;
        self.next = (self.next + 1) % self.ring.len();
        let (d, start, _) = &self.ring[i];
        unsafe {
            c.Begin(d);
            c.End(start);
        }
        i
    }

    pub(crate) fn end(&mut self, c: &ID3D11DeviceContext, i: usize, panels: usize) {
        let (d, _, stop) = &self.ring[i];
        unsafe {
            c.End(stop);
            c.End(d);
        }
        self.pending.push_back(i);
        self.panels += panels;
        // Collect what's finished, oldest first, without waiting.
        while self.pending.len() > 2 {
            let i = *self.pending.front().unwrap();
            let (d, start, stop) = &self.ring[i];
            let mut disjoint = D3D11_QUERY_DATA_TIMESTAMP_DISJOINT::default();
            let (mut t0, mut t1) = (0u64, 0u64);
            let get = |q: &ID3D11Query, out: *mut std::ffi::c_void, size: usize| unsafe {
                // The raw call: windows-rs folds S_FALSE (not ready yet) into Ok.
                (windows::core::Interface::vtable(c).GetData)(
                    windows::core::Interface::as_raw(c),
                    windows::core::Interface::as_raw(q),
                    out,
                    size as u32,
                    D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
                ) == windows::Win32::Foundation::S_OK
            };
            if !get(d, &mut disjoint as *mut _ as *mut _, size_of_val(&disjoint)) || !get(start, &mut t0 as *mut _ as *mut _, 8) || !get(stop, &mut t1 as *mut _ as *mut _, 8) {
                break;
            }
            self.pending.pop_front();
            if !disjoint.Disjoint.as_bool() && disjoint.Frequency > 0 {
                self.total_ms += (t1.saturating_sub(t0)) as f64 * 1000. / disjoint.Frequency as f64;
                self.count += 1;
            }
            if self.count == 120 {
                eprintln!("{} GPU: {:.3} ms a batch, {:.1} items a batch", self.label, self.total_ms / 120., self.panels as f64 / 120.);
                (self.total_ms, self.panels, self.count) = (0., 0, 0);
            }
        }
    }
}

pub(crate) fn target(device: &ID3D11Device, w: i32, h: i32, format: DXGI_FORMAT) -> Result<Target> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w as u32,
        Height: h as u32,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    // SAFETY: plain creation on `device`.
    unsafe {
        let mut tex = None;
        device.CreateTexture2D(&desc, None, Some(&mut tex))?;
        let mut srv = None;
        device.CreateShaderResourceView(&tex.context("no texture")?, None, Some(&mut srv))?;
        Ok(Target { srv: srv.context("no resource view")? })
    }
}

pub(crate) fn blend(device: &ID3D11Device, src_alpha: D3D11_BLEND) -> Result<ID3D11BlendState> {
    let mut desc = D3D11_BLEND_DESC::default();
    desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: true.into(),
        SrcBlend: D3D11_BLEND_SRC_ALPHA,
        DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
        BlendOp: D3D11_BLEND_OP_ADD,
        SrcBlendAlpha: src_alpha,
        DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
        BlendOpAlpha: D3D11_BLEND_OP_ADD,
        RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
    };
    let mut state = None;
    unsafe { device.CreateBlendState(&desc, Some(&mut state))? };
    state.context("no blend state")
}

/// The D3D11 state a glass frame drawn outside GPUI's frame runs in, on GPUI's device.
struct Now {
    device: usize,
    context: ID3D11DeviceContext1,
    state: ID3DDeviceContextState,
}

thread_local! {
    static NOW: std::cell::RefCell<Option<Now>> = const { std::cell::RefCell::new(None) };
}

/// Draws `snapshot` on GPUI's device now, outside GPUI's frame (for the Aero layers, which
/// present themselves), in a clean pipeline state of its own swapped in and out round it.
pub(crate) fn draw_now(snapshot: &std::sync::Arc<gpui_webgl::Snapshot>) -> Result<gpui::SurfaceTexture> {
    use gpui::D3D11Surface as _;
    let (device, context, _) = gpui_renderer_d3d11::external::device().context("GPUI hasn't made its D3D11 device yet")?;
    NOW.with_borrow_mut(|now| {
        if now.as_ref().is_none_or(|n| n.device != device.as_raw() as usize) {
            // SAFETY: a context state made on GPUI's device, for its immediate context.
            unsafe {
                let device1: ID3D11Device1 = device.cast()?;
                let mut state = None;
                device1.CreateDeviceContextState(0, &[device.GetFeatureLevel()], D3D11_SDK_VERSION, &ID3D11Device1::IID, None, Some(&mut state))?;
                *now = Some(Now { device: device.as_raw() as usize, context: context.cast()?, state: state.context("no context state")? });
            }
        }
        let now = now.as_ref().unwrap();
        let _clean = context::ContextGuard::enter(&now.context, &now.state);
        gpui_webgl::backend::d3d11::Frame(snapshot.clone()).encode(&device, &context)
    })
}

pub(crate) fn make_output(
    device: &ID3D11Device,
    size: (u32, u32),
) -> Result<(windows::Win32::Graphics::Dxgi::IDXGISwapChain1, ID3D11RenderTargetView)> {
    use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIFactory6};
    // SAFETY: use the factory associated with this device and create a view
    // of its own swap chain. No references to the previous chain are reused.
    unsafe {
        let adapter = device.cast::<IDXGIDevice>()?.GetAdapter()?;
        let factory = adapter.GetParent::<IDXGIFactory6>()?;
        let chain = gpui_renderer_d3d11::external::create_swap_chain_for_composition(&factory, device, size.0, size.1)?;
        let buffer = chain.GetBuffer::<ID3D11Texture2D>(0)?;
        let mut output = None;
        device.CreateRenderTargetView(&buffer, None, Some(&mut output))?;
        Ok((chain, output.context("no output")?))
    }
}

/// Resizes a composition chain in place, with a new view of its buffer. The chain keeps its
/// visual, and its last frame stays on screen until it next presents. Swapping in a new chain
/// instead can leave the visual empty for a frame.
pub(crate) fn resize_output(
    device: &ID3D11Device,
    chain: &windows::Win32::Graphics::Dxgi::IDXGISwapChain1,
    view: &mut Option<ID3D11RenderTargetView>,
    size: (u32, u32),
) -> Result<()> {
    use windows::Win32::Graphics::Dxgi::{Common::DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG};
    // SAFETY: the old view is released before the buffers are resized.
    unsafe {
        *view = None;
        chain.ResizeBuffers(0, size.0, size.1, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
        let buffer = chain.GetBuffer::<ID3D11Texture2D>(0)?;
        device.CreateRenderTargetView(&buffer, None, Some(view))?;
    }
    Ok(())
}

/// Synchronous readback for the isolated pixel comparison, never for timing runs.
#[cfg(test)]
pub(crate) fn read_bgra(device: &ID3D11Device, c: &ID3D11DeviceContext, texture: &ID3D11Texture2D) -> Result<image::RgbaImage> {
    // SAFETY: staging matches the source. Each row holds at least width BGRA
    // pixels until Unmap. No mapped pointers escape this block.
    unsafe {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        anyhow::ensure!(desc.Format == windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM && desc.SampleDesc.Count == 1);
        let mut image = image::RgbaImage::new(desc.Width, desc.Height);
        desc.BindFlags = 0;
        desc.MiscFlags = 0;
        desc.Usage = D3D11_USAGE_STAGING;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        device.CreateTexture2D(&desc, None, Some(&mut staging))?;
        let staging = staging.context("no readback texture")?;
        c.CopyResource(&staging, texture);
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        c.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
        for (y, row) in image.chunks_exact_mut(desc.Width as usize * 4).enumerate() {
            let src = map.pData.cast::<u8>().add(y * map.RowPitch as usize);
            std::ptr::copy_nonoverlapping(src, row.as_mut_ptr(), row.len());
        }
        c.Unmap(&staging, 0);
        Ok(image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::liquid_glass::{DEFAULTS, Glass, Layer, Panel, SHADOW_PAD};
    use gpui::D3D11Surface as _;
    use std::sync::Arc;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};

    /// A texture's texels as RGBA (from RGBA8).
    fn read(device: &ID3D11Device, c: &ID3D11DeviceContext, srv: &ID3D11ShaderResourceView) -> image::RgbaImage {
        // SAFETY: a staging copy on the same device, mapped and released here.
        unsafe {
            let tex: ID3D11Texture2D = srv.GetResource().unwrap().cast().unwrap();
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);
            let staging = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0, ..desc };
            let mut st = None;
            device.CreateTexture2D(&staging, None, Some(&mut st)).unwrap();
            let st = st.unwrap();
            c.CopyResource(&st, &tex);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            c.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
            let image = image::RgbaImage::from_fn(desc.Width, desc.Height, |x, y| {
                let p = (m.pData as *const u8).add(y as usize * m.RowPitch as usize + x as usize * 4);
                image::Rgba([*p, *p.add(1), *p.add(2), *p.add(3)])
            });
            c.Unmap(&st, 0);
            image
        }
    }

    #[test]
    fn glass_reads_a_picture_directly_as_it_reads_the_scene() {
        let (mut device, mut context) = (None, None);
        // SAFETY: a device of the test's own; WARP where there's no hardware one.
        unsafe {
            if D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_FLAG(0), None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context)).is_err() {
                D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), D3D11_CREATE_DEVICE_FLAG(0), None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context)).unwrap();
            }
        }
        let (device, context) = (device.unwrap(), context.unwrap());
        // A wallpaper a device pixel to a texel, so drawing it into the scene first copies
        // it exactly: the glass over it must come out the same either way.
        let dpr = 1.5;
        let wall = Arc::new(image::RgbaImage::from_fn(300, 240, |x, y| {
            let stripe = if (x / 7 + y / 5) % 2 == 0 { 70 } else { 0 };
            image::Rgba([(x * 255 / 299) as u8, (y * 255 / 239) as u8, 110 + stripe, 255])
        }));
        let r = 30.;
        let panel = |clip| Panel {
            layers: vec![Layer { picture: wall.clone(), scale: dpr, offset: (0., 0.), clip, opacity: 1. }],
            group: 0,
            origin: (100. - r - SHADOW_PAD, 80. - r - SHADOW_PAD),
            side: ((2. * r + 2. * SHADOW_PAD) * dpr).round() as i32,
            size: (2. * r, 2. * r),
            dpr,
            config: crate::liquid_glass::Config { corner_radius: r, chrom_aberration: 0.2, ..DEFAULTS },
        };
        let mut glass = Glass::new().unwrap();
        // A clip round everything makes it draw the scene. (Batches of their own: a panel
        // draws the earlier glass of its batch behind it.)
        let [direct, scene] = [(None, 0), (Some([-1000., -1000., 1000., 1000.]), 1)].map(|(clip, pool)| {
            let frame = glass.frames(&[panel(clip)], pool).unwrap().remove(0).unwrap();
            let texture = gpui_webgl::backend::d3d11::Frame(frame).encode(&device, &context).unwrap();
            read(&device, &context, texture.view())
        });
        assert_eq!(direct.dimensions(), (152, 152), "the canvas and a clear texel round it");
        let worst = direct.pixels().zip(scene.pixels()).map(|(a, b)| a.0.iter().zip(b.0).map(|(x, y)| x.abs_diff(y)).max().unwrap()).max().unwrap();
        assert!(worst <= 2, "the two ways differ by {worst}");
        // Glass in the middle, shadow round it, clear at the rim.
        assert!(direct.get_pixel(76, 76)[3] > 200);
        assert!((1..80).contains(&direct.get_pixel(76, 76 + 50)[3]));
        assert_eq!(direct.get_pixel(0, 0)[3], 0);

        // Compare against a flat lens on the same vertical green ramp at 150% DPI.
        // Halfway out, the artwork must stay put. Near the rim it must still bend.
        let [flat, bubble] = [false, true].map(|bend| {
            let mut p = panel(None);
            p.config = crate::aero::bubble_glass(r);
            if !bend {
                p.config.refraction = 0.;
            }
            let frame = glass.frames(&[p], 0).unwrap().remove(0).unwrap();
            let texture = gpui_webgl::backend::d3d11::Frame(frame).encode(&device, &context).unwrap();
            read(&device, &context, texture.view())
        });
        let green = |img: &image::RgbaImage, y| img.get_pixel(76, y)[1];
        for y in 53..=98 {
            assert!(green(&flat, y).abs_diff(green(&bubble, y)) <= 1);
        }
        for y in [38, 113] {
            let delta = green(&flat, y).abs_diff(green(&bubble, y));
            assert!((12..=27).contains(&delta), "rim shift at {y}: {delta}");
            assert!(green(&bubble, y).abs_diff(green(&flat, 76)) < green(&flat, y).abs_diff(green(&flat, 76)));
        }
    }
}
