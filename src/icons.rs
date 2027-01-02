//! Icons and glass shines, rasterised once into small images and cached. GPUI re-rasterises
//! vector paths every frame, which under the moving bubbles was a fifth of the window's GPU
//! time; a cached image is one textured quad.

use gpui::{Bounds, ContentMask, Pixels, RenderImage, Rgba, Window, point, size};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

#[cfg(windows)]
pub mod caption;
mod controls;
mod navigation;
pub use controls::Control;
pub use navigation::Nav;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Glyph {
    Prev,
    Play,
    Pause,
    Next,
    Speaker,
    Muted,
    /// The PS3 music player's set, wider than tall (see `aspect`).
    XrbPrev,
    XrbPlay,
    XrbPause,
    XrbNext,
    /// A loop of arrows.
    XrbRepeat,
    /// The loop with a 1 in it.
    XrbRepeatOne,
    /// Two crossing arrows.
    Shuffle,
    /// A circling arrow.
    Repeat,
    /// The circling arrow with a 1 in it.
    RepeatOne,
}

type Shape = Vec<(f32, f32)>;

impl Glyph {
    /// How wide the icon is for its height.
    pub fn aspect(self) -> f32 {
        match self {
            Glyph::XrbPrev | Glyph::XrbNext => 1.5,
            Glyph::XrbPlay => 1.2,
            Glyph::XrbPause => 0.9,
            Glyph::XrbRepeat | Glyph::XrbRepeatOne => 2.2,
            _ => 1.,
        }
    }

