use super::*;
/// A drawn frame of the sheet: the first row it covers, its pixels, the size of the
/// whole image it was drawn for, and the moment it shows.
pub struct Frame {
    first: usize,
    pixels: image::RgbaImage,
    size: (usize, usize),
    t: f32,
    sparkles: f32,
}

/// Device pixels across to each column of the drawn sheet. The sheet only changes
/// smoothly across (its shade runs straight between mesh columns some 16 pixels apart),
/// so every other column, stretched back out by the GPU, looks the same while half the
/// bytes go up to it each frame (and half the drawing): uploading a full-size frame 45
/// times a second cost several percent of the GPU. Every fourth column shows steps along
/// the steepest folds.
const X_STEP: usize = 2;

/// The sheet `t` seconds in, for an image `size` device pixels across and down.
pub fn draw_frame(wave: &mut Wave, t: f32, look: XrbLook, size: (usize, usize)) -> Option<Frame> {
    let across = size.0.div_ceil(X_STEP).max(2);
    draw(wave, t, look, across, size.1).map(|(first, pixels)| Frame {
        first,
        pixels: pad_sides(&pixels),
        size,
        t,
        sparkles: look.sparkles,
    })
}

/// `pixels` with its outer columns repeated once more at each side, so stretching it
/// never blends in whatever lies next to it in GPUI's atlas; those extra columns are
/// drawn just outside the window.
fn pad_sides(pixels: &image::RgbaImage) -> image::RgbaImage {
    let (w, h) = pixels.dimensions();
    image::RgbaImage::from_fn(w + 2, h, |x, y| *pixels.get_pixel(x.saturating_sub(1).min(w - 1), y))
}

/// The sheet as it's on screen: the newest frame from the drawing thread, made into
/// GPUI's image when first shown, and freed once a newer one replaces it.
#[derive(Default)]
pub struct Shown {
    pending: Option<Frame>,
    image: Option<(Arc<RenderImage>, usize, (usize, usize), f32, f32)>,
}

impl Shown {
    pub fn put(&mut self, frame: Frame) {
        self.pending = Some(frame);
    }
}
impl Shown {
    pub(super) fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window) -> Option<(f32, f32)> {
        let w = f32::from(bounds.size.width);
        if let Some(frame) = self.pending.take() {
            let image = Arc::new(RenderImage::new([image::Frame::new(frame.pixels)]));
            if let Some((old, ..)) = self.image.replace((image, frame.first, frame.size, frame.t, frame.sparkles)) {
                window.drop_image(old).ok();
            }
        }
        let Some((image, first, _, t, sparkles)) = &self.image else {
            return None;
        };
        let (t, sparkles) = (*t, *sparkles);
        // Stretched across to the window, its padding columns just outside it; down, one
        // texel to a device pixel, so filtering never reaches past its top or bottom (GPUI
        // packs images into an atlas with no gap between them).
        let device = window.scale_factor();
        let drawn = image.size(0);
        let texel = w / (drawn.width.0 as f32 - 2.).max(1.);
        let image_bounds = Bounds::new(
            point(bounds.origin.x - px(texel), bounds.origin.y + px(*first as f32 / device)),
            size(px(w + 2. * texel), px(drawn.height.0 as f32 / device)),
        );
        window
            .paint_image(image_bounds, image_bounds, Corners::default(), image.clone(), 0, false)
            .ok();

        Some((t, sparkles))
    }
}
