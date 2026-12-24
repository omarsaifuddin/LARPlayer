//! The Frutiger Aero backdrop: an aurora or a blue skyline, and soap bubbles drifting
//! and bouncing over it. All drawn here, no bitmaps.
//!
//! The wallpaper is still, so it's drawn once per size and look, on a background thread,
//! at half the window's resolution (it's all soft light; GPUI scales it up smoothly).
//! The bubbles are one sprite, drawn once, painted at each bubble's size every frame,
//! over a lens: what's behind the bubble, bent through its rim. Liquid glass does that by
//! snapshotting the page behind it; the wallpaper is drawn here, so its pixels are at hand.

use crate::config::{AeroLook, AeroStyle};
use gpui::{Bounds, Corners, Hsla, Pixels, RenderImage, Rgba, Window, point, px, size};
use std::f32::consts::PI;
use std::sync::Arc;

/// What the wallpaper is drawn with, once the album's colours and the swap are settled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Paint {
    pub style: AeroStyle,
    pub back: f32,
    /// The sheet and bands.
    pub streak: f32,
    /// The few accent lines: the aurora's sheet edge and right-hand ribbon, the skyline's
    /// coloured lines.
    pub accent: f32,
    /// How saturated the accent lines are.
    pub accent_s: f32,
    pub rays: f32,
}

/// How far round the wheel the analogous streaks sit from the album's hue.
const ANALOGOUS: f32 = -0.1;

impl Paint {
    /// `album` is the album's hue, if it has one (not a grey cover, or no album). With
    /// album colours on, the backdrop takes it, the streaks a neighbouring hue, and only
    /// the accent lines its complement, softened.
    pub fn new(look: AeroLook, album: Option<f32>) -> Self {
        let (mut back, mut streak, accent, accent_s) = match album.filter(|_| look.album) {
            Some(h) => {
                // Rounded to a degree, so near-identical covers share a wallpaper.
                let h = (h * 360.).round() / 360.;
                (h, (h + ANALOGOUS).rem_euclid(1.), (h + 0.5).rem_euclid(1.), 0.45)
            }
            None => (look.back_hue, look.streak_hue, look.streak_hue, 0.85),
        };
        if look.swap {
            std::mem::swap(&mut back, &mut streak);
        }
        Self { style: look.style, back, streak, accent, accent_s, rays: look.rays }
    }
}

/// How bright the fine streak lines are.
const LINES: f32 = 0.65;
/// How long a new wallpaper takes to fade in over the old one.
const FADE: f32 = 0.8;

/// What a wallpaper was drawn for: image size and paint.
pub type Key = (usize, usize, Paint);

/// The wallpaper as it's on screen: the newest one drawn, fading in over the one before.
pub struct Shown {
    pending: Option<image::RgbaImage>,
    image: Option<Arc<RenderImage>>,
    previous: Option<Arc<RenderImage>>,
    since: std::time::Instant,
    /// The key of the newest wallpaper drawn or being drawn.
    pub key: Option<Key>,
    /// The newest wallpaper's pixels, for the bubbles' lenses.
    pub pixels: Option<Arc<image::RgbaImage>>,
    /// While it fades in, the pixels of the one it's fading in over.
    previous_pixels: Option<Arc<image::RgbaImage>>,
}

impl Default for Shown {
    fn default() -> Self {
        Self { pending: None, image: None, previous: None, since: std::time::Instant::now(), key: None, pixels: None, previous_pixels: None }
    }
}

impl Shown {
    pub fn put(&mut self, pixels: image::RgbaImage) {
        self.pending = Some(pixels);
    }

    /// Takes up a newly drawn wallpaper and moves the fade on: the wallpaper underneath,
    /// and the one fading in over it with its opacity.
    pub fn frame(&mut self, window: &mut Window) -> (Option<Arc<RenderImage>>, Option<(Arc<RenderImage>, f32)>) {
        // A wallpaper drawn while one is fading in waits for that fade to finish: taken
        // straight away, the one fading out would vanish mid-fade.
        if self.previous.is_none()
            && let Some(pixels) = self.pending.take()
        {
            self.previous_pixels = self.pixels.replace(Arc::new(pixels.clone()));
            let image = Arc::new(RenderImage::new([image::Frame::new(pixels)]));
            if let Some(old) = self.previous.take() {
                window.drop_image(old).ok();
            }
            self.previous = self.image.replace(image);
            self.since = std::time::Instant::now();
        }
        let t = self.since.elapsed().as_secs_f32() / FADE;
        if t >= 1. {
            if let Some(old) = self.previous.take() {
                window.drop_image(old).ok();
            }
            self.previous_pixels = None;
        }
        match &self.previous {
            Some(previous) => (Some(previous.clone()), self.image.clone().map(|i| (i, smoothstep(0., 1., t)))),
            None => (self.image.clone(), None),
        }
    }

    /// While a wallpaper fades in: the one it's fading in over, and how far it's in, as the
    /// screen shows them.
    pub fn fade(&self) -> Option<(Arc<image::RgbaImage>, f32)> {
        let t = self.since.elapsed().as_secs_f32() / FADE;
        self.previous_pixels.clone().map(|p| (p, smoothstep(0., 1., t.min(1.))))
    }