    /// The icon's shapes, `aspect` wide and 1 tall.
    fn shapes(self) -> Vec<Shape> {
        let rect = |x0: f32, y0: f32, x1: f32, y1: f32| vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
        // A bar `w` wide along a line.
        let bar = |(x0, y0): (f32, f32), (x1, y1): (f32, f32), w: f32| {
            let (dx, dy) = (x1 - x0, y1 - y0);
            let n = w / 2. / (dx * dx + dy * dy).sqrt();
            let (nx, ny) = (-dy * n, dx * n);
            vec![(x0 + nx, y0 + ny), (x1 + nx, y1 + ny), (x1 - nx, y1 - ny), (x0 - nx, y0 - ny)]
        };
        // A band of a ring round the speaker's mouth, from `r` to `r + w`.
        let arc = |r: f32, w: f32| {
            let at = |r: f32, k: usize| {
                let a = (-45. + 90. * k as f32 / 8.).to_radians();
                (0.42 + r * a.cos(), 0.5 + r * a.sin())
            };
            (0..=8).map(|k| at(r + w, k)).chain((0..=8).rev().map(|k| at(r, k))).collect()
        };
        // A half ring round (cx, 0.5), radius r to r + w, on the left (or right) side.
        let half = |cx: f32, r: f32, w: f32, left: bool| {
            let at = |r: f32, k: usize| {
                let a = (90. + 180. * k as f32 / 12.).to_radians();
                let (x, y) = (r * a.cos(), r * a.sin());
                (cx + if left { x } else { -x }, 0.5 + y)
            };
            (0..=12).map(|k| at(r + w, k)).chain((0..=12).rev().map(|k| at(r, k))).collect::<Shape>()
        };
        // The PS3's repeat: a flat loop, an arrow on its top run (going right) and one on
        // its bottom run (going left).
        let repeat = vec![
            half(0.42, 0.27, 0.1, true),
            half(1.78, 0.27, 0.1, false),
            rect(0.42, 0.13, 1.32, 0.23),
            vec![(1.32, 0.03), (1.32, 0.33), (1.62, 0.18)],
            rect(0.88, 0.77, 1.78, 0.87),
            vec![(0.88, 0.67), (0.88, 0.97), (0.58, 0.82)],
        ];
        let mirror = |shapes: Vec<Shape>, width: f32| -> Vec<Shape> {
            shapes.into_iter().map(|s| s.into_iter().map(|(x, y)| (width - x, y)).collect()).collect()
        };
        let xrb_prev = vec![
            rect(0.06, 0.14, 0.14, 0.86),
            vec![(0.8, 0.2), (0.8, 0.8), (0.16, 0.5)],
            vec![(1.44, 0.2), (1.44, 0.8), (0.8, 0.5)],
        ];
        // A band of a ring round (cx, cy), radius r to r + w, from angle a0 to a1 (degrees,
        // clockwise from the right), with an arrowhead at a1 pointing on round.
        let circling = |cx: f32, cy: f32, r: f32, w: f32, a0: f32, a1: f32| {
            let at = |r: f32, a: f32| (cx + r * a.to_radians().cos(), cy + r * a.to_radians().sin());
            let angle = |k: usize| a0 + (a1 - a0) * k as f32 / 20.;
            let band: Shape = (0..=20).map(|k| at(r + w, angle(k))).chain((0..=20).rev().map(|k| at(r, angle(k)))).collect();
            let (mid, a) = (r + w / 2., a1.to_radians());
            let (px, py) = (cx + mid * a.cos(), cy + mid * a.sin());
            let turn = (a1 - a0).signum();
            let (tx, ty) = (-a.sin() * turn, a.cos() * turn);
            let (nx, ny) = (a.cos(), a.sin());
            let head = vec![(px + nx * w * 1.4, py + ny * w * 1.4), (px + tx * w * 1.7, py + ty * w * 1.7), (px - nx * w * 1.4, py - ny * w * 1.4)];
            vec![band, head]
        };
        let speaker = vec![(0.04, 0.36), (0.2, 0.36), (0.44, 0.12), (0.44, 0.88), (0.2, 0.64), (0.04, 0.64)];
        let skip = vec![
            rect(0.08, 0.2, 0.18, 0.8),
            vec![(0.54, 0.2), (0.54, 0.8), (0.18, 0.5)],
            vec![(0.9, 0.2), (0.9, 0.8), (0.54, 0.5)],
        ];
        match self {
            Glyph::Play => vec![vec![(0.24, 0.08), (0.24, 0.92), (0.94, 0.5)]],
            Glyph::Pause => vec![rect(0.2, 0.1, 0.4, 0.9), rect(0.6, 0.1, 0.8, 0.9)],
            Glyph::Prev => skip,
            Glyph::Next => skip.into_iter().map(|s| s.into_iter().map(|(x, y)| (1. - x, y)).collect()).collect(),
            Glyph::Speaker => vec![speaker, arc(0.14, 0.08), arc(0.32, 0.08)],
            Glyph::Muted => vec![speaker, bar((0.6, 0.34), (0.92, 0.66), 0.09), bar((0.6, 0.66), (0.92, 0.34), 0.09)],
            Glyph::XrbPrev => xrb_prev,
            Glyph::XrbNext => mirror(xrb_prev, 1.5),
            Glyph::XrbPlay => vec![vec![(0.12, 0.1), (0.12, 0.9), (1.12, 0.5)]],
            Glyph::XrbPause => vec![rect(0.1, 0.12, 0.37, 0.88), rect(0.53, 0.12, 0.8, 0.88)],
            Glyph::XrbRepeat => repeat,
            Glyph::XrbRepeatOne => repeat.into_iter().chain([rect(1.04, 0.36, 1.16, 0.64)]).collect(),
            Glyph::Shuffle => vec![
                rect(0.06, 0.23, 0.3, 0.33),
                bar((0.28, 0.28), (0.62, 0.72), 0.1),
                rect(0.6, 0.67, 0.74, 0.77),
                vec![(0.72, 0.56), (0.72, 0.88), (0.96, 0.72)],
                rect(0.06, 0.67, 0.3, 0.77),
                bar((0.28, 0.72), (0.62, 0.28), 0.1),
                rect(0.6, 0.23, 0.74, 0.33),
                vec![(0.72, 0.12), (0.72, 0.44), (0.96, 0.28)],
            ],
            Glyph::Repeat => circling(0.5, 0.54, 0.25, 0.11, -50., 225.),
            Glyph::RepeatOne => circling(0.5, 0.54, 0.25, 0.11, -50., 225.)
                .into_iter()
                .chain([rect(0.455, 0.4, 0.545, 0.68)])
                .collect(),
        }
    }
}

