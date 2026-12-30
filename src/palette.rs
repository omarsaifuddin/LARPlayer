//! An album's colours for the window. Lollypop draws the cover blurred and darkened behind
//! its album banner (`widgets_banner_album.py`, `BLUR_HARD | DARKER`); LARPlayer finds the
//! cover's main colour and washes the whole window in it and its analogous harmony, live,
//! with a bright accent in it for the bars, hearts, stars and highlights.

use gpui::{Hsla, Rgba};

/// The cover's main colour: whatever covers the most of it, with bright and vivid pixels
/// counting for more, so a big dark or muddy area doesn't beat the bright artwork on it.
/// Shades of one hue count together. Black, white and grey can win too; they come back
/// with no saturation, for a grey scene.
#[cfg(test)]
pub fn primary_color(bytes: &[u8]) -> Option<Hsla> {
    image_color(&image::load_from_memory(bytes).ok()?)
}

pub fn image_color(picture: &image::DynamicImage) -> Option<Hsla> {
    let pixels = picture.thumbnail(48, 48).to_rgb8();
    // Twelve hue groups of 30°, then dark, mid and light greys: (weight, weighted colour sum).
    let mut groups = [(0f32, [0f32; 3]); 15];
    for pixel in pixels.pixels() {
        let rgb = pixel.0.map(|c| c as f32 / 255.);
        let (hi, lo) = (rgb[0].max(rgb[1]).max(rgb[2]), rgb[0].min(rgb[1]).min(rgb[2]));
        let chroma = hi - lo;
        let group = if chroma < 0.125 || hi < 0.16 {
            12 + ((hi + lo) * 1.5).min(2.) as usize
        } else {
            (to_hsla(rgb).h * 12.) as usize % 12
        };
        let weight = (0.2 + hi) * (1. + 4. * chroma); // pure white ~5x black; vivid red ~4x more
        let (total, sum) = &mut groups[group];
        *total += weight;
        for (s, c) in sum.iter_mut().zip(rgb) {
            *s += c * weight;
        }
    }
    let (i, (total, sum)) = groups.iter().enumerate().filter(|(_, g)| g.0 > 0.).max_by(|a, b| a.1.0.total_cmp(&b.1.0))?;
    let main = to_hsla(sum.map(|s| s / total));
    Some(if i >= 12 { Hsla { s: 0., ..main } } else { main })
}

fn rotate(color: Hsla, degrees: f32) -> Hsla {
    Hsla { h: (color.h + degrees / 360.).rem_euclid(1.), ..color }
}

/// Colour washes laid over the base.
pub const WASHES: usize = 4;
/// The window's colour when no album is open or playing (LARPlayer's base colour).
const NEUTRAL: Rgba = Rgba { r: 0x12 as f32 / 255., g: 0x12 as f32 / 255., b: 0x12 as f32 / 255., a: 1. };
/// Light neutral grey base for Default theme's static Light mode.
const NEUTRAL_LIGHT: Rgba = Rgba { r: 0xe6 as f32 / 255., g: 0xe6 as f32 / 255., b: 0xe8 as f32 / 255., a: 1. };
/// LARPlayer's own accent, for when no album sets one.
pub const ACCENT: Rgba = Rgba { r: 0xf2 as f32 / 255., g: 0xf2 as f32 / 255., b: 0xf2 as f32 / 255., a: 1. };
/// Dark accent for Default theme's static Light mode.
pub const ACCENT_LIGHT: Rgba = Rgba { r: 0x1a as f32 / 255., g: 0x1a as f32 / 255., b: 0x1d as f32 / 255., a: 1. };

/// A full-window linear gradient: `color` at full strength (its alpha) where the gradient
/// starts, fading to nothing `reach` of the way along. `angle` is CSS-style degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wash {
    pub angle: f32,
    pub reach: f32,
    pub color: Rgba,
}