    /// A new wallpaper is waiting or fading in.
    pub fn fading(&self) -> bool {
        self.pending.is_some() || self.previous.is_some()
    }
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

fn hsl(h: f32, s: f32, l: f32) -> [f32; 3] {
    let c = Hsla { h: h.rem_euclid(1.), s, l, a: 1. }.to_rgb();
    [c.r, c.g, c.b]
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t)
}

fn add(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|k| a[k] + b[k] * t)
}

/// A line `width` across (any unit), at distance `d` from its middle.
fn line(d: f32, width: f32) -> f32 {
    (-(d / width).powi(2)).exp()
}

const WHITE: [f32; 3] = [1., 1., 1.];

/// GPUI's images are BGRA.
fn bgra([r, g, b]: [f32; 3], a: f32) -> image::Rgba<u8> {
    let q = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    image::Rgba([q(b), q(g), q(r), q(a)])
}

/// The wallpaper, `w` x `h` pixels.
pub fn wallpaper(paint: Paint, w: usize, h: usize) -> image::RgbaImage {
    let (w, h) = (w.max(2), h.max(2));
    let aspect = w as f32 / h as f32;
    let pixel = 1. / h as f32;
    let mut out = image::RgbaImage::new(w as u32, h as u32);
    for (x, y, out) in out.enumerate_pixels_mut() {
        let (u, v) = ((x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32);
        let c = match paint.style {
            AeroStyle::Aurora => aurora(paint, u, v, aspect, pixel),
            AeroStyle::Skyline => skyline(paint, u, v, aspect, pixel),
        };
        // A touch of dither so the long fades don't band in 8 bits.
        let dither = (((x as usize * 7919 + y as usize * 104729) % 1013) as f32 / 1013. - 0.5) / 255.;
        *out = bgra(c.map(|v| v + dither), 1.);
    }
    out
}

/// The aurora: a deep gradient in the backdrop hue with soft curtains of light
/// hanging in it, a sheet of the streak colour sweeping down from the top left with one
/// bright edge, a few long bands along the bottom, a ribbon rising up the right side,
/// and a white-hot glow where they meet at the bottom.
fn aurora(p: Paint, u: f32, v: f32, aspect: f32, pixel: f32) -> [f32; 3] {
    let hue = p.back + 0.07 * (u - 0.4);
    let mut c = hsl(hue, 0.75, 0.25 + 0.1 * v + 0.14 * u * v);

    // Curtains: (where across, how wide, how bright).
    const CURTAINS: [(f32, f32, f32); 8] =
        [(0.12, 0.04, 0.5), (0.2, 0.02, 0.6), (0.34, 0.004, 0.9), (0.43, 0.05, 0.4), (0.47, 0.008, 0.6), (0.6, 0.03, 0.35), (0.72, 0.06, 0.3), (0.85, 0.02, 0.3)];
    let hang = 1. - smoothstep(0.1, 0.85, v);
    let curtain: f32 = CURTAINS.iter().map(|&(at, width, bright)| bright * line(u - at - 0.04 * v * v, width)).sum();
    c = add(c, hsl(hue - 0.02, 0.6, 0.6), curtain * hang * 0.22 * (0.3 + 1.4 * p.rays));

    // The sheet, under a curve from the top left down to the right.
    let edge = 0.06 + 0.84 * (1. - (1. - u).powf(2.2));
    let below = v - edge;
    if below > 0. {
        let fill = (1. - (-below / 0.22).exp()) * (0.3 + 0.55 * (1. - u));
        let sheet = hsl(p.streak + 0.08 * (-below / 0.15).exp(), 0.75, 0.48 + 0.14 * v);
        c = mix(c, sheet, fill);
        // Fine threads fanning out just under the edge.
        let threads = smoothstep(0.15, 0.4, u) * (1. - smoothstep(0.55, 0.85, u));
        if threads > 0. {
            for j in 1..=8 {
                c = add(c, WHITE, 0.06 * LINES * threads * line(below - j as f32 * 0.011 * u * (1. + u), 0.8 * pixel));
            }
        }
    }
    let fade = 1. - smoothstep(0.2, 0.8, u);
    let rim = line(below, 1.8 * pixel) * 0.7 * LINES + line(below, 0.012) * 0.1;
    c = add(c, hsl(p.accent + 0.12, p.accent_s, 0.6), rim * fade);

    // Long bands along the bottom.
    for k in 0..4 {
        let d = v - (0.64 + 0.06 * k as f32 + 0.24 * u.powf(1.6));
        c = add(c, hsl(p.streak + 0.04, 0.8, 0.78), line(d, 1.5 * pixel) * 0.06 * LINES);
    }

    // The ribbon up the right side.
    let rise = 1. - smoothstep(0.6, 0.9, v);
    for (k, bright) in [(0., 0.55), (0.012, 0.3), (0.022, 0.2)] {
        let d = (u - (0.995 - k - 0.12 * v * v)) * aspect;
        c = add(c, hsl(p.accent, p.accent_s, 0.68), rise * line(d, 1.3 * pixel) * bright * 0.6 * LINES);
    }

    // The glow at the bottom, and a band of light running off to the right of it.
    let hot = (-((u - 0.6) / 0.2).powi(2) - ((v - 1.) / 0.05).powi(2)).exp();
    add(c, WHITE, hot * 0.6)
}

/// The skyline: deep blue at the top left brightening into a white-hot glow low on
/// the right, faint rays from the glow, a few long fine lines sweeping through it (some
/// white, some in the streak colour), and specks of light round the glow.
fn skyline(p: Paint, u: f32, v: f32, aspect: f32, pixel: f32) -> [f32; 3] {
    let (gx, gy) = (0.8 * aspect, 0.62);
    let (dx, dy) = (u * aspect - gx, v - gy);
    let r = dx.hypot(dy);
    let mut c = hsl(p.back, 0.85, 0.3 + 0.22 * (1. - (r / 1.3).min(1.)));
    c = mix(c, hsl(p.back - 0.06, 0.85, 0.56), (-(r / 0.55).powi(2)).exp() * 0.55);
    c = add(c, WHITE, (-(r / 0.2).powi(2)).exp() * 0.12);

    let theta = dy.atan2(dx);
    let beam = |n: f32, p: f32, e: i32| (0.5 + 0.5 * (theta * n + p).sin()).powi(e);
    let ray = (beam(13., 0.7, 8) * 0.6 + beam(23., 2.9, 12) * 0.5) * (-r * 2.).exp();
    c = add(c, WHITE, ray * p.rays * 0.05);

    // Lines: (y at the left, slope, curve, sway, where it fades in, how bright, white?).
    const HAIRLINES: [(f32, f32, f32, f32, f32, f32, bool); 7] = [
        (0.02, 0.35, 0.1, 0.03, 0., 0.4, true),
        (0.3, 0.1, 0.45, 0.02, 0.2, 0.22, true),
        (0.45, 0.2, 0.2, 0.015, 0.35, 0.3, false),
        (0.62, 0.05, 0.3, 0.01, 0.25, 0.22, false),
        (-0.2, 0.7, 0.4, 0.04, 0.45, 0.2, true),
        (0.34, 0.25, -0.05, 0.02, 0.1, 0.18, true),
        (0.1, 0.25, 0.25, 0.03, 0.3, 0.2, false),
    ];
    let streak = hsl(p.accent, p.accent_s, 0.6);
    for (i, &(a, slope, curve, sway, from, bright, white)) in HAIRLINES.iter().enumerate() {
        let d = v - (a + slope * u + curve * u * u + sway * (6. * u + i as f32).sin());
        let fade = smoothstep(from, from + 0.2, u) * (1. - smoothstep(0.92, 1., u));
        c = add(c, if white { WHITE } else { streak }, fade * bright * LINES * line(d, pixel));
    }

    // Specks of light round the glow.
    let mut rng = fastrand::Rng::with_seed(7);
    for _ in 0..18 {
        let (angle, dist) = (rng.f32() * 2. * PI, 0.05 + rng.f32() * 0.35);
        let (size, bright) = (0.004 + rng.f32() * 0.012, 0.08 + rng.f32() * 0.17);
        let d = (u * aspect - gx - angle.cos() * dist).hypot(v - gy - angle.sin() * dist * 0.6);
        c = add(c, WHITE, bright * (1. - smoothstep(size * 0.6, size, d)));
    }
    c
}

/// A wallpaper stretched over `bounds`; with none drawn yet, the backdrop colour.
pub fn paint(image: Option<&Arc<RenderImage>>, back: f32, bounds: Bounds<Pixels>, window: &mut Window) {
    match image {
        Some(image) => {
            window.paint_image(bounds, bounds, Corners::default(), image.clone(), 0, false).ok();
        }
        None => {
            let [r, g, b] = hsl(back, 0.7, 0.2);
            window.paint_quad(gpui::fill(bounds, Rgba { r, g, b, a: 1. }));
        }
    }
}

/// A soap bubble, in logical pixels: centre, velocity (per second) and radius.
#[derive(Clone, Copy, Debug, Default)]
pub struct Bubble {
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub r: f32,
    pub phase: Phase,
}

/// Where a bubble is in its life: drifting in through a border, bouncing about inside,
/// or slipping out through a border to be dropped.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Phase {
    Entering,
    #[default]
    In,
    Leaving,
}