fn inside(shape: &[(f32, f32)], x: f32, y: f32) -> bool {
    let mut odd = false;
    let mut j = shape.len() - 1;
    for i in 0..shape.len() {
        let ((xi, yi), (xj, yj)) = (shape[i], shape[j]);
        if (yi > y) != (yj > y) && x < xi + (y - yi) / (yj - yi) * (xj - xi) {
            odd = !odd;
        }
        j = i;
    }
    odd
}

/// How much of the pixel at (`x`, `y`) of a `side`-pixel square the shapes cover, shifted
/// down `dy` pixels: 4x4 samples.
fn coverage(shapes: &[Shape], side: f32, x: u32, y: u32, dy: f32) -> f32 {
    coverage_at(shapes, side, x as f32, y as f32 - dy)
}

/// The same at any pixel position, inside the square or not.
fn coverage_at(shapes: &[Shape], side: f32, x: f32, y: f32) -> f32 {
    let mut hits = 0;
    for i in 0..4 {
        for j in 0..4 {
            let (u, v) = ((x + (i as f32 + 0.5) / 4.) / side, (y + (j as f32 + 0.5) / 4.) / side);
            if shapes.iter().any(|s| inside(s, u, v)) {
                hits += 1;
            }
        }
    }
    hits as f32 / 16.
}

/// Straight alpha in GPUI's BGRA order.
fn bgra(c: [f32; 3], a: f32) -> image::Rgba<u8> {
    let q = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    image::Rgba([q(c[2]), q(c[1]), q(c[0]), q(a)])
}

/// A `w` x `h` image with a texel more all round it, for `paint`: a copy of its edge, so
/// smoothing at the clip blends the edge with itself, not with black.
pub fn padded(w: u32, h: u32, f: impl Fn(u32, u32) -> image::Rgba<u8>) -> image::RgbaImage {
    image::RgbaImage::from_fn(w + 2, h + 2, |x, y| f(x.clamp(1, w) - 1, y.clamp(1, h) - 1))
}