/// What the window is painted with: a base colour, washes over it, and the accent the
/// bars and highlights take. Plain numbers, so the window can blend from one album's
/// scene to the next frame by frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scene {
    pub base: Rgba,
    pub washes: [Wash; WASHES],
    pub accent: Rgba,
}

/// A bright, high-contrast version of a colour for bars, hearts, stars and highlights.
/// Near-white for a grey main colour.
/// The UI's highlight for a scene in `color`: light enough to read on the dark glass.
pub fn accent_of(color: Hsla) -> Rgba {
    let s = if color.s < 0.05 { 0. } else { color.s.clamp(0.55, 0.9) };
    Hsla { s, l: if s == 0. { 0.92 } else { 0.75 }, a: 1., ..color }.to_rgb()
}

fn directions(seed: u64) -> (f32, f32, impl FnMut(f32, f32) -> f32) {
    let mut rng = fastrand::Rng::with_seed(seed);
    let start = rng.f32() * 360.;
    let turn = if rng.bool() { 1. } else { -1. };
    (start, turn, move |lo: f32, hi: f32| lo + rng.f32() * (hi - lo))
}

fn wash(color: Hsla, alpha: f32, angle: f32, reach: f32) -> Wash {
    Wash { angle: angle.rem_euclid(360.), reach, color: Rgba { a: alpha, ..color.to_rgb() } }
}

/// An album's scene: a deep, quiet shade of its main colour, with soft light washing in
/// from four directions in that colour and its analogous neighbours (30° either way round
/// the colour wheel). Where washes overlap they pool into lighter patches, so the field is
/// uneven and lopsided. `seed` varies the directions so each album gets its own. Linear
/// gradients because GPUI dithers them: smooth even in dark tones (its blur shader didn't,
/// and looked gritty).
pub fn scene(main: Hsla, seed: u64) -> Scene {
    let (start, turn, mut between) = directions(seed);
    let s = main.s.min(0.6);
    let tone = |hue: Hsla, l: f32| Hsla { s, l, ..hue };
    Scene {
        base: Hsla { s: s * 0.5, l: 0.075, a: 1., ..main }.to_rgb(),
        washes: [
            wash(tone(main, 0.3), LEAD_ALPHA, start, between(0.7, 0.9)),
            wash(tone(rotate(main, 30. * turn), 0.26), 0.5, start + turn * between(100., 140.), between(0.6, 0.8)),
            wash(tone(rotate(main, -30. * turn), 0.24), 0.45, start + turn * between(190., 230.), between(0.55, 0.7)),
            wash(tone(main, 0.2), 0.4, start + turn * between(280., 320.), between(0.5, 0.65)),
        ],
        accent: accent_of(main),
    }
}

/// No album: the plain base colour and LARPlayer's accent, with `like`'s washes in place but
/// invisible, so an album fading in rises where it will sit rather than swinging round.
pub fn neutral(like: &Scene) -> Scene {
    Scene { base: NEUTRAL, washes: like.washes.map(|w| Wash { color: Rgba { a: 0., ..w.color }, ..w }), accent: ACCENT }
}

/// Static neutral light-grey scene for Default theme's Light mode.
pub fn neutral_light(like: &Scene) -> Scene {
    Scene { base: NEUTRAL_LIGHT, washes: like.washes.map(|w| Wash { color: Rgba { a: 0., ..w.color }, ..w }), accent: ACCENT_LIGHT }
}

/// The washes laid over one another into a small image (straight alpha, in GPUI's BGRA
/// order) for a window `window` across and down, `size` texels over it, to be stretched
/// over it with smooth filtering: one textured quad instead of a full-window gradient
/// per wash. They're soft enough that a few texels per wash's width lose nothing. Each
/// wash runs as GPUI draws a linear gradient (its `shaders.hlsl`), so they sit where
/// they would.
///
/// The image has one more texel all round, lying just outside the window: GPUI packs
/// images into an atlas with no gap between them, so stretched smoothly, a window-sized
/// image's edges would blend with whatever lies next to it, and flicker as that changes.
pub fn washes_image(scene: &Scene, window: (f32, f32), size: (u32, u32)) -> image::RgbaImage {
    washes_sampled(scene, window, size, 1)
}