/// Bubbles per square logical pixel: nine in a 1200 x 760 window, about twenty filling a
/// 1080p screen.
const DENSITY: f32 = 9. / (1200. * 760.);

/// How many bubbles a `w` x `h` window holds.
fn count(w: f32, h: f32) -> usize {
    (w * h * DENSITY).round().clamp(1., 40.) as usize
}

/// A radius that fits a `w` x `h` window, if any does.
fn radius(w: f32, h: f32, rng: &mut fastrand::Rng) -> Option<f32> {
    let most = (w.min(h) / 2. - 1.).min(110.);
    (most >= 20.).then(|| (40. + rng.f32() * 70.).min(most))
}

fn drift(rng: &mut fastrand::Rng) -> f32 {
    35. + rng.f32() * 45.
}

/// Bubbles scattered over a `w` x `h` window, drifting every which way.
pub fn spawn(w: f32, h: f32, rng: &mut fastrand::Rng) -> Vec<Bubble> {
    let mut out: Vec<Bubble> = Vec::new();
    for _ in 0..count(w, h) {
        let Some(r) = radius(w, h, rng) else { break };
        // ponytail: a few tries for a free spot, then overlap; the collisions push them apart.
        let (mut x, mut y) = (0., 0.);
        for _ in 0..20 {
            (x, y) = (r + rng.f32() * (w - 2. * r).max(0.), r + rng.f32() * (h - 2. * r).max(0.));
            if out.iter().all(|b| (b.x - x).hypot(b.y - y) > b.r + r) {
                break;
            }
        }
        let (angle, speed) = (rng.f32() * 2. * PI, drift(rng));
        out.push(Bubble { x, y, vx: angle.cos() * speed, vy: angle.sin() * speed, r, phase: Phase::In });
    }
    out
}