/// Paints a `padded` image over `at`, its border just outside and clipped off. GPUI packs
/// images into one texture with no gap between them, so an image scaled smoothly blends
/// its edge with whatever lies next to it, which shows as a noisy square round it.
pub fn paint(at: Bounds<Pixels>, image: Arc<RenderImage>, window: &mut Window) {
    DROPPED.with_borrow_mut(|dropped| {
        for old in dropped.drain(..) {
            window.drop_image(old).ok();
        }
    });
    let texels = image.size(0);
    let texel = size(
        at.size.width / (texels.width.0 as f32 - 2.).max(1.),
        at.size.height / (texels.height.0 as f32 - 2.).max(1.),
    );
    let outset = Bounds::new(at.origin - point(texel.width, texel.height), at.size + texel + texel);
    window.with_content_mask(Some(ContentMask { bounds: at }), |window| {
        window.paint_image(outset, outset, Default::default(), image, 0, false).ok();
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StereoIcon {
    Lyrics,
    Visualizer,
    Speaker,
    Muted,
}

impl StereoIcon {
    fn svg(self) -> &'static str {
        match self {
            Self::Lyrics => include_str!("../assets/icons/stereo98/lyrics.svg"),
            Self::Visualizer => include_str!("../assets/icons/stereo98/visualizer.svg"),
            Self::Speaker => include_str!("../assets/icons/stereo98/speaker.svg"),
            Self::Muted => include_str!("../assets/icons/stereo98/muted.svg"),
        }
    }

    pub fn image(self, side: u32) -> Arc<RenderImage> {
        cached(Key::Stereo(self, side), || {
            let tree = resvg::usvg::Tree::from_str(self.svg(), &resvg::usvg::Options::default())
                .expect("stereo98 icon SVG");
            let mut pixels = resvg::tiny_skia::Pixmap::new(side, side).unwrap();
            let scale = side as f32 / 24.;
            resvg::render(
                &tree,
                resvg::tiny_skia::Transform::from_scale(scale, scale),
                &mut pixels.as_mut(),
            );
            padded(side, side, |x, y| {
                let p = pixels.pixel(x, y).unwrap().demultiply();
                image::Rgba([p.blue(), p.green(), p.red(), p.alpha()])
            })
        })
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Key {
    #[cfg(windows)]
    Caption(caption::Style, caption::Button, bool, u32, u32),
    Navigation(Nav, crate::config::Theme, u32, u16),
    Control(Control, crate::config::Theme, u32, [u16; 3]),
    Stereo(StereoIcon, u32),
    Glyph(Glyph, u32, [u8; 4]),
    Xrb(Glyph, u32),
    Gloss([u32; 3], u32, u32, u32),
}

const MAX_CACHE: usize = 256;

thread_local! {
    static CACHE: RefCell<(u64, HashMap<Key, (u64, Arc<RenderImage>)>)> = RefCell::default();
    static DROPPED: RefCell<Vec<Arc<RenderImage>>> = RefCell::default();
}

fn cached(key: Key, draw: impl FnOnce() -> image::RgbaImage) -> Arc<RenderImage> {
    CACHE.with_borrow_mut(|(tick, cache)| {
        *tick += 1;
        let now = *tick;
        if let Some((used, img)) = cache.get_mut(&key) {
            *used = now;
            return img.clone();
        }
        if cache.len() >= MAX_CACHE
            && let Some(evict) = cache.iter().min_by_key(|(_, (used, _))| *used).map(|(k, _)| k.clone())
            && let Some((_, old)) = cache.remove(&evict)
        {
            DROPPED.with_borrow_mut(|dropped| dropped.push(old));
        }
        let img = Arc::new(RenderImage::new([image::Frame::new(draw())]));
        cache.insert(key, (now, img.clone()));
        img
    })
}

/// `kind` in `color`, `side` device pixels square, over a soft shadow a pixel down so it
/// reads on glass.
pub fn glyph(kind: Glyph, side: u32, color: Rgba) -> Arc<RenderImage> {
    let rgba = [color.r, color.g, color.b, color.a].map(|v| (v * 255.).round() as u8);
    cached(Key::Glyph(kind, side, rgba), || {
        let (shapes, s) = (kind.shapes(), side as f32);
        let drop = (s / 24.).max(1.);
        padded(side, side, |x, y| {
            let face = coverage(&shapes, s, x, y, 0.) * color.a;
            let shadow = coverage(&shapes, s, x, y, drop) * 0.45 * color.a;
            let a = face + shadow * (1. - face);
            let mix = |c: f32| if a > 0. { c * face / a } else { 0. };
            bgra([mix(color.r), mix(color.g), mix(color.b)], a)
        })
    })
}

/// The hue (degrees) Aero's drawn sets are drawn in.
const DRAWN_HUE: f32 = 200.;

/// The hue Aero's navigation icons take, its sliders' own.
pub static AERO_HUE: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(DRAWN_HUE as u16);

/// A colour of Aero's drawn sets (RGB) in a theme of `hue`. Turned, not replaced: the glass
/// deepens in hue toward its edge.
fn turned(rgb: [u8; 3], hue: u16) -> [u8; 3] {
    let [r, g, b] = rgb.map(|v| f32::from(v) / 255.);
    let drawn = gpui::Hsla::from(Rgba { r, g, b, a: 1. });
    let h = (drawn.h + (f32::from(hue) - DRAWN_HUE) / 360.).rem_euclid(1.);
    let c = Rgba::from(gpui::Hsla { h, ..drawn });
    [c.r, c.g, c.b].map(|v| (v * 255.).round() as u8)
}

/// Ribbon's icons in flat white, not the player buttons' greys (`XrbLook::flat_icons`).
pub static FLAT_RIBBON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Default theme's static Light mode: draw dark charcoal icons instead of white ones.
pub static LIGHT_ICONS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn flat_ribbon() -> bool {
    FLAT_RIBBON.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn light_icons() -> bool {
    LIGHT_ICONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// One of Ribbon's icons (white shapes, 24 across) with its finish on: flat white over a
/// faint shadow, or `xrb`'s, greys darkening down the icon over a shadow cast to the right.
fn ribbon_svg(shapes: &str, flat: bool) -> String {
    let (foot, [dx, dy, blur, dark]) = if flat { ("#fff", [0., 0.7, 0.8, 0.45]) } else { ("#999", [0.7, 1.2, 0.7, 0.75]) };
    let head = if flat { "#fff" } else { "#e8e8e8" };
    let shapes = shapes.replace("#ffffff", "url(#face)");
    let open = shapes.find("<svg").and_then(|at| shapes[at..].find('>').map(|end| at + end + 1)).expect("an SVG");
    let close = shapes.rfind("</svg>").expect("an SVG");
    format!(
        r##"{}<linearGradient id="face" gradientUnits="userSpaceOnUse" x1="0" y1="2" x2="0" y2="22">
        <stop stop-color="{head}"/><stop offset="1" stop-color="{foot}"/></linearGradient>
        <filter id="cast" x="-20%" y="-20%" width="140%" height="140%" color-interpolation-filters="sRGB">
        <feDropShadow dx="{dx}" dy="{dy}" stdDeviation="{blur}" flood-color="#000" flood-opacity="{dark}"/></filter>
        <g filter="url(#cast)">{}</g></svg>"##,
        &shapes[..open],
        &shapes[open..close],
    )
}

/// `kind` as the PS3 music player draws it, `h` device pixels tall and `aspect` times
/// that wide: flat light grey shading darker down the icon, over a soft dark shadow cast
/// down and to the right. Returns the image and its margin: the icon sits `margin` pixels
/// in from each edge, the shadow spilling into it.
pub fn xrb(kind: Glyph, h: u32) -> (Arc<RenderImage>, u32) {
    let margin = (h as f32 * 0.16).ceil() as u32;
    let image = cached(Key::Xrb(kind, h), || {
        let (shapes, s) = (kind.shapes(), h as f32);
        let (w, ht) = ((s * kind.aspect()).ceil() as usize + 2 * margin as usize, h as usize + 2 * margin as usize);
        let m = margin as f32;
        let (sx, sy) = (s * 0.04, s * 0.07);
        let face: Vec<f32> = (0..w * ht).map(|i| coverage_at(&shapes, s, (i % w) as f32 - m, (i / w) as f32 - m)).collect();
        let cast: Vec<f32> = (0..w * ht).map(|i| coverage_at(&shapes, s, (i % w) as f32 - m - sx, (i / w) as f32 - m - sy)).collect();
        let shadow = box_blur(&box_blur(&cast, w, ht, (s * 0.04).round().max(1.) as usize), w, ht, (s * 0.04).round().max(1.) as usize);
        padded(w as u32, ht as u32, |x, y| {
            let i = y as usize * w + x as usize;
            let (f, d) = (face[i], shadow[i] * 0.75);
            let a = f + d * (1. - f);
            let down = ((y as f32 - m) / s).clamp(0., 1.);
            let grey = 0.91 + (0.6 - 0.91) * down;
            let c = if a > 0. { grey * f / a } else { 0. };
            bgra([c, c, c], a)
        })
    });
    (image, margin)
}

/// A `w` x `h` grid box-blurred `r` across then down.
fn box_blur(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let pass = |src: &[f32], across: bool| {
        let (n, len) = if across { (h, w) } else { (w, h) };
        let mut out = vec![0.; w * h];
        for line in 0..n {
            for j in 0..len {
                let at = |k: usize| if across { line * w + k } else { k * w + line };
                let (lo, hi) = (j.saturating_sub(r), (j + r).min(len - 1));
                let sum: f32 = (lo..=hi).map(|k| src[at(k)]).sum();
                out[at(j)] = sum / (2 * r + 1) as f32;
            }
        }
        out
    };
    pass(&pass(src, true), false)
}

/// A round glass button's shine, for a button `size` device pixels: a true ellipse `w` by
/// `h` of it, `top` down from its top, white at `alpha` fading to nearly nothing at its
/// foot.
pub fn gloss(size: (u32, u32), w: f32, h: f32, top: f32, alpha: f32) -> Arc<RenderImage> {
    let thousandths = |v: f32| (v * 1000.).round() as u32;
    cached(Key::Gloss([thousandths(w), thousandths(h), thousandths(top)], thousandths(alpha), size.0, size.1), || {
        let (bw, bh) = (size.0 as f32, size.1 as f32);
        let (rx, ry) = (bw * w / 2., bh * h / 2.);
        let (cx, cy) = (bw / 2., bh * top + ry);
        padded(size.0, size.1, |x, y| {
            let mut hits = 0;
            for i in 0..4 {
                for j in 0..4 {
                    let (dx, dy) = ((x as f32 + (i as f32 + 0.5) / 4. - cx) / rx, (y as f32 + (j as f32 + 0.5) / 4. - cy) / ry);
                    if dx * dx + dy * dy <= 1. {
                        hits += 1;
                    }
                }
            }
            let fall = ((y as f32 + 0.5 - (cy - ry)) / (2. * ry)).clamp(0., 1.);
            bgra([1.; 3], hits as f32 / 16. * (alpha + (0.04 - alpha) * fall))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn play_covers_its_middle_and_not_its_corners() {
        let shapes = Glyph::Play.shapes();
        assert_eq!(coverage(&shapes, 20., 10, 10, 0.), 1.);
        assert_eq!(coverage(&shapes, 20., 0, 0, 0.), 0.);
        assert_eq!(coverage(&shapes, 20., 19, 0, 0.), 0.);
    }

    #[test]
    fn an_xrb_icon_is_grey_with_its_shadow_down_and_right() {
        let (image, margin) = xrb(Glyph::XrbPause, 40);
        let size = image.size(0);
        let (w, m) = (size.width.0 as usize, margin as usize + 1);
        assert_eq!((w, size.height.0 as usize), (36 + 2 * m, 40 + 2 * m), "0.9 as wide as tall, margins round it");
        let bytes = image.as_bytes(0).unwrap();
        let px = |x: usize, y: usize| &bytes[(y * w + x) * 4..(y * w + x) * 4 + 4];
        // The left bar runs x 4..15, y 5..35 of the icon.
        let (top, bottom) = (px(m + 9, m + 6), px(m + 9, m + 34));
        assert!(top[3] == 255 && top[0] == top[1] && top[1] == top[2], "opaque grey: {top:?}");
        assert!(bottom[0] < top[0], "darker down the icon");
        assert!(px(m + 16, m + 37)[3] > 0, "shadow below and right of the bar");
        assert_eq!(px(m + 1, m + 2)[3], 0, "none above and left of it");
    }

    #[test]
    fn next_mirrors_prev() {
        let (prev, next) = (Glyph::Prev.shapes(), Glyph::Next.shapes());
        for (x, y) in [(2, 10), (8, 10), (15, 10), (10, 2)] {
            assert_eq!(coverage(&prev, 20., x, y, 0.), coverage(&next, 20., 19 - x, y, 0.));
        }
    }
}