fn washes_sampled(scene: &Scene, window: (f32, f32), size: (u32, u32), pad: u32) -> image::RgbaImage {
    let lines = wash_lines(scene, window);
    image::RgbaImage::from_fn(size.0 + 2 * pad, size.1 + 2 * pad, |x, y| {
        let (p, _) = sample_window((x, y), window, size, pad);
        let out = washes_at(&lines, p);
        let straight = |c: f32| if out[3] > 0. { (c / out[3] * 255.).round().clamp(0., 255.) as u8 } else { 0 };
        image::Rgba([straight(out[2]), straight(out[1]), straight(out[0]), (out[3] * 255.).round() as u8])
    })
}

/// One wash's line in window space: the direction scaled for the window's aspect, the
/// offset at its centre, and its colour.
fn wash_lines(scene: &Scene, (w, h): (f32, f32)) -> Vec<(f32, f32, f32, Rgba)> {
    let (w, h) = (w.max(1.), h.max(1.));
    scene
        .washes
        .iter()
        .filter(|wash| wash.color.a >= 0.004)
        .map(|wash| {
            let r = ((wash.angle % 360.) - 90.).to_radians();
            let reach = wash.reach.max(1e-6);
            (r.cos() / (w * reach), r.sin() / (h * reach), 0.5 / reach, wash.color)
        })
        .collect()
}

/// The washes laid over one another at `p` (window pixels from its centre), premultiplied.
fn washes_at(lines: &[(f32, f32, f32, Rgba)], p: (f32, f32)) -> [f32; 4] {
    let mut out = [0f32; 4];
    for &(gx, gy, offset, color) in lines {
        let t = (p.0 * gx + p.1 * gy + offset).clamp(0., 1.);
        // Eased out rather than straight: a straight fade ends in a crease the eye picks
        // out, and four of them frame a rectangle in the middle.
        let a = color.a * (1. - t * t * (3. - 2. * t));
        out = [color.r * a + out[0] * (1. - a), color.g * a + out[1] * (1. - a), color.b * a + out[2] * (1. - a), a + out[3] * (1. - a)];
    }
    out
}

/// A texel's centre in window pixels from the window's centre, and its 0..1 place down the
/// window, for an image of `size` texels with `pad` texels around it.
fn sample_window((x, y): (u32, u32), (w, h): (f32, f32), (cols, rows): (u32, u32), pad: u32) -> ((f32, f32), f32) {
    let fx = (x as f32 + 0.5 - pad as f32) / cols as f32;
    let fy = (y as f32 + 0.5 - pad as f32) / rows as f32;
    (((fx - 0.5) * w, (fy - 0.5) * h), fy.clamp(0., 1.))
}

