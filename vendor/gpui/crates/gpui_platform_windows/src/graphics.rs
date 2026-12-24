// Changed by LARPlayer; see NOTICE.
//! The window's renderer: D3D11 (the default), or, with the `wgpu` feature and
//! `CANDYCANE_RENDERER=wgpu` set, GPUI's wgpu renderer (Vulkan or DX12, as wgpu picks).
//! candycane's patch: the wgpu side is here so the two can be compared on Windows.

use std::sync::Arc;

use anyhow::Result;
use gpui::{DevicePixels, GpuSpecs, PlatformAtlas, Scene, Size, WindowBackgroundAppearance};
use windows::Win32::Foundation::HWND;

pub(crate) const WINDOWING_REQUIRES_D3D11: &str = "Windows windowing requires the `d3d11` feature";

/// Whether this run draws with wgpu.
#[cfg(feature = "wgpu")]
fn wants_wgpu() -> bool {
    std::env::var("CANDYCANE_RENDERER").is_ok_and(|v| v == "wgpu")
}

#[derive(Clone)]
pub(crate) enum GraphicsSession {
    #[cfg(feature = "d3d11")]
    D3d11(gpui_renderer_d3d11::D3D11Session),
    #[cfg(feature = "wgpu")]
    Wgpu(wgpu_session::Session),
}

pub(crate) enum GraphicsRenderer {
    #[cfg(feature = "d3d11")]
    D3d11(gpui_renderer_d3d11::D3D11Renderer),
    #[cfg(feature = "wgpu")]
    Wgpu(wgpu_session::Renderer),
}

impl GraphicsSession {
    pub(crate) fn new(disable_direct_composition: bool) -> Result<Self> {
        #[cfg(feature = "wgpu")]
        if wants_wgpu() {
            return Ok(Self::Wgpu(wgpu_session::Session::default()));
        }
        #[cfg(feature = "d3d11")]
        return Ok(Self::D3d11(gpui_renderer_d3d11::D3D11Session::new(disable_direct_composition)?));
        #[allow(unreachable_code)]
        {
            let _ = disable_direct_composition;
            anyhow::bail!(WINDOWING_REQUIRES_D3D11)
        }
    }

    pub(crate) fn device_monitor(
        &self,
        on_recovered: impl Fn(&Self) + Send + 'static,
    ) -> Box<dyn FnMut() -> Result<()> + Send + 'static> {
        match self {
            #[cfg(feature = "d3d11")]
            Self::D3d11(s) => Box::new(s.device_monitor(move |recovered| on_recovered(&Self::D3d11(recovered.clone())))),
            // wgpu's renderer notices a lost device itself, when it draws.
            #[cfg(feature = "wgpu")]
            Self::Wgpu(_) => {
                let _ = on_recovered;
                Box::new(|| Ok(()))
            }
        }
    }

    pub(crate) fn uses_direct_composition(&self) -> bool {
        match self {
            #[cfg(feature = "d3d11")]
            Self::D3d11(s) => s.uses_direct_composition(),
            #[cfg(feature = "wgpu")]
            Self::Wgpu(_) => false,
        }
    }

    pub(crate) fn create_renderer(
        &self,
        hwnd: HWND,
        font_params: &crate::direct_write::FontRenderingParams,
    ) -> Result<GraphicsRenderer> {
        match self {
            #[cfg(feature = "d3d11")]
            Self::D3d11(s) => Ok(GraphicsRenderer::D3d11(s.create_renderer(hwnd, font_params.into())?)),
            #[cfg(feature = "wgpu")]
            Self::Wgpu(s) => {
                let _ = font_params;
                Ok(GraphicsRenderer::Wgpu(s.create_renderer(hwnd)?))
            }
        }
    }

    pub(crate) fn recover_renderer(&self, renderer: &mut GraphicsRenderer) -> Result<()> {
        match (self, renderer) {
            #[cfg(feature = "d3d11")]
            (Self::D3d11(s), GraphicsRenderer::D3d11(r)) => s.recover_renderer(r),
            #[cfg(feature = "wgpu")]
            (Self::Wgpu(_), GraphicsRenderer::Wgpu(r)) => r.recover(),
            #[allow(unreachable_patterns)]
            _ => anyhow::bail!("a renderer from another kind of session"),
        }
    }

    pub(crate) fn same_session(&self, other: &Self) -> bool {
        match (self, other) {
            #[cfg(feature = "d3d11")]
            (Self::D3d11(a), Self::D3d11(b)) => a.same_session(b),
            #[cfg(feature = "wgpu")]
            (Self::Wgpu(a), Self::Wgpu(b)) => a.same_session(b),
            #[allow(unreachable_patterns)]
            _ => false,
        }
    }
}

impl GraphicsRenderer {
    pub(crate) fn resize(&mut self, size: Size<DevicePixels>) {
        match self {
            #[cfg(feature = "d3d11")]
            Self::D3d11(r) => r.resize(size),
            #[cfg(feature = "wgpu")]
            Self::Wgpu(r) => r.renderer.update_drawable_size(size),
        }
    }