/// Keeps the bubbles at the window's density as it's resized: a bigger window gets more,
/// drifting in through its borders; in a smaller one the extras nearest a border, and any
/// that no longer fit, slip out through it.
pub fn settle(bubbles: &mut Vec<Bubble>, w: f32, h: f32, rng: &mut fastrand::Rng) {
    let edge = |b: &Bubble| b.x.min(w - b.x).min(b.y).min(h - b.y);
    for b in bubbles.iter_mut() {
        if b.phase != Phase::Leaving && 2. * b.r > w.min(h) {
            leave(b, w, h);
        }
    }
    let mut staying: Vec<usize> = (0..bubbles.len()).filter(|&i| bubbles[i].phase != Phase::Leaving).collect();
    let want = count(w, h);
    if staying.len() > want {
        staying.sort_by(|&i, &j| edge(&bubbles[i]).total_cmp(&edge(&bubbles[j])));
        for &i in &staying[..staying.len() - want] {
            leave(&mut bubbles[i], w, h);
        }
    }
    for _ in staying.len()..want {
        let Some(r) = radius(w, h, rng) else { break };
        let (along, speed, slant) = (rng.f32(), drift(rng), (rng.f32() - 0.5) * 30.);
        let (x, y, vx, vy) = match rng.u8(0..4) {
            0 => (-r, r + along * (h - 2. * r), speed, slant),
            1 => (w + r, r + along * (h - 2. * r), -speed, slant),
            2 => (r + along * (w - 2. * r), -r, slant, speed),
            _ => (r + along * (w - 2. * r), h + r, slant, -speed),
        };
        bubbles.push(Bubble { x, y, vx, vy, r, phase: Phase::Entering });
    }
}

/// Sends a bubble out through its nearest border, at its usual pace.
fn leave(b: &mut Bubble, w: f32, h: f32) {
    let speed = b.vx.hypot(b.vy).max(40.);
    let sides = [(b.x, -1., 0.), (w - b.x, 1., 0.), (b.y, 0., -1.), (h - b.y, 0., 1.)];
    let (_, nx, ny) = sides.into_iter().min_by(|a, b| a.0.total_cmp(&b.0)).expect("four sides");
    if nx != 0. {
        b.vx = nx * speed;
    } else {
        b.vy = ny * speed;
    }
    b.phase = Phase::Leaving;
}

/// Moves the bubbles on `dt` seconds: they bounce off the window's edges and off each
/// other, heavier the bigger they are. One drifting in starts bouncing once it's wholly
/// inside; one leaving is dropped once it's wholly outside.
pub fn step(bubbles: &mut Vec<Bubble>, dt: f32, w: f32, h: f32) {
    for b in bubbles.iter_mut() {
        b.x += b.vx * dt;
        b.y += b.vy * dt;
        let inside = b.x >= b.r && b.x <= w - b.r && b.y >= b.r && b.y <= h - b.r;
        match b.phase {
            Phase::Entering if inside => b.phase = Phase::In,
            Phase::In => {}
            _ => continue,
        }
        if b.x < b.r {
            (b.x, b.vx) = (b.r, b.vx.abs());
        } else if b.x > w - b.r {
            (b.x, b.vx) = ((w - b.r).max(b.r), -b.vx.abs());
        }
        if b.y < b.r {
            (b.y, b.vy) = (b.r, b.vy.abs());
        } else if b.y > h - b.r {
            (b.y, b.vy) = ((h - b.r).max(b.r), -b.vy.abs());
        }
    }
    bubbles.retain(|b| b.phase != Phase::Leaving || (b.x + b.r > 0. && b.x - b.r < w && b.y + b.r > 0. && b.y - b.r < h));
    for i in 0..bubbles.len() {
        for j in i + 1..bubbles.len() {
            let (a, b) = (bubbles[i], bubbles[j]);
            if a.phase != Phase::In || b.phase != Phase::In {
                continue;
            }
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            let dist = dx.hypot(dy);
            let overlap = a.r + b.r - dist;
            if overlap <= 0. || dist < 1e-3 {
                continue;
            }
            let (nx, ny) = (dx / dist, dy / dist);
            let (ma, mb) = (a.r * a.r, b.r * b.r);
            // Push apart, the lighter one further.
            let (pa, pb) = (overlap * mb / (ma + mb), overlap * ma / (ma + mb));
            bubbles[i].x -= nx * pa;
            bubbles[i].y -= ny * pa;
            bubbles[j].x += nx * pb;
            bubbles[j].y += ny * pb;
            // An elastic bounce, if they're closing.
            let closing = (a.vx - b.vx) * nx + (a.vy - b.vy) * ny;
            if closing > 0. {
                let impulse = 2. * closing / (ma + mb);
                bubbles[i].vx -= impulse * mb * nx;
                bubbles[i].vy -= impulse * mb * ny;
                bubbles[j].vx += impulse * ma * nx;
                bubbles[j].vy += impulse * ma * ny;
            }
        }
    }
}