/// The base, a vertical gradient from `accent_gradient`'s top to its bottom at `strength`
/// alpha, and every wash over them, baked into one opaque image (straight BGRA, as GPUI
/// takes it) for a `window` across and down, `size` texels over it. `pad` texels all round
/// lie just outside the window, as [`washes_image`] has.
pub fn backdrop_image(
    scene: &Scene,
    accent_gradient: (Rgba, Rgba),
    strength: f32,
    window: (f32, f32),
    size: (u32, u32),
    pad: u32,
) -> image::RgbaImage {
    let lines = wash_lines(scene, window);
    let (top, bottom) = accent_gradient;
    let strength = strength.clamp(0., 1.);
    image::RgbaImage::from_fn(size.0 + 2 * pad, size.1 + 2 * pad, |x, y| {
        let ((px, py), down) = sample_window((x, y), window, size, pad);
        let mut c = [scene.base.r, scene.base.g, scene.base.b];
        let gradient = [top.r + (bottom.r - top.r) * down, top.g + (bottom.g - top.g) * down, top.b + (bottom.b - top.b) * down];
        for (i, channel) in c.iter_mut().enumerate() {
            *channel = *channel * (1. - strength) + gradient[i] * strength;
        }
        let washes = washes_at(&lines, (px, py));
        let alpha = washes[3].clamp(0., 1.);
        let dither = if strength > 0. || !lines.is_empty() {
            tri_dither(x.saturating_sub(pad), y.saturating_sub(pad)) / 255.
        } else {
            0.
        };
        let q = |v: f32| ((v + dither).clamp(0., 1.) * 255.).round() as u8;
        image::Rgba([
            q(washes[2] + c[2] * (1. - alpha)),
            q(washes[1] + c[1] * (1. - alpha)),
            q(washes[0] + c[0] * (1. - alpha)),
            255,
        ])
    })
}

/// Deterministic zero-mean triangular dither in `[-0.85, +0.85]` LSBs to break 8-bit
/// contour bands without introducing a regular Bayer grid when upscaled.
fn tri_dither(x: u32, y: u32) -> f32 {
    let mut h = x.wrapping_mul(374761393) ^ y.wrapping_mul(668265263);
    h = (h ^ (h >> 13)).wrapping_mul(1274126177);
    let a = ((h & 0xffff) as f32) / 65535.;
    let b = (((h >> 16) & 0xffff) as f32) / 65535.;
    (a + b - 1.) * 0.85
}

/// The XRB backdrop: a vertical gradient from `top` to `bottom` with each `(scene, opacity)`'s
/// washes laid over it at that opacity, in order, baked into one opaque dither image (straight
/// BGRA) for a `window` across and down, `size` texels over it. Dithering keeps the long
/// gradient smooth in 8 bits; the image is stretched smoothly by the layer that draws it.
/// With `dither`, each texel takes an ordered dither against banding; without it the
/// image is meant to be stretched and dithered per screen pixel where it's drawn (dithered
/// texels stretched over many pixels show as a coarse checkerboard).
pub fn xrb_backdrop_image(
    gradient: (Rgba, Rgba),
    style: crate::config::XrbStyle,
    layers: &[(Scene, f32)],
    window: (f32, f32),
    size: (u32, u32),
    dither: bool,
) -> image::RgbaImage {
    let (top, bottom) = gradient;
    let prepared: Vec<_> = layers
        .iter()
        .map(|(scene, opacity)| (wash_lines(scene, window), opacity.clamp(0., 1.)))
        .filter(|(lines, opacity)| *opacity > 0. && !lines.is_empty())
        .collect();
    image::RgbaImage::from_fn(size.0, size.1, |x, y| {
        let ((px, py), down) = sample_window((x, y), window, size, 0);
        // Classic keeps the menu area dark and concentrates the light at the foot.
        let down = if style.is_classic() { 0.13 * down + 0.87 * down.powi(4) } else { down };
        let mut c = [
            top.r + (bottom.r - top.r) * down,
            top.g + (bottom.g - top.g) * down,
            top.b + (bottom.b - top.b) * down,
        ];
        for (lines, opacity) in &prepared {
            let layer = washes_at(lines, (px, py));
            let alpha = layer[3].clamp(0., 1.) * *opacity;
            for (i, channel) in c.iter_mut().enumerate() {
                *channel = layer[i] * *opacity + *channel * (1. - alpha);
            }
        }
        let dither = if dither { (bayer(x, y) - 7.5) / 255. / 8. } else { 0. };
        let q = |v: f32| ((v + dither).clamp(0., 1.) * 255.).round() as u8;
        image::Rgba([q(c[2]), q(c[1]), q(c[0]), 255])
    })
}

