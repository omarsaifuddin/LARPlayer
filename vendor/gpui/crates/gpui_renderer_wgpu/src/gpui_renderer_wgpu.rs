// Changed by LARPlayer; see NOTICE.
mod cosmic_text_system;
mod surface;
mod wgpu_atlas;
mod wgpu_context;
mod wgpu_renderer;

pub use cosmic_text_system::*;
pub use surface::*;
pub use wgpu;
pub use wgpu_atlas::*;
pub use wgpu_context::*;
#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
pub use wgpu_renderer::WgpuHeadlessRenderer;
pub use wgpu_renderer::{GpuContext, WgpuRenderer, WgpuSurfaceConfig};

/// candycane: the renderer's wgpu device for the app, process-wide, with a generation that
/// changes when the device does. Prefer the window-scoped [`crate::context`]; show what you
/// render with [`crate::surface`].
pub mod external {
    use std::sync::{Arc, Mutex};

    struct Shared {
        device: Option<(Arc<wgpu::Device>, Arc<wgpu::Queue>, wgpu::TextureFormat)>,
        /// Bumped when the device is replaced: textures made on the old one are gone.
        generation: u64,
    }

    static SHARED: Mutex<Shared> = Mutex::new(Shared { device: None, generation: 0 });

    /// The renderer's device, queue and atlas colour format, and which device it is.
    pub fn device() -> Option<(Arc<wgpu::Device>, Arc<wgpu::Queue>, wgpu::TextureFormat, u64)> {
        let s = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        s.device.clone().map(|(d, q, f)| (d, q, f, s.generation))
    }

    pub(crate) fn set_device(device: &Arc<wgpu::Device>, queue: &Arc<wgpu::Queue>, format: wgpu::TextureFormat) {
        let mut s = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        if s.device.as_ref().is_some_and(|(d, _, _)| Arc::ptr_eq(d, device)) {
            return;
        }
        s.device = Some((device.clone(), queue.clone(), format));
        s.generation += 1;
    }
}
