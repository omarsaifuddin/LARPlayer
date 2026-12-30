use super::*;
use gpui_webgl::Snapshot;

/// The wave at a moment: its heights (made off the main thread) and how to draw them.
pub struct Frame {
    heights: Arc<Vec<f32>>,
    size: [usize; 2],
    t: f32,
    look: XrbLook,
    sparkles: f32,
}

/// The CPU's share of a frame: the heights. The GPU evaluates the mesh (`gpu`).
pub fn draw_frame(wave: &mut Wave, t: f32, look: XrbLook, size: (usize, usize)) -> Option<Frame> {
    if size.0 == 0 || size.1 == 0 {
        return None;
    }
    Some(Frame { heights: gpu::heights(wave, t, look), size: [size.0, size.1], t, look, sparkles: look.sparkles })
}

#[derive(Default)]
pub struct Shown {
    gpu: Option<gpu::GpuWave>,
    current: Option<(Arc<Snapshot>, f32, f32)>,
}
impl Shown {
    fn update(&mut self, frame: Frame) -> anyhow::Result<()> {
        if self.gpu.is_none() {
            self.gpu = Some(gpu::GpuWave::new()?);
        }
        let size = frame.size.map(|v| v as u32);
        let snapshot = self.gpu.as_mut().unwrap().frame_from(frame.heights, frame.t, frame.look, size)?;
        self.current = Some((snapshot, frame.t, frame.sparkles));
        Ok(())
    }
    pub fn put(&mut self, frame: Frame) {
        if let Err(e) = self.update(frame) {
            eprintln!("XRB wave: {e:#}");
        }
    }
    pub(super) fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window) -> Option<(f32, f32)> {
        let (frame, t, sparkles) = self.current.as_ref()?;
        if let Err(e) = frame.paint(window, bounds) {
            eprintln!("XRB wave: {e:#}");
        }
        Some((*t, *sparkles))
    }
}

#[test]
#[ignore = "requires Metal"]
fn wave_pixels() -> anyhow::Result<()> {
    use gpui::{
        AlphaMode, ContentMask, Corners, DevicePixels, PaintSurface, PlatformHeadlessRenderer,
        ScaledPixels,
    };
    use gpui_renderer_metal::MetalHeadlessRenderer;
    let mut renderer = MetalHeadlessRenderer::new()?;
    let mut shown = Shown::default();
    let mut wave = Wave::default();
    let look = XrbLook::default();
    let mut reference = Wave::default();
    for t in [1., 2., 4.] {
        shown.update(draw_frame(&mut wave, t, look, (640, 360)).unwrap())?;
        let bounds = Bounds {
            origin: Default::default(),
            size: size(ScaledPixels(640.), ScaledPixels(360.)),
        };
        let mut scene = gpui::Scene::default();
        scene.insert_primitive(PaintSurface {
            order: 0,
            bounds,
            content_mask: ContentMask { bounds },
            corner_radii: Corners::default(),
            opacity: 1.,
            alpha_mode: AlphaMode::Straight,
            source: gpui::SurfaceSource::Metal(Arc::new(gpui_webgl::backend::metal::Frame(shown.current.as_ref().unwrap().0.clone()))),
        });
        scene.finish();
        let img =
            renderer.render_scene_to_image(&scene, size(DevicePixels(640), DevicePixels(360)))?;
        let (first, cpu) = draw(&mut reference, t, look, 640, 360).unwrap();
        let mut error = 0u64;
        let mut total = 0u64;
        let width = img.size().width.0 as u32;
        for (i, p) in img.pixels().iter().enumerate() {
            let x = i as u32 % width;
            let y = i as u32 / width;
            let v = cpu
                .get_pixel_checked(x, y.wrapping_sub(first as u32))
                .map_or(0, |v| v[3]);
            error += p[0].abs_diff(v) as u64;
            total += v as u64;
        }
        eprintln!("relative wave error {}", error as f64 / total as f64);
        assert!(total > 0 && error * 4 < total);
    }
    let start = std::time::Instant::now();
    for i in 0..20 {
        shown.update(draw_frame(&mut wave, 5. + i as f32 / 60., look, (2880, 1800)).unwrap())?;
    }
    eprintln!("mesh prep {:?}", start.elapsed() / 20);
    let start = std::time::Instant::now();
    for i in 0..3 {
        std::hint::black_box(draw(&mut reference, 5. + i as f32 / 60., look, 1440, 1800));
    }
    eprintln!("CPU raster {:?}", start.elapsed() / 3);
    Ok(())
}