/// GPUI's ordered 4x4 Bayer threshold, 0..15, as its gradient shader uses it.
fn bayer(x: u32, y: u32) -> f32 {
    let (cx, cy) = (x & 3, y & 3);
    let z = cx ^ cy;
    (((z & 1) << 3) | ((cy & 1) << 2) | (z & 2) | ((cy & 2) >> 1)) as f32
}

/// The leading wash's strength in an album's scene.
const LEAD_ALPHA: f32 = 0.6;

/// How much of an album's colour the scene shows: 0 with none (neutral), 1 for an
/// album, and in between while one fades into the other.
pub fn presence(scene: &Scene) -> f32 {
    (scene.washes[0].color.a / LEAD_ALPHA).clamp(0., 1.)
}

pub fn is_neutral(scene: &Scene) -> bool {
    scene.washes.iter().all(|w| w.color.a < 0.01)
}

/// The scene `seconds` into its slow drift: each wash swings its angle and breathes its
/// reach on its own long cycle (23 to 43 s, uneven, so the motion never visibly repeats).
/// Slow enough to notice rather than watch.
pub fn drift(scene: &Scene, seconds: f32) -> Scene {
    const PERIODS: [f32; WASHES] = [23., 31., 37., 43.];
    const SWING: [f32; WASHES] = [18., 14., 16., 12.];
    let wave = |period: f32, offset: f32| (seconds / period * std::f32::consts::TAU + offset).sin();
    let mut moved = *scene;
    for (i, wash) in moved.washes.iter_mut().enumerate() {
        wash.angle = (wash.angle + SWING[i] * wave(PERIODS[i], i as f32 * 1.7)).rem_euclid(360.);
        wash.reach = (wash.reach * (1. + 0.08 * wave(PERIODS[i] * 0.7, i as f32 * 2.3))).clamp(0.2, 1.);
    }
    moved
}

/// `t` of the way from `a` to `b`. Angles turn the short way round.
pub fn blend(a: &Scene, b: &Scene, t: f32) -> Scene {
    let mix = |x: f32, y: f32| x * (1. - t) + y * t; // exact at both ends
    let mix_rgba = |x: Rgba, y: Rgba| Rgba { r: mix(x.r, y.r), g: mix(x.g, y.g), b: mix(x.b, y.b), a: mix(x.a, y.a) };
    let turn = |x: f32, y: f32| {
        let short = (y - x + 540.).rem_euclid(360.) - 180.;
        if t >= 1. { y } else { (x + short * t).rem_euclid(360.) }
    };
    Scene {
        base: mix_rgba(a.base, b.base),
        washes: std::array::from_fn(|i| {
            let (x, y) = (a.washes[i], b.washes[i]);
            Wash { angle: turn(x.angle, y.angle), reach: mix(x.reach, y.reach), color: mix_rgba(x.color, y.color) }
        }),
        accent: mix_rgba(a.accent, b.accent),
    }
}

