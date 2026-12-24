//! The Album colours backdrop on macOS, on a layer of its own beneath GPUI's view.
//!
//! GPUI redraws and recomposites the whole window whenever anything changes, so the
//! drifting washes used to redraw the entire UI at 30 fps. This view sits below the GPUI
//! view in the same window: the window is made transparent while it shows, GPUI draws only
//! its translucent UI over it and only when that UI changes, and the backdrop keeps its
//! cadence independently (also while the window is visible but not focused). WindowServer
//! composites the two layers.

use anyhow::Context as _;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSAutoresizingMaskOptions, NSView, NSWindowOrderingMode};
use objc2_core_foundation::{CFData, CFRetained};
use objc2_core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo, kCGColorSpaceSRGB,
};
use objc2_quartz_core::{CALayer, CATransaction, CAAutoresizingMask, kCAGravityResize, kCAFilterLinear};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::ptr;
use std::sync::Arc;

/// A CGImage from raw BGRA bytes (row 0 at the top). `premultiplied` selects
/// premultiplied-alpha BGRA for masks; otherwise the alpha byte is skipped and the image
/// is opaque.
pub(crate) fn cg_image(
    bytes: &[u8],
    width: usize,
    height: usize,
    space: &CGColorSpace,
    premultiplied: bool,
) -> anyhow::Result<CFRetained<CGImage>> {
    anyhow::ensure!(width > 0 && height > 0 && bytes.len() >= width * height * 4, "bad image size");
    let data = unsafe { CFData::new(None, bytes.as_ptr(), bytes.len() as isize) }.context("making image data")?;
    let provider = CGDataProvider::with_cf_data(Some(&data)).context("making image provider")?;
    let alpha = if premultiplied { CGImageAlphaInfo::PremultipliedFirst } else { CGImageAlphaInfo::NoneSkipFirst };
    let bitmap_info = CGBitmapInfo(alpha.0 | CGImageByteOrderInfo::Order32Little.0);
    // SAFETY: The provider holds `width * height * 4` bytes, matching the row bytes and
    // 32-bit BGRA format; the colour space outlives the call.
    unsafe {
        CGImage::new(
            width,
            height,
            8,
            32,
            width * 4,
            Some(space),
            bitmap_info,
            Some(&provider),
            ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
    .context("creating CGImage")
}

/// A layer under GPUI's view showing the window's baked backdrop.
pub struct Backdrop {
    view: Retained<NSView>,
    layer: Retained<CALayer>,
    shown: bool,
    _space: CFRetained<CGColorSpace>,
}

impl Backdrop {
    /// Adds the layer beneath GPUI's view in `window`, hidden until [`Self::set_shown`].
    /// `None` if the window handle isn't an AppKit view (it always is on macOS).
    pub fn new(window: &gpui::Window) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let handle = <gpui::Window as HasWindowHandle>::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return None;
        };
        // SAFETY: GPUI's macOS window handle is its live content view, and this runs on
        // the main thread from the UI (a window-level callback).
        let gpui_view: &NSView = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
        // SAFETY: The superview is alive while the window is; also main-thread only.
        let content = unsafe { gpui_view.superview() }?;

        let view = NSView::initWithFrame(NSView::alloc(mtm), gpui_view.frame());
        view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
        view.setHidden(true);
        content.addSubview_positioned_relativeTo(&view, NSWindowOrderingMode::Below, Some(gpui_view));
        view.setWantsLayer(true);
        // The view's AppKit layer sizes with it; the backdrop image is a sublayer of
        // that, resized by its own autoresizing mask as GPUI's Metal layer is.
        let host = view.layer()?;
        let layer = CALayer::layer();
        layer.setFrame(view.bounds());
        layer.setAutoresizingMask(CAAutoresizingMask::LayerWidthSizable | CAAutoresizingMask::LayerHeightSizable);
        layer.setOpaque(true);
        // SAFETY: The gravity and filter names are immutable Core Animation constants.
        unsafe {
            layer.setContentsGravity(kCAGravityResize);
            layer.setMagnificationFilter(kCAFilterLinear);
            layer.setMinificationFilter(kCAFilterLinear);
        }
        host.addSublayer(&layer);
        let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
        Some(Self {
            view,
            layer,
            shown: false,
            _space: space,
        })
    }

    /// The view the backdrop image sits in, beneath GPUI's view.
    pub fn view(&self) -> &NSView {
        &self.view
    }

    /// Shows or hides the layer (the Album theme uses it; the other themes paint their own
    /// backdrop in GPUI).
    pub fn set_shown(&mut self, shown: bool) {
        if self.shown != shown {
            self.shown = shown;
            self.view.setHidden(!shown);
        }
    }

    /// The view's size in logical pixels, keeping the image layer on it.
    pub fn size(&mut self) -> (f32, f32) {
        let bounds = self.view.bounds();
        let frame = self.layer.frame();
        if (frame.size.width - bounds.size.width).abs() > 0.5 || (frame.size.height - bounds.size.height).abs() > 0.5 {
            self.layer.setFrame(bounds);
        }
        (bounds.size.width as f32, bounds.size.height as f32)
    }

    /// Sets the layer's image to `pixels`, opaque straight BGRA with the window's aspect.
    pub fn put(&mut self, pixels: Arc<image::RgbaImage>) -> anyhow::Result<()> {
        let (width, height) = (pixels.width() as usize, pixels.height() as usize);
        if width == 0 || height == 0 {
            return Ok(());
        }
        // The layer keeps the CGImage; the bytes are copied into a CFData that the
        // provider and image retain.
        let image = cg_image(pixels.as_raw(), width, height, &self._space, false)?;
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        // SAFETY: CALayer.contents takes a CGImage (a CFType bridged through `id`), which
        // the layer retains; `image` stays alive until after `setContents` returns.
        unsafe {
            let contents: &AnyObject = &*(image.as_ref() as *const CGImage as *const AnyObject);
            self.layer.setContents(Some(contents));
        }
        CATransaction::commit();
        Ok(())
    }
}