/// One bubble, in Frutiger Aero styling: clear glass, nearly nothing in the middle, a soft glow
/// gathering towards a thin bright rim in a soap film's swirling colours, and a crisp
/// highlight top left with a faint one opposite. What's behind shows through, bent by its
/// lens.
/// `dim` darkens it as the main area's smoke does (1 leaves it), so a bubble passing over
/// a cover, drawn above the smoke, keeps the colour it has everywhere else.
///
/// Drawn at the bubble's own size in device pixels and cached, so it's painted pixel for
/// pixel: GPUI doesn't mipmap, so one big sprite shrunk to each bubble's size shimmers at
/// the rim. Clear pixels keep the rim's colour, so smoothing at the edge doesn't pull in
/// black.
pub fn sprite(side: u32, dim: f32) -> Arc<RenderImage> {
    thread_local! {
        static SPRITES: std::cell::RefCell<std::collections::HashMap<(u32, u32), Arc<RenderImage>>> = Default::default();
    }
    let key = (side, (dim * 1000.).round() as u32);
    if let Some(sprite) = SPRITES.with_borrow(|s| s.get(&key).cloned()) {
        return sprite;
    }
    let radius = side as f32 / 2.;
    let pixels = crate::icons::padded(side, side, |x, y| {
        let (dx, dy) = ((x as f32 + 0.5) / radius - 1., (y as f32 + 0.5) / radius - 1.);
        let d = dx.hypot(dy);
        let edge = ((1. - d) * radius + 0.5).clamp(0., 1.);
        // A thin line just inside the edge, over a glow building towards it.
        let glow = 0.03 + smoothstep(0.5, 0.98, d).powf(1.5) * 0.42;
        let width = (2.4 / radius).max(0.025);
        let line = (1. - ((d - (1. - width)) / width).abs()).clamp(0., 1.) * 0.95;
        let film_a = glow + line * (1. - glow);
        // A soap film's colours: the hue swirls round the circle and shifts towards the
        // edge, as the film thins; the glow takes them, the rim line a lighter version.
        let hue = (dy.atan2(dx) / (2. * PI) + d * 1.3 + 0.1).rem_euclid(1.);
        let tinted = hsl(hue, 0.75, 0.68);
        let film: [f32; 3] = std::array::from_fn(|k| {
            let lift = line / film_a.max(1e-3) * 0.45;
            tinted[k] + (1. - tinted[k]) * lift
        });
        let alpha = film_a;
        let colour = std::array::from_fn::<f32, 3, _>(|k| film[k] * dim);
        bgra(colour, alpha * edge)
    });
    let sprite = Arc::new(RenderImage::new([image::Frame::new(pixels)]));
    SPRITES.with_borrow_mut(|s| s.insert(key, sprite.clone()));
    sprite
}

/// How far the rim pulls in what's behind it, as a share of the radius.
const BEND: f32 = 0.12;

/// What's behind bubble `b`, bent through its rim: `src` (a wallpaper or a cover), whose
/// pixel at logical point p is p × `scale` − `offset`, drawn `texels` texels to a logical
/// pixel; liquid glass bends a backdrop the same way. A point `d` of the radius out
/// shows what lies `bend × (1 − √(1 − d²))` further in, as through a sphere: nothing at
/// the centre, gently more outwards, hard at the rim. No
/// colour split, so a bubble keeps its colour whatever drifts behind it. In GPUI's BGRA
/// order, `padded` for `icons::paint`; the film sprite goes over it.
///
/// Only the part inside `clip` (logical x0, y0, x1, y1) is made, and only the ring and
/// the texels just outside it are worked out: what's returned is the image and where it
/// goes (logical x, y, w, h), or nothing if none of it is inside `clip`.
pub fn lens(
    src: &image::RgbaImage,
    scale: f32,
    offset: (f32, f32),
    b: &Bubble,
    texels: f32,
    clip: [f32; 4],
) -> Option<(image::RgbaImage, [f32; 4])> {
    let big = b.r * scale;
    let inner = (2. * b.r * texels).ceil().max(2.) as u32;
    // Lens texels to a logical pixel, and source pixels to a lens texel.
    let t = inner as f32 / (2. * b.r);
    let k = 2. * big / inner as f32;
    let (left, top) = (b.x - b.r, b.y - b.r);
    let span = |lo: f32, hi: f32, from: f32| {
        let a = ((lo - from) * t).floor().clamp(0., inner as f32) as u32;
        let z = ((hi - from) * t).ceil().clamp(0., inner as f32) as u32;
        (a < z).then_some((a, z))
    };
    let (tx0, tx1) = span(clip[0], clip[2], left)?;
    let (ty0, ty1) = span(clip[1], clip[3], top)?;
    let (cx, cy) = (b.x * scale - offset.0, b.y * scale - offset.1);
    let (w, h) = (src.width() as f32 - 1., src.height() as f32 - 1.);
    let raw = src.as_raw();
    let stride = src.width() as usize * 4;
    // Bilinear, clamped to the source: blue, green, red.
    let sample = |x: f32, y: f32| {
        let (x, y) = (x.clamp(0., w), y.clamp(0., h));
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (x0, y0) = (x0 as usize, y0 as usize);
        let (x1, y1) = ((x0 + 1).min(w as usize), (y0 + 1).min(h as usize));
        let (p00, p10) = (y0 * stride + x0 * 4, y0 * stride + x1 * 4);
        let (p01, p11) = (y1 * stride + x0 * 4, y1 * stride + x1 * 4);
        std::array::from_fn::<u8, 3, _>(|c| {
            let at = |p: usize| raw[p + c] as f32;
            let top = at(p00) + (at(p10) - at(p00)) * fx;
            let bottom = at(p01) + (at(p11) - at(p01)) * fx;
            (top + (bottom - top) * fy).round() as u8
        })
    };
    let outside = 1. + 2. * k / big;
    let pixels = crate::icons::padded(tx1 - tx0, ty1 - ty0, |x, y| {
        let (dx, dy) = ((x + tx0) as f32 + 0.5, (y + ty0) as f32 + 0.5);
        let (dx, dy) = (dx * k - big, dy * k - big);
        let d = dx.hypot(dy) / big;
        let edge = ((1. - d) * big / k + 0.5).clamp(0., 1.);
        // A sphere's bend, over the whole bubble: nothing at the centre, growing smoothly
        // out to the rim, with no edge anywhere for the eye to catch. The very middle,
        // where it's too slight to show, is left to the wallpaper itself.
        let ring = edge * smoothstep(0.06, 0.3, d);
        // Just outside the rim still takes the rim's colour, so smoothing at the edge
        // doesn't fringe dark.
        if d > outside || (ring <= 0. && d < 1.) {
            return image::Rgba([0; 4]);
        }
        let pull = BEND * big * (1. - (1. - d.min(1.).powi(2)).sqrt());
        let (ux, uy) = if d > 0. { (dx / (d * big), dy / (d * big)) } else { (0., 0.) };
        let [b, g, r] = sample(cx + dx - ux * pull, cy + dy - uy * pull);
        image::Rgba([b, g, r, (ring * 255.).round() as u8])
    });
    let at = [left + tx0 as f32 / t, top + ty0 as f32 / t, (tx1 - tx0) as f32 / t, (ty1 - ty0) as f32 / t];
    Some((pixels, at))
}