fn to_hsla([r, g, b]: [f32; 3]) -> Hsla {
    Rgba { r, g, b, a: 1. }.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgb, RgbImage};

    fn png(f: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let mut bytes = Vec::new();
        RgbImage::from_fn(60, 60, |x, y| Rgb(f(x, y)))
            .write_to(&mut std::io::Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        bytes
    }

    fn rgb(c: Hsla) -> [u8; 3] {
        let c = c.to_rgb();
        [c.r, c.g, c.b].map(|v| (v * 255.).round() as u8)
    }

    fn hue_off(c: Rgba, from: Hsla) -> f32 {
        (Hsla::from(c).h * 360. - from.h * 360. + 540.).rem_euclid(360.) - 180.
    }

    #[test]
    fn vivid_colour_beats_a_bigger_grey_area() {
        // 60% grey, 25% red, 15% blue.
        let cover = png(|x, _| match x {
            0..36 => [128, 128, 128],
            36..51 => [220, 20, 30],
            _ => [20, 40, 200],
        });
        let main = primary_color(&cover).unwrap();
        assert!(hue_off(main.to_rgb(), to_hsla([220. / 255., 20. / 255., 30. / 255.])).abs() < 4. && main.s > 0.6, "{:?}", rgb(main));
        assert!(primary_color(b"not an image").is_none());
    }

    #[test]
    fn small_bright_colour_beats_a_big_dark_area() {
        // Like Formentera II: 85% near-black, a teal stripe.
        let cover = png(|x, _| if x < 51 { [8, 8, 10] } else { [30, 150, 170] });
        let main = primary_color(&cover).unwrap();
        assert!(hue_off(main.to_rgb(), to_hsla([30. / 255., 150. / 255., 170. / 255.])).abs() < 3. && main.s > 0.5, "{:?}", rgb(main));
    }

    #[test]
    fn white_beats_a_few_muddy_shades_and_makes_a_grey_scene() {
        // Like Island: mostly white, the rest browns.
        let cover = png(|x, y| match (x + y) % 5 {
            0 => [140, 77, 57],
            1 => [113, 103, 86],
            _ => [253, 253, 253],
        });
        let main = primary_color(&cover).unwrap();
        assert!(main.s == 0. && main.l > 0.8, "{:?}", rgb(main));
        let s = scene(main, 1);
        assert!(s.washes.iter().all(|w| Hsla::from(w.color).s < 0.01));
        assert!(Hsla::from(s.accent).s < 0.01 && Hsla::from(s.accent).l > 0.85, "near-white bars");
    }

    #[test]
    fn single_colour_cover() {
        assert_eq!(rgb(primary_color(&png(|_, _| [0, 160, 80])).unwrap()), [0, 160, 80]);
    }

    #[test]
    fn scene_uses_the_main_hue_and_its_analogous_neighbours() {
        let blue = to_hsla([0.1, 0.3, 0.9]);
        let s = scene(blue, 7);
        for wash in s.washes {
            assert!(hue_off(wash.color, blue).abs() <= 31.);
            assert!(wash.color.a > 0. && wash.color.a <= 0.6 && Hsla::from(wash.color).l <= 0.31);
        }
        assert!(Hsla::from(s.base).l < 0.1, "deep enough for light text");
        assert!(hue_off(s.accent, blue).abs() < 2. && Hsla::from(s.accent).l > 0.7, "bright accent in the album hue");
        let angles: Vec<f32> = s.washes.iter().map(|w| w.angle).collect();
        assert!(angles.windows(2).all(|p| (p[0] - p[1]).abs() > 20.), "from different sides: {angles:?}");
        assert_ne!(s, scene(blue, 8), "seed changes the layout");
    }

    #[test]
    fn drift_is_slow_and_stays_near_the_album_layout() {
        let s = scene(to_hsla([0.5, 0.2, 0.8]), 3);
        let off = |a: f32, b: f32| ((a - b + 540.).rem_euclid(360.) - 180.).abs();
        for second in 0..120 {
            let now = drift(&s, second as f32);
            let next = drift(&s, second as f32 + 0.05); // one frame at 20 fps
            for i in 0..WASHES {
                assert!(off(now.washes[i].angle, s.washes[i].angle) <= 18.01, "stays within its swing");
                assert!(off(now.washes[i].angle, next.washes[i].angle) < 0.4, "too small a step to see");
                assert_eq!(now.washes[i].color, s.washes[i].color, "only the shapes move");
            }
        }
        assert_ne!(drift(&s, 0.), drift(&s, 5.), "it does move");
    }

    #[test]
    fn washes_image_fades_each_wash_out_along_its_angle() {
        let mut s = scene(to_hsla([0.1, 0.3, 0.9]), 1);
        for (i, wash) in s.washes.iter_mut().enumerate() {
            // One wash, from the left, gone a quarter of the way across.
            *wash = Wash { angle: 90., reach: 0.25, color: Rgba { a: if i == 0 { 0.6 } else { 0. }, ..wash.color } };
        }
        let img = washes_image(&s, (400., 200.), (40, 20));
        assert_eq!(img.dimensions(), (42, 22), "a texel more all round");
        let alpha = |x: u32| img.get_pixel(x + 1, 11)[3] as f32 / 255.;
        assert!((alpha(0) - 0.6 * (1. - 0.05f32.powi(2) * 2.9)).abs() < 0.01, "{}", alpha(0));
        assert!(alpha(5) < alpha(2) && alpha(2) < alpha(0), "fades out going right");
        assert_eq!(alpha(10), 0., "gone past its reach");
        let c = img.get_pixel(1, 11);
        let want = s.washes[0].color;
        assert!((c[2] as f32 / 255. - want.r).abs() < 0.01 && (c[0] as f32 / 255. - want.b).abs() < 0.01, "its colour, in BGRA");
        assert!(washes_image(&neutral(&s), (400., 200.), (40, 20)).pixels().all(|p| p[3] == 0));
    }

    #[test]
    fn backdrop_image_is_opaque_base_gradient_and_washes() {
        let s = scene(to_hsla([0.1, 0.3, 0.9]), 1);
        let red = Rgba { r: 1., g: 0., b: 0., a: 1. };
        let blue = Rgba { r: 0., g: 0., b: 1., a: 1. };
        let plain = Scene { washes: s.washes.map(|w| Wash { color: Rgba { a: 0., ..w.color }, ..w }), ..s };
        let img = backdrop_image(&plain, (red, blue), 1., (40., 100.), (2, 10), 0);
        assert_eq!(img.dimensions(), (2, 10));
        let top = img.get_pixel(0, 0);
        let bottom = img.get_pixel(0, 9);
        assert_eq!(top[3], 255, "opaque");
        assert!(top[2] > top[0] && bottom[0] > bottom[2], "red at the top, blue at the bottom, in BGRA: {top:?} {bottom:?}");
        assert!(top[0] < 16 && bottom[2] < 16, "the ends are pure");
        let faded = backdrop_image(&plain, (red, blue), 0., (40., 100.), (2, 10), 0);
        for p in faded.pixels() {
            assert_eq!(p.0[..3], img_base_bgra(s.base), "strength 0 leaves the base");
            assert_eq!(p[3], 255);
        }

        // Washes sit over the base too, and a border texel more all round is outside the window.
        let padded = backdrop_image(&s, (red, blue), 0.5, (400., 200.), (40, 20), 1);
        assert_eq!(padded.dimensions(), (42, 22));
        let inset = backdrop_image(&s, (red, blue), 0.5, (400., 200.), (40, 20), 0);
        for y in 0..20 {
            for x in 0..40 {
                assert_eq!(padded.get_pixel(x + 1, y + 1), inset.get_pixel(x, y), "window texels line up inside the border");
            }
        }
        assert!(inset.pixels().all(|p| p[3] == 255));
    }

    fn img_base_bgra(c: Rgba) -> [u8; 3] {
        [c.b, c.g, c.r].map(|v| (v.clamp(0., 1.) * 255.).round() as u8)
    }

    #[test]
    fn xrb_backdrop_bakes_the_gradient_with_layered_washes() {
        let red = Rgba { r: 1., g: 0., b: 0., a: 1. };
        let blue = Rgba { r: 0., g: 0., b: 1., a: 1. };
        let style = crate::config::XrbStyle::Ribbon;
        let plain = xrb_backdrop_image((red, blue), style, &[], (40., 100.), (2, 10), true);
        assert_eq!(plain.dimensions(), (2, 10));
        assert!(plain.pixels().all(|p| p[3] == 255), "opaque");
        let near = |a: u8, b: f32| (a as f32 / 255. - b).abs() < 0.05;
        // Texel centres: the top row sits 5% down, the bottom row 95% down.
        assert!(near(plain.get_pixel(0, 0)[2], 0.95) && near(plain.get_pixel(0, 0)[0], 0.05), "red top");
        assert!(near(plain.get_pixel(0, 9)[0], 0.95) && near(plain.get_pixel(0, 9)[2], 0.05), "blue bottom");

        // A wash laid over the gradient whitens its side; opacity scales how much.
        let mut s = scene(to_hsla([0.1, 0.3, 0.9]), 1);
        for (i, wash) in s.washes.iter_mut().enumerate() {
            *wash = Wash { angle: 90., reach: 0.5, color: Rgba { r: 1., g: 1., b: 1., a: if i == 0 { 0.6 } else { 0. } } };
        }
        // Window 100 wide: the left texel centre sits a quarter in, the right three quarters.
        let with = xrb_backdrop_image((red, blue), style, &[(s, 1.)], (100., 100.), (2, 10), true);
        let faded = xrb_backdrop_image((red, blue), style, &[(s, 0.)], (100., 100.), (2, 10), true);
        assert_eq!(faded.as_raw(), plain.as_raw(), "opacity 0 changes nothing");
        let left = with.get_pixel(0, 5);
        let right = with.get_pixel(1, 5);
        assert!(left[1] > right[1], "the wash starts at the left and fades right: {left:?} {right:?}");
        let half = xrb_backdrop_image((red, blue), style, &[(s, 0.5)], (100., 100.), (2, 10), true);
        let h = half.get_pixel(0, 5);
        assert!(left[1] > h[1] && h[1] > right[1], "half opacity lands in between: {left:?} {h:?} {right:?}");
    }

    #[test]
    fn washes_sweep_smoothly_across_45_degrees() {
        let mut s = scene(to_hsla([0.1, 0.4, 0.8]), 1);
        for (i, w) in s.washes.iter_mut().enumerate() {
            w.color.a = if i == 0 { 0.6 } else { 0. };
            w.reach = 0.7;
        }
        let red = Rgba { r: 1., g: 0., b: 0., a: 1. };
        let blue = Rgba { r: 0., g: 0., b: 1., a: 1. };
        s.washes[0].angle = 44.5;
        let a = backdrop_image(&s, (red, blue), 0.5, (1400., 700.), (70, 35), 0);
        s.washes[0].angle = 45.5;
        let b = backdrop_image(&s, (red, blue), 0.5, (1400., 700.), (70, 35), 0);
        let max_diff = a
            .pixels()
            .zip(b.pixels())
            .flat_map(|(p, q)| p.0.into_iter().zip(q.0))
            .map(|(x, y)| x.abs_diff(y))
            .max()
            .unwrap();
        assert!(max_diff <= 6, "no jump across 45 degrees: max channel diff {max_diff}");
    }

    #[test]
    fn blending_runs_from_one_scene_to_the_other() {
        let a = scene(to_hsla([0.9, 0.2, 0.1]), 1);
        let b = scene(to_hsla([0.1, 0.6, 0.5]), 2);
        assert_eq!(blend(&a, &b, 0.), a);
        assert_eq!(blend(&a, &b, 1.), b);
        let none = neutral(&b);
        assert!(is_neutral(&none) && !is_neutral(&b));
        assert_eq!((presence(&none), presence(&b)), (0., 1.));
        assert!((presence(&blend(&none, &b, 0.5)) - 0.5).abs() < 1e-6, "fades in with the blend");
        assert_eq!(none.accent, ACCENT);
        assert_eq!(none.washes[2].angle, b.washes[2].angle, "invisible, but already in place");
        // 350° to 10° turns through 0°, not back round through 180°.
        let mut from = a;
        let mut to = a;
        from.washes[0].angle = 350.;
        to.washes[0].angle = 10.;
        assert_eq!(blend(&from, &to, 0.5).washes[0].angle, 0.);
    }
}