impl Drop for Backdrop {
    fn drop(&mut self) {
        self.view.removeFromSuperview();
    }
}

/// Plain Aero bubbles only need changes to layer positions. Keep the wallpaper and
/// the GPUI drawable intact, with a second, clipped film above opaque cover art.
pub struct Films {
    under: Retained<CALayer>,
    over: Retained<CALayer>,
    space: CFRetained<CGColorSpace>,
    wallpaper: Option<Arc<image::RgbaImage>>,
    images: std::collections::HashMap<(u32, bool), CFRetained<CGImage>>,
    sprites: Vec<Film>,
    clips: Vec<gpui::Bounds<gpui::Pixels>>,
}

struct Film {
    layer: Retained<CALayer>,
    side: u32,
    clip: Option<Retained<CALayer>>,
}

impl Film {
    fn new(parent: &CALayer, front: bool) -> Self {
        let layer = CALayer::layer();
        let clip = front.then(|| {
            let clip = CALayer::layer();
            clip.setMasksToBounds(true);
            parent.addSublayer(&clip);
            clip
        });
        clip.as_deref().unwrap_or(parent).addSublayer(&layer);
        Self { layer, clip, side: 0 }
    }

    // Both passes draw the entire sprite. Clip the foreground in window coordinates
    // so it always samples the same part of the rim as the background.
    fn place(&self, mut frame: objc2_core_foundation::CGRect, cover: objc2_core_foundation::CGRect) {
        if let Some(clip) = &self.clip {
            clip.setFrame(cover);
            frame.origin.x -= cover.origin.x;
            frame.origin.y -= cover.origin.y;
        }
        self.layer.setFrame(frame);
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        self.clip.as_deref().unwrap_or(&self.layer).removeFromSuperlayer();
    }
}