    pub(crate) fn mark_drawable(&mut self) {
        match self {
            #[cfg(feature = "d3d11")]
            Self::D3d11(r) => r.mark_drawable(),
            #[cfg(feature = "wgpu")]
            Self::Wgpu(_) => {}
        }
    }

    pub(crate) fn draw(&mut self, scene: &Scene, background_appearance: WindowBackgroundAppearance) -> Result<()> {
        match self {
            #[cfg(feature = "d3d11")]
            Self::D3d11(r) => r.draw(scene, background_appearance),
            #[cfg(feature = "wgpu")]
            Self::Wgpu(r) => {
                let _ = background_appearance;
                if r.renderer.device_lost() {
                    r.recover()?;
                }
                r.renderer.draw(scene);
                Ok(())
            }
        }
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn render_to_image(
        &mut self,
        scene: &Scene,
        background_appearance: WindowBackgroundAppearance,
    ) -> Result<image::RgbaImage> {
        match self {
            #[cfg(feature = "d3d11")]
            Self::D3d11(r) => r.render_to_image(scene, background_appearance),
            #[cfg(feature = "wgpu")]
            Self::Wgpu(_) => anyhow::bail!("rendering to an image isn't done on wgpu here"),
        }
    }

    pub(crate) fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        match self {
            #[cfg(feature = "d3d11")]
            Self::D3d11(r) => r.sprite_atlas(),
            #[cfg(feature = "wgpu")]
            Self::Wgpu(r) => r.renderer.sprite_atlas().clone(),
        }
    }

    pub(crate) fn gpu_context(&self) -> Option<gpui::GpuContext> {
        match self {
            #[cfg(feature = "d3d11")]
            Self::D3d11(r) => r.device().map(|(device, context)| gpui::GpuContext::D3D11 { device, context }),
            #[cfg(feature = "wgpu")]
            Self::Wgpu(r) => r.renderer.gpu_context(),
        }
    }

    pub(crate) fn gpu_specs(&self) -> Result<GpuSpecs> {
        match self {
            #[cfg(feature = "d3d11")]
            Self::D3d11(r) => r.gpu_specs(),
            #[cfg(feature = "wgpu")]
            Self::Wgpu(r) => r.renderer.gpu_specs().ok_or_else(|| anyhow::anyhow!("no GPU specs")),
        }
    }
}

/// GPUI's wgpu renderer on a Win32 window.
#[cfg(feature = "wgpu")]
mod wgpu_session {
    use std::num::NonZeroIsize;
    use std::rc::Rc;

    use anyhow::Result;
    use gpui::{DevicePixels, Size};
    use gpui_renderer_wgpu::{GpuContext, WgpuRenderer, WgpuSurfaceConfig};
    use raw_window_handle as rwh;
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{GWLP_HINSTANCE, GetClientRect, GetWindowLongPtrW};

    /// The GPU context the windows share.
    #[derive(Clone, Default)]
    pub(crate) struct Session {
        context: GpuContext,
    }

    impl Session {
        pub(crate) fn same_session(&self, other: &Self) -> bool {
            Rc::ptr_eq(&self.context, &other.context)
        }

        pub(crate) fn create_renderer(&self, hwnd: HWND) -> Result<Renderer> {
            let window = Win32Window { hwnd: hwnd.0 as isize };
            let mut rect = RECT::default();
            unsafe { GetClientRect(hwnd, &mut rect)? };
            let size = Size {
                width: DevicePixels((rect.right - rect.left).max(1)),
                height: DevicePixels((rect.bottom - rect.top).max(1)),
            };
            let config = WgpuSurfaceConfig { size, transparent: false, preferred_present_mode: None };
            let renderer = WgpuRenderer::new(self.context.clone(), &window, config, None)?;
            Ok(Renderer { renderer, window })
        }
    }

    pub(crate) struct Renderer {
        pub(crate) renderer: WgpuRenderer,
        window: Win32Window,
    }

    impl Renderer {
        pub(crate) fn recover(&mut self) -> Result<()> {
            self.renderer.recover(&self.window)
        }
    }

    /// The window's handles, as wgpu takes them.
    #[derive(Clone, Copy, Debug)]
    struct Win32Window {
        hwnd: isize,
    }

    impl rwh::HasWindowHandle for Win32Window {
        fn window_handle(&self) -> Result<rwh::WindowHandle<'_>, rwh::HandleError> {
            let hwnd = NonZeroIsize::new(self.hwnd).ok_or(rwh::HandleError::Unavailable)?;
            let mut handle = rwh::Win32WindowHandle::new(hwnd);
            let instance = unsafe { GetWindowLongPtrW(HWND(self.hwnd as *mut _), GWLP_HINSTANCE) };
            handle.hinstance = NonZeroIsize::new(instance);
            // SAFETY: the window outlives its renderer.
            Ok(unsafe { rwh::WindowHandle::borrow_raw(handle.into()) })
        }
    }

    impl rwh::HasDisplayHandle for Win32Window {
        fn display_handle(&self) -> Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
            Ok(rwh::DisplayHandle::windows())
        }
    }
}