/// A lens made into an image, and where it goes (logical x, y, w, h).
pub type Lens = (LensImage, [f32; 4]);

/// What a lens is painted from: an image (uploaded), or a LiquidGlass frame GPUI draws on its
/// own device in its frame (`gpui_webgl::Snapshot::paint`).
#[derive(Clone)]
pub enum LensImage {
    Image(Arc<RenderImage>),
    Glass(Arc<gpui_webgl::Snapshot>),
}

/// A picture behind glass bubbles, for `glass_lenses`: BGRA, top row first, its pixel at
/// logical point p is p × `scale` − `offset`; over the whole bubble, or only inside `clip`
/// (logical x0, y0, x1, y1).
#[cfg(any(target_os = "windows", target_os = "linux"))]
pub struct GlassSource<'a> {
    pub image: &'a Arc<image::RgbaImage>,
    pub scale: f32,
    pub offset: (f32, f32),
    pub clip: Option<[f32; 4]>,
    /// How much of it shows over what's under it, 0..1.
    pub opacity: f32,
}

/// Extend the Metal-style bend to 20 logical pixels, keeping its 26-pixel peak.
/// Scale the bend down for small bubbles so the sample never crosses the centre.
#[cfg(any(target_os = "windows", target_os = "linux"))]
pub(crate) fn bubble_glass(radius: f32) -> crate::liquid_glass::Config {
    use crate::liquid_glass::{Config, DEFAULTS};
    #[cfg(windows)]
    {
        let width = 20.0_f32.min(radius * 0.4);
        Config {
            corner_radius: radius,
            bevel_mode: 2.,
            z_radius: width,
            refraction: 26. / 20.,
            // One fifth of the original colour split, strongest at the rim.
            chrom_aberration: 0.04,
            ..DEFAULTS
        }
    }
    #[cfg(target_os = "linux")]
    Config { corner_radius: radius, chrom_aberration: 0.2, ..DEFAULTS }
}

/// The bubbles as LiquidGlass panels, drawn by the library's own shaders (`liquid_glass`),
/// all layers in one batch: each a round panel the bubble's size,
/// over its layer's picture and, as the library
/// does, the glass drawn before it in that layer. Each comes back as a lens: an image of the
/// panel and its shadow padding at `dpr` device pixels to a logical one, `padded` for
/// `icons::paint`, and where it goes; the soap film goes over it (`paint_bubbles`).
#[cfg(any(target_os = "windows", target_os = "linux"))]
pub fn glass_lenses(
    glass: &mut crate::liquid_glass::Glass,
    bubbles: &[Bubble],
    behind: &[Vec<GlassSource>],
    dpr: f32,
    pool: u8,
) -> Result<Vec<Option<Lens>>, String> {
    use crate::liquid_glass::{Layer, Panel, SHADOW_PAD};
    let panels: Vec<Panel> = bubbles
        .iter()
        .zip(behind)
        .map(|(b, sources)| Panel {
            layers: sources.iter().map(|s| Layer { picture: s.image.clone(), scale: s.scale, offset: s.offset, clip: s.clip, opacity: s.opacity }).collect(),
            group: 0,
            origin: (b.x - b.r - SHADOW_PAD, b.y - b.r - SHADOW_PAD),
            side: ((2. * b.r + 2. * SHADOW_PAD) * dpr).round().max(1.) as i32,
            size: (2. * b.r, 2. * b.r),
            dpr,
            config: bubble_glass(b.r),
        })
        .collect();
    let images = glass.frames(&panels, pool).map_err(|e| format!("{e:#}"))?;
    Ok(images
        .into_iter()
        .zip(&panels)
        .map(|(image, p)| {
            let side = p.side as f32 / dpr;
            Some((LensImage::Glass(image?), [p.origin.0, p.origin.1, side, side]))
        })
        .collect())
}