impl Films {
    pub fn new(window: &gpui::Window, backdrop: &Backdrop) -> Option<Self> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else { return None };
        // SAFETY: Same main-thread GPUI content view as Backdrop::new.
        let view = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
        Some(Self {
            under: backdrop.layer.clone(),
            over: view.layer()?,
            space: backdrop._space.clone(),
            wallpaper: None,
            images: Default::default(),
            sprites: Vec::new(),
            clips: Vec::new(),
        })
    }

    pub fn show(&mut self, backdrop: &mut Backdrop, wall: Arc<image::RgbaImage>) -> bool {
        if self.wallpaper.as_ref().is_none_or(|old| !Arc::ptr_eq(old, &wall)) {
            if backdrop.put(wall.clone()).is_err() {
                return false;
            }
            self.wallpaper = Some(wall);
        }
        true
    }

    pub fn clear(&mut self) {
        self.wallpaper = None;
        self.sprites.clear();
        self.images.clear();
        self.clips.clear();
    }

    pub fn set_clips(&mut self, clips: impl Iterator<Item = gpui::Bounds<gpui::Pixels>>) {
        self.clips.clear();
        self.clips.extend(clips);
    }

    pub fn update(&mut self, bubbles: &[crate::aero::Bubble], scale: f32, dim: f32) {
        use gpui::{point, px, size, Bounds};
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        let mut used = 0;
        // Keep the base sprites in stable slots even as cover intersections change.
        for front in [false, true] {
            let parent = if front { &self.over } else { &self.under };
            let height = parent.bounds().size.height;
            for b in bubbles {
                let d = 2. * b.r;
                let rect = Bounds::new(point(px(b.x - b.r), px(b.y - b.r)), size(px(d), px(d)));
                let side = (d * scale).round().max(2.) as u32;
                let frame = film_frame(rect, height);
                let mut place = |cover| {
                    if used == self.sprites.len() {
                        self.sprites.push(Film::new(parent, front));
                    } else if self.sprites[used].clip.is_some() != front {
                        self.sprites[used] = Film::new(parent, front);
                    }
                    let film = &mut self.sprites[used];
                    if film.side != side {
                        let image = match self.images.entry((side, front)) {
                            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                            std::collections::hash_map::Entry::Vacant(entry) => {
                                let Ok(image) = film_image(side, if front { dim } else { 1. }, &self.space) else { return };
                                entry.insert(image)
                            }
                        };
                        // SAFETY: CALayer retains the bridged CGImage, as in Backdrop::put.
                        unsafe { film.layer.setContents(Some(&*(image.as_ref() as *const CGImage as *const AnyObject))) };
                        // Only trim the symmetric one-texel GPUI atlas padding.
                        let inset = 1. / (side as f64 + 2.);
                        let span = 1. - 2. * inset;
                        use objc2_core_foundation::{CGPoint, CGRect, CGSize};
                        film.layer.setContentsRect(CGRect::new(CGPoint::new(inset, inset), CGSize::new(span, span)));
                        film.side = side;
                    }
                    used += 1;
                    film.place(frame, cover);
                };
                if front {
                    for clip in &self.clips {
                        if rect.intersects(clip) {
                            place(film_frame(*clip, height));
                        }
                    }
                } else {
                    place(frame);
                }
            }
        }
        self.sprites.truncate(used);
        CATransaction::commit();
    }
}

// Both backing views use AppKit's bottom-left origin.
fn film_frame(rect: gpui::Bounds<gpui::Pixels>, height: f64) -> objc2_core_foundation::CGRect {
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    let x = f32::from(rect.origin.x) as f64;
    let y = f32::from(rect.origin.y) as f64;
    let w = f32::from(rect.size.width) as f64;
    let h = f32::from(rect.size.height) as f64;
    CGRect::new(CGPoint::new(x, height - y - h), CGSize::new(w, h))
}

fn film_image(side: u32, dim: f32, space: &CGColorSpace) -> anyhow::Result<CFRetained<CGImage>> {
    let sprite = crate::aero::sprite(side, dim);
    let mut bytes = sprite.as_bytes(0).context("missing bubble sprite")?.to_vec();
    for pixel in bytes.chunks_exact_mut(4) {
        let alpha = pixel[3] as u16;
        for c in &mut pixel[..3] {
            *c = ((*c as u16 * alpha + 127) / 255) as u8;
        }
    }
    let n = side as usize + 2;
    cg_image(&bytes, n, n, space, true)
}

#[cfg(test)]
mod film_tests {
    use super::*;
    use gpui::{Bounds, point, px, size};

    #[test]
    fn cover_crop_keeps_film_aligned_with_underlay() {
        let root = CALayer::layer();
        let back = Film::new(&root, false);
        let front = Film::new(&root, true);
        let cover = film_frame(Bounds::new(point(px(224.), px(102.)), size(px(168.), px(168.))), 760.);
        // Pin the centre near each edge and corner, including asymmetric vertical cuts.
        for (x, y) in [(240., 111.), (310., 260.), (210., 190.), (400., 130.), (340.5, 239.25)] {
            let bubble = Bounds::new(point(px(x - 104.), px(y - 104.)), size(px(208.), px(208.)));
            let frame = film_frame(bubble, 760.);
            back.place(frame, frame);
            front.place(frame, cover);
            let clip = front.clip.as_ref().unwrap();
            assert!(clip.masksToBounds());
            assert_eq!(clip.frame(), cover);
            let in_window = |film: &Film| film.layer.convertRect_toLayer(film.layer.bounds(), Some(&root));
            assert_eq!(in_window(&front), in_window(&back));
            assert_eq!(front.layer.contentsRect(), back.layer.contentsRect());
        }
    }
}