/// `lens`, made into an image to paint.
pub fn lens_image(src: &image::RgbaImage, scale: f32, offset: (f32, f32), b: &Bubble, texels: f32, clip: [f32; 4]) -> Option<Lens> {
    lens(src, scale, offset, b, texels, clip).map(|(pixels, at)| (LensImage::Image(Arc::new(RenderImage::new([image::Frame::new(pixels)]))), at))
}

/// The bubbles' live glass, painted before their soap film so the film sits over it.
/// Each bubble is a clear glass disc that samples whatever the frame has drawn under it.
#[cfg(target_os = "macos")]
pub fn paint_glass(bubbles: &[Bubble], origin: gpui::Point<Pixels>, window: &mut Window) {
    use gpui::{LiquidGlassVariant, PaintLiquidGlass};
    for b in bubbles {
        window.paint_liquid_glass(PaintLiquidGlass {
            bounds: Bounds::new(
                point(origin.x + px(b.x - b.r), origin.y + px(b.y - b.r)),
                size(px(2. * b.r), px(2. * b.r)),
            ),
            corner_radius: px(b.r),
            variant: LiquidGlassVariant::Clear,
            interaction: 0.0,
        });
    }
}

/// The bubbles over whatever's painted, `origin` being the window's top left: each one's
/// lens, if it has one, under its film, darkened by `dim` (see `sprite`).
pub fn paint_bubbles(
    bubbles: &[Bubble],
    lenses: &[Option<Lens>],
    dim: f32,
    origin: gpui::Point<Pixels>,
    window: &mut Window,
) {
    let scale = window.scale_factor();
    for (i, b) in bubbles.iter().enumerate() {
        let sprite = sprite((2. * b.r * scale).round().max(2.) as u32, dim);
        let at = Bounds::new(point(origin.x + px(b.x - b.r), origin.y + px(b.y - b.r)), size(px(2. * b.r), px(2. * b.r)));
        if let Some(Some((lens, [x, y, w, h]))) = lenses.get(i) {
            let lens_at = Bounds::new(point(origin.x + px(*x), origin.y + px(*y)), size(px(*w), px(*h)));
            match lens {
                LensImage::Image(image) => crate::icons::paint(lens_at, image.clone(), window),
                // Its canvas has a clear texel all round, as `icons::paint` takes an image:
                // the texture spans the lens and that texel either side.
                LensImage::Glass(frame) => {
                    let texel = px(1. / scale);
                    if let Err(e) = frame.paint(window, lens_at.dilate(texel)) {
                        eprintln!("liquid glass: {e:#}");
                    }
                }
            }
        }
        crate::icons::paint(at, sprite, window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lens_is_clear_in_the_middle_and_bends_the_rim_inwards() {
        // A wallpaper dark on the left, bright on the right.
        let wall = image::RgbaImage::from_fn(200, 100, |x, _| {
            let v = (x * 255 / 199) as u8;
            image::Rgba([v, v, v, 255])
        });
        let b = Bubble { x: 100., y: 50., r: 40., ..Bubble::default() };
        let (img, at) = lens(&wall, 1., (0., 0.), &b, 1., [0., 0., 200., 100.]).unwrap();
        assert_eq!(at, [60., 10., 80., 80.]);
        assert_eq!(img.dimensions(), (82, 82), "the wallpaper's resolution, a texel more round it");
        assert_eq!(img.get_pixel(1, 1)[3], 0, "round");
        let (part, at) = lens(&wall, 1., (0., 0.), &b, 1., [0., 0., 100., 100.]).unwrap();
        assert_eq!((part.dimensions(), at), ((42, 82), [60., 10., 40., 80.]), "only what's inside the clip");
        assert_eq!(part.get_pixel(1, 41), img.get_pixel(1, 41));
        assert!(lens(&wall, 1., (0., 0.), &b, 1., [150., 0., 200., 100.]).is_none());
        // Inner texel x is wallpaper x 60 + x.
        let straight = |x: u32| ((60 + x) * 255 / 199) as i32;
        let (mid, rim) = (img.get_pixel(41, 41), img.get_pixel(1, 41));
        assert_eq!(mid[3], 0, "the middle is left to the wallpaper itself");
        assert!(rim[3] > 0 && rim[1] as i32 > straight(0) + 3, "the left rim shows what's further in (brighter)");
        assert_eq!((rim[0], rim[1]), (rim[1], rim[2]), "no colour split");
    }

    #[test]
    fn equal_bubbles_meeting_head_on_swap_speeds() {
        let mut b = vec![
            Bubble { x: 100., y: 100., vx: 50., r: 20., ..Bubble::default() },
            Bubble { x: 139., y: 100., vx: -30., r: 20., ..Bubble::default() },
        ];
        step(&mut b, 0., 1000., 1000.);
        assert!((b[0].vx + 30.).abs() < 1e-3 && (b[1].vx - 50.).abs() < 1e-3, "{b:?}");
        assert!(b[1].x - b[0].x >= 40. - 1e-3, "pushed apart");
    }

    #[test]
    fn bubbles_stay_in_the_window_and_keep_moving() {
        let mut rng = fastrand::Rng::with_seed(7);
        let (w, h) = (900., 600.);
        let mut b = spawn(w, h, &mut rng);
        for _ in 0..5000 {
            step(&mut b, 1. / 45., w, h);
        }
        for b in &b {
            assert!(b.x >= b.r - 1. && b.x <= w - b.r + 1. && b.y >= b.r - 1. && b.y <= h - b.r + 1., "{b:?}");
            assert!(b.vx.hypot(b.vy) > 1., "{b:?}");
        }
    }

    #[test]
    fn the_count_follows_the_window_size_in_and_out_through_the_borders() {
        let mut rng = fastrand::Rng::with_seed(3);
        let mut b = spawn(1200., 760., &mut rng);
        assert_eq!(b.len(), 9);
        // Twice the area: nine more drift in and settle inside.
        settle(&mut b, 2400., 760., &mut rng);
        assert_eq!(b.len(), 18);
        assert_eq!(b.iter().filter(|b| b.phase == Phase::Entering).count(), 9);
        for _ in 0..1000 {
            step(&mut b, 1. / 45., 2400., 760.);
        }
        assert!(b.iter().all(|b| b.phase == Phase::In), "all in: {b:?}");
        // Back to half: nine slip out and are dropped, the rest stay.
        settle(&mut b, 1200., 760., &mut rng);
        assert_eq!(b.iter().filter(|b| b.phase == Phase::Leaving).count(), 9);
        settle(&mut b, 1200., 760., &mut rng);
        assert_eq!(b.iter().filter(|b| b.phase == Phase::Leaving).count(), 9, "settling again sends no more");
        for _ in 0..2000 {
            step(&mut b, 1. / 45., 1200., 760.);
        }
        assert_eq!(b.len(), 9);
        assert!(b.iter().all(|b| b.phase == Phase::In));
    }

    #[test]
    fn album_colours_take_the_complement_and_swap_trades_them() {
        let look = AeroLook { album: true, ..AeroLook::default() };
        let p = Paint::new(look, Some(0.1));
        assert!((p.back - 0.1).abs() < 0.01 && p.streak.abs() < 0.01, "analogous streaks: {p:?}");
        assert!((p.accent - 0.6).abs() < 0.01 && p.accent_s < 0.6, "a soft complement: {p:?}");
        let swapped = Paint::new(AeroLook { swap: true, ..look }, Some(0.1));
        assert_eq!((swapped.back, swapped.streak), (p.streak, p.back));
        // A grey cover keeps the sliders' colours.
        assert_eq!(Paint::new(look, None).back, look.back_hue);
    }

    #[test]
    fn both_wallpapers_take_the_backdrop_hue() {
        for style in [AeroStyle::Aurora, AeroStyle::Skyline] {
            let paint = Paint { style, back: 0.62, streak: 0.62, accent: 0.62, accent_s: 0.85, rays: 0.5 };
            let [b, _, r, _] = wallpaper(paint, 160, 90).get_pixel(60, 20).0;
            assert!(b > r, "{style:?}: a blue look is blue");
        }
        let sky = wallpaper(Paint { style: AeroStyle::Skyline, back: 0.6, streak: 0.3, accent: 0.3, accent_s: 0.85, rays: 0.5 }, 160, 90);
        let lum = |x: u32, y: u32| sky.get_pixel(x, y).0[..3].iter().map(|&c| c as u32).sum::<u32>();
        assert!(lum(128, 56) > lum(5, 5) * 2, "skyline: bright at the glow, dark at the top left");
    }

    /// The wallpaper at 1280x720 with bubbles over it, as a PNG at `LARPLAYER_AERO_PNG`:
    /// `cargo test aero_preview -- --ignored`.
    #[test]
    #[ignore]
    fn aero_preview() {
        let path = std::env::var("LARPLAYER_AERO_PNG").expect("set LARPLAYER_AERO_PNG");
        let (w, h) = (1280u32, 720u32);
        let style = if path.contains("skyline") { AeroStyle::Skyline } else { AeroStyle::Aurora };
        let (back, streak) = style.hues();
        let album = std::env::var("LARPLAYER_AERO_ALBUM").ok().and_then(|h| h.parse().ok());
        let look = AeroLook { style, back_hue: back, streak_hue: streak, album: album.is_some(), ..AeroLook::default() };
        let wall = wallpaper(Paint::new(look, album), w as usize, h as usize);
        let sprite = sprite(256, 1.);
        let sprite = sprite.as_bytes(0).unwrap();
        let bubbles = spawn(w as f32, h as f32, &mut fastrand::Rng::with_seed(3));
        let out = image::RgbImage::from_fn(w, h, |x, y| {
            let [b, g, r, _] = wall.get_pixel(x, y).0;
            let mut c = [r, g, b].map(|v| v as f32 / 255.);
            for bub in &bubbles {
                let (u, v) = ((x as f32 - bub.x + bub.r) / (2. * bub.r), (y as f32 - bub.y + bub.r) / (2. * bub.r));
                if (0. ..1.).contains(&u) && (0. ..1.).contains(&v) {
                    let i = ((1 + (v * 256.) as usize) * 258 + 1 + (u * 256.) as usize) * 4;
                    let a = sprite[i + 3] as f32 / 255.;
                    for (k, ch) in [2, 1, 0].into_iter().enumerate() {
                        c[k] = c[k] * (1. - a) + sprite[i + ch] as f32 / 255. * a;
                    }
                }
            }
            image::Rgb(c.map(|v| (v * 255.) as u8))
        });
        out.save(path).unwrap();
    }
}
