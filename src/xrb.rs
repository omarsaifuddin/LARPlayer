//! The ribbon backdrop (XRB in the code), inspired by the PS3's XMB. Ported from
//! linkev/PlayStation-3-XMB (`ps3xmbwave/`, https://github.com/linkev/PlayStation-3-XMB,
//! MIT License, Copyright (c) 2025 Mart; the text is in NOTICE), the WebGL renderer XMB5
//! captures its wave from:
//!
//! - `spline-reverse.js`: the reverse-engineered pipeline that turns the firmware's
//!   spline settings into a 256x64 height texture each frame;
//! - `spline.js`: the vertex wave over a 100x100 mesh, and its fresnel shading (white,
//!   alpha 0.5 (1 - n.z)^4 x opacity x brightness, blended over the background);
//! - `particles.js`: the sparkles.
//!
//! On macOS, Metal rasterizes the shaded mesh. Other platforms use a CPU image with
//! linear filtering. Each column of the image walks down the mesh's rows and lays every
//! band between two rows over the pixels it covers, weighted by how much of each pixel
//! it covers. Since every layer is white, laying them on in any order gives the same
//! image, and drawing that image over the gradient is the same as blending the layers
//! onto it one by one, as WebGL does.
//!
//! Adaptive: the gradient takes the album's hue from the scene's accent, so it blends
//! between albums like the default washes. A grey accent (no album, or a monochrome
//! cover) gives the XRB's silver-grey.

use crate::config::{XrbColour, XrbLook};
#[cfg(not(target_os = "macos"))]
use gpui::{Corners, RenderImage};
use gpui::{Bounds, Hsla, Pixels, Rgba, Window, fill, linear_color_stop, linear_gradient, point, px, size};
use std::f32::consts::PI;
use std::sync::Arc;

// spline.js settings, as tuned in linkev's own controls for a transparent, silky sheet
// (the FFD values are its defaults).
const FLOW_SPEED: f32 = 1.2;
const TENSION: f32 = 0.5;
const DAMPING: f32 = 0.0;
const LENGTH: f32 = 0.381;
const SPACING: f32 = 55.0;
const TIME_STEP: f32 = 1.05;
const BAND_AMPLITUDE: f32 = 0.488;
const BAND_SECONDARY_FREQ: f32 = 6.4;
const BAND_SECONDARY_AMP: f32 = 0.114;
const TRAVEL_AMP1: f32 = 0.017;
const TRAVEL_SPEED2: f32 = 0.35;
const TRAVEL_AMP2: f32 = 0.008;
const PERTURBATION: f32 = 0.083;
const PERTURBATION_SCALE: f32 = 0.002;
const WAVE_COS_AMP: f32 = 0.058;
const WAVE_BIAS: f32 = -0.148;
const WAVE_HEIGHT_SCALE: f32 = 0.6;
const WAVE_SOFT_CLIP: f32 = 0.075;
const RE_PIPELINE_BLEND: f32 = 0.42;
const RE_DESCRIPTOR_STRENGTH: f32 = 0.01;
const RE_SYNTHETIC_DESCRIPTOR_SEED: i32 = 0;
const RE_KERNEL_GAIN: f32 = 0.0;
const RE_NORMALIZE_GAIN: f32 = 0.08;
const RE_KERNEL_PHASE_STEP: f32 = 0.45;
const RE_INDEX_JITTER: f32 = 0.025;
const RE_TEMPORAL_SMOOTH: f32 = 0.78;
const FRESNEL_POWER: i32 = 8;
const FRESNEL_SCALE: f32 = 0.5;
const OPACITY: f32 = 0.79;
const BRIGHTNESS: f32 = 0.98;
const Z_DETAIL_SCALE: f32 = 0.08;
const FFD_SCALE1_X: f32 = 5.67726;
const FFD_SCALE2_Z: f32 = 2.88782;
const FFD_Y_AMP: f32 = 0.05;
const FFD_Z_AMP: f32 = 0.06;

// particles.js settings, tuned the same way. Their flow speed is particles-settings.js's
// own, separate from the wave's.
const PARTICLES: usize = 350;
const PARTICLE_FLOW_SPEED: f32 = 0.18;
const PARTICLE_OPACITY: f32 = 0.75;
const PARTICLE_SIZE_BASE: f32 = 2.6;
const PARTICLE_SIZE_VAR: f32 = 1.5;

// spline-reverse.js's PS3 constants.
const B380_SIZE: usize = 0x2200;
const TABLE_ENTRIES: usize = 0x169;
const LOOP_ITERS: usize = 8;
const KERNEL_VECS: usize = LOOP_ITERS * 8;
const CONTROL_POINTS: usize = 28;
const NORM_A: [f32; 4] = [0.39584, -0.0052389996, -0.58664495, 0.189007];
const NORM_B: [f32; 4] = [-0.003751, -0.57536095, 0.161975, 0.417137];
const R37_WORDS: [usize; 4] = [0x00, 0x11, 0x22, 0x33];

/// The height texture, as spline.js sizes it.
const TEX_W: usize = 256;
const TEX_H: usize = 64;
/// spline.js's mesh: `createGrid(gl, waveProg, 100)`.
const GRID: usize = 100;

/// The wave's state from frame to frame: the pipeline's descriptor bytes and its
/// temporally smoothed kernel. Plain data, so it's drawn on a background thread.
pub struct Wave {
    /// The spline table from `decodeCoefficients` and `buildSplineTable`: the descriptor
    /// has no motion, so it never changes.
    table: Vec<f32>,
    /// The B-spline's segment and weights for each texel column.
    spline: Vec<(usize, [f32; 4])>,
    /// Per control point: sin and cosine of each x-only phase term.
    col: [[f32; 10]; CONTROL_POINTS],
    kernel_prev: [f32; KERNEL_VECS * 4],
    last_t: Option<f32>,
    tex: Vec<f32>,
}

impl Default for Wave {
    fn default() -> Self {
        let b380 = build_b380();
        let table = build_table(&b380);
        let spline = (0..TEX_W).map(|xi| spline_basis(xi as f32 / (TEX_W - 1) as f32)).collect();
        let col = std::array::from_fn(|i| {
            let x = i as f32 / (CONTROL_POINTS - 1) as f32;
            let angles = [x * 6.2, x * 4.8, x * PI * 1.3, x * PI * 2.8, x * (4. + LENGTH * 2.) * SPACING * 0.01];
            let mut c = [0f32; 10];
            for (pair, angle) in c.chunks_exact_mut(2).zip(angles) {
                pair[0] = angle.sin();
                pair[1] = angle.cos();
            }
            c
        });
        Self {
            table,
            spline,
            col,
            kernel_prev: [0.; KERNEL_VECS * 4],
            last_t: None,
            tex: vec![0.; TEX_W * TEX_H],
        }
    }
}

/// `decodeCoefficients` and `buildSplineTable`, done once: the descriptor motion is zero,
/// so with `b380` fixed the table is constant.
fn build_table(b380: &[u8]) -> Vec<f32> {
    let b300 = [DAMPING, LENGTH, TENSION, SPACING * 0.001];
    let mut table = vec![0f32; TABLE_ENTRIES * 4];
    for entry in 0..TABLE_ENTRIES {
        let desc = (entry * 0x130) % B380_SIZE;
        let mut coeffs = [0f32; 16];
        for blk in 0..4 {
            for lane in 0..4 {
                let byte = b380[(desc + blk * 0x10 + lane * 4 + entry % 7) % B380_SIZE] as f32 / 255.;
                let harmonic = (entry as f32 * 0.07 + blk as f32 * 0.91 + lane as f32 * 1.37).sin();
                coeffs[blk * 4 + lane] = (byte * 2. - 1.) * 0.75 + harmonic * 0.25;
            }
        }
        for lane in 0..4 {
            let raw = coeffs[lane] * b300[0] + coeffs[4 + lane] * b300[1] + coeffs[8 + lane] * b300[2] + coeffs[12 + lane] * b300[3];
            let denom = NORM_B[lane].abs().max(0.05).copysign(NORM_B[lane]);
            table[entry * 4 + lane] = ((raw - NORM_A[lane]) / denom * RE_NORMALIZE_GAIN).tanh();
        }
    }
    table
}

/// The segment and cubic weights of the uniform B-spline at `u`.
fn spline_basis(u: f32) -> (usize, [f32; 4]) {
    let n = (CONTROL_POINTS - 3) as f32;
    let s = (u * n).clamp(0., n - 1e-6);
    let seg = s as usize;
    let t = s - seg as f32;
    let (t2, t3) = (t * t, t * t * t);
    let b = [(1. - 3. * t + 3. * t2 - t3) / 6., (4. - 6. * t2 + 3. * t3) / 6., (1. + 3. * t + 3. * t2 - 3. * t3) / 6., t3 / 6.];
    (seg, b)
}

// The macOS wave; tested against the CPU sheet on Windows too.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod gpu;
#[cfg(target_os = "macos")]
mod metal;
#[cfg(target_os = "macos")]
pub use metal::{Shown, draw_frame};

#[cfg(not(target_os = "macos"))]
pub use software::{Shown, draw_frame};
#[cfg(not(target_os = "macos"))]
mod software;

fn fract(v: f32) -> f32 {
    v - v.floor()
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a * (1. - t) + b * t
}

/// `SyntheticDescriptorSource.buildB380`, in doubles as JavaScript runs it.
fn build_b380() -> Vec<u8> {
    let hash01 = |x: f64| {
        let v = x.sin() * 43758.5453123;
        v - v.floor()
    };
    let (length, tension, scale) = (LENGTH as f64, TENSION as f64, PERTURBATION_SCALE as f64);
    (0..B380_SIZE)
        .map(|i| {
            let f = i as f64 / B380_SIZE as f64;
            let wave = ((f * 97.) * (0.3 + length)).sin() * 0.5
                + ((f * 211.) * (0.15 + tension * 3.)).sin() * 0.3
                + ((f * 17.) * (0.2 + scale * 2.)).sin() * 0.2;
            let noise = hash01(i as f64 * 13.37 + RE_SYNTHETIC_DESCRIPTOR_SEED as f64 * 0.01) * 2. - 1.;
            let v = ((wave * RE_DESCRIPTOR_STRENGTH as f64 + noise * 0.35 + 1.) * 0.5).clamp(0., 1.);
            (v * 255.) as u8
        })
        .collect()
}

/// `evalSpline`: a uniform cubic B-spline through `cp` at `u` in 0..1.
#[cfg(test)]
fn eval_spline(cp: &[f32], u: f32) -> f32 {
    let (seg, b) = spline_basis(u);
    b[0] * cp[seg] + b[1] * cp[seg + 1] + b[2] * cp[seg + 2] + b[3] * cp[seg + 3]
}

impl Wave {
    /// `writeDisplacementTexture`: the pipeline's 256x64 heights at `t` seconds.
    /// `band` is the bandAmplitude, which sets how far the sheet's rows fan apart.
    fn update_texture(&mut self, t: f32, band: f32, ripple: f32) {
        // runKernel, over the constant spline table.
        let table = &self.table;
        let sample = |idx: f32| -> [f32; 4] {
            let i0 = idx.floor() as usize % TABLE_ENTRIES;
            let i1 = (i0 + 1) % TABLE_ENTRIES;
            let f = fract(idx);
            std::array::from_fn(|k| table[i0 * 4 + k] * (1. - f) + table[i1 * 4 + k] * f)
        };
        let mut kernel = [0f32; KERNEL_VECS * 4];
        for iter in 0..LOOP_ITERS {
            let phase = t * RE_KERNEL_PHASE_STEP + iter as f32 * 0.37;
            let v: [[f32; 4]; 4] = std::array::from_fn(|lane| {
                let word = (R37_WORDS[lane] + iter * 0x13) & 0xff;
                let base = (19 * ((word >> 4) & 0xff) + (word & 0xf)) % TABLE_ENTRIES;
                let jitter = (phase + lane as f32 * 0.77).sin() * RE_INDEX_JITTER * TABLE_ENTRIES as f32;
                sample((base as f32 + jitter).rem_euclid(TABLE_ENTRIES as f32))
            });
            let (mix_a, mix_b) = (0.5 + 0.5 * (phase * 0.7).sin(), 0.5 + 0.5 * (phase * 0.9).cos());
            let lerp = |a: [f32; 4], b: [f32; 4], t: f32| -> [f32; 4] { std::array::from_fn(|k| mix(a[k], b[k], t)) };
            let diff = |a: [f32; 4], b: [f32; 4]| -> [f32; 4] { std::array::from_fn(|k| a[k] - b[k]) };
            let stores = [
                lerp(v[0], v[1], mix_a),
                lerp(v[1], v[2], mix_b),
                lerp(v[2], v[3], mix_a),
                lerp(v[3], v[0], mix_b),
                diff(v[1], v[0]),
                diff(v[2], v[1]),
                diff(v[3], v[2]),
                diff(v[0], v[3]),
            ];
            for (s, vec) in stores.iter().enumerate() {
                kernel[(iter * 8 + s) * 4..][..4].copy_from_slice(vec);
            }
        }
        // The reference smooths once per frame at the browser's 60 fps; here it's per
        // second of time, so it behaves the same at any frame rate.
        let dt = self.last_t.map_or(1. / 60., |last| (t - last).clamp(0., 0.25));
        self.last_t = Some(t);
        let keep = RE_TEMPORAL_SMOOTH.powf(dt * 60.);
        for (prev, k) in self.kernel_prev.iter_mut().zip(&mut kernel) {
            *prev = *prev * keep + *k * (1. - keep);
            *k = *prev;
        }
        // The control points of each row, through the B-spline. Every phase that varies
        // with x only is rolled into `col`; each row's phases are two trig pairs, and the
        // sums become products of the two.
        let flow = t * FLOW_SPEED * TIME_STEP;
        let mut cp = [0f32; CONTROL_POINTS];
        for row in 0..TEX_H {
            let z = row as f32 / (TEX_H - 1) as f32 * 2. - 1.;
            let row_phase = flow * 0.25 + z * 1.7;
            let secondary = z * BAND_SECONDARY_FREQ + flow * 0.09;
            let travel = flow * TRAVEL_SPEED2 - z * 1.2;
            let perturb = (z * 4. - flow * 0.6) * (SPACING * 0.01);
            let sin_cos = |a: f32| (a.sin(), a.cos());
            let (s1, c1) = sin_cos(row_phase);
            let (s2, c2) = sin_cos(secondary);
            let (s3, c3) = sin_cos(z * 0.8);
            let (s4, c4) = sin_cos(travel);
            let (s5, c5) = sin_cos(perturb);
            for (i, point) in cp.iter_mut().enumerate() {
                let kvf = row as f32 * 0.93 + i as f32 * 0.61 + flow * 0.35;
                let kv0 = (kvf.floor() as usize) % KERNEL_VECS;
                let kv1 = (kv0 + 1) % KERNEL_VECS;
                let kt = fract(kvf);
                let kbase0 = kv0 * 4;
                let kbase1 = kv1 * 4;
                let k = |c: usize| mix(kernel[kbase0 + c], kernel[kbase1 + c], kt);
                let c = &self.col[i];
                let core = (k(0) * 0.45 + k(1) * 0.25 + k(2) * 0.2 + k(3) * 0.1) * RE_KERNEL_GAIN
                    + (s1 * c[1] + c1 * c[0]) * band
                    + (c[3] * c2 - c[2] * s2) * BAND_SECONDARY_AMP * ripple;
                let legacy = (c[4] * c3 + c[5] * s3) * TRAVEL_AMP1 * TENSION
                    + (c[6] * c4 + c[7] * s4) * TRAVEL_AMP2
                    + PERTURBATION * ripple * PERTURBATION_SCALE * (c[8] * c5 + c[9] * s5);
                *point = core * RE_PIPELINE_BLEND + legacy * (1. - RE_PIPELINE_BLEND);
            }
            for (xi, &(seg, b)) in self.spline.iter().enumerate() {
                self.tex[row * TEX_W + xi] = b[0] * cp[seg] + b[1] * cp[seg + 1] + b[2] * cp[seg + 2] + b[3] * cp[seg + 3];
            }
        }
    }

    /// `texture(uSplineTex, uv).r`: bilinear, clamped to the edge, at texel centres.
    fn sample(&self, u: f32, v: f32) -> f32 {
        let x = (u * TEX_W as f32 - 0.5).clamp(0., (TEX_W - 1) as f32);
        let y = (v * TEX_H as f32 - 0.5).clamp(0., (TEX_H - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(TEX_W - 1), (y0 + 1).min(TEX_H - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let row = |y: usize| mix(self.tex[y * TEX_W + x0], self.tex[y * TEX_W + x1], fx);
        mix(row(y0), row(y1), fy)
    }

    /// spline.js's vertex shader: the mesh point at `a` (-1..1 on both axes) at `t`,
    /// in clip space (y up; z is depth, which only tilts the shading). `ripple` scales
    /// its smaller folds (1 as the original), and `lift` raises the whole sheet.
    fn vertex(&self, ax: f32, ay: f32, t: f32, ripple: f32, lift: f32) -> [f32; 3] {
        let (u, v) = ((ax + 1.) * 0.5, (ay + 1.) * 0.5);
        let x = ax;
        let mut y = self.sample(u, v);
        let mut z = ay;
        y += (x * FFD_SCALE1_X + t * FLOW_SPEED).sin() * FFD_Y_AMP * ripple + lift;
        z += (z * FFD_SCALE2_Z + t * FLOW_SPEED).cos() * FFD_Z_AMP;
        let mut base = (x * 2. - t * 0.5 * TIME_STEP).cos() * WAVE_COS_AMP + WAVE_BIAS;
        base *= 1. - DAMPING;
        base += TENSION * (x * LENGTH + t * FLOW_SPEED * TIME_STEP * 0.25).sin();
        let structured = PERTURBATION
            * ripple
            * PERTURBATION_SCALE
            * (((x * LENGTH * 6. + z * 0.5) * SPACING * 0.01 + t * FLOW_SPEED * TIME_STEP * 0.7).sin() * 0.5
                + ((x * LENGTH * 10. - z * 0.8) * SPACING * 0.005 - t * FLOW_SPEED * TIME_STEP * 0.35).sin() * 0.25);
        let total = (base + structured) * WAVE_HEIGHT_SCALE;
        y -= WAVE_SOFT_CLIP * (total / WAVE_SOFT_CLIP).tanh();
        z -= self.sample(fract(u - t * FLOW_SPEED * 0.04 * TIME_STEP), v) * Z_DETAIL_SCALE;
        [x, y, z]
    }
}

/// spline.js's fragment shader for a patch of the mesh with corners `p00 p10 p01 p11`:
/// the normal from its screen-space derivatives is the patch's own normal (facing the
/// viewer), so alpha is 0.5 (1 - n.z)^4 x opacity x brightness: clear face-on,
/// brightest edge-on. `strength` scales the opacity, and `power` (the original's 4... 8)
/// how tightly the light keeps to the edges.
fn shade(p00: [f32; 3], p10: [f32; 3], p01: [f32; 3], p11: [f32; 3], strength: f32, power: f32) -> f32 {
    let d1: [f32; 3] = std::array::from_fn(|k| p11[k] - p00[k]);
    let d2: [f32; 3] = std::array::from_fn(|k| p01[k] - p10[k]);
    let n = [d1[1] * d2[2] - d1[2] * d2[1], d1[2] * d2[0] - d1[0] * d2[2], d1[0] * d2[1] - d1[1] * d2[0]];
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    let nz = if len > 1e-12 { n[2].abs() / len } else { 0. };
    FRESNEL_SCALE * (1. - nz).powf(power) * OPACITY * strength * BRIGHTNESS
}

#[cfg(any(test, not(target_os = "macos")))]
/// Lays a band between two (pixel row, opacity) ends, in either order, into a
/// column's optical depth: its opacity runs evenly from one end to the other, and each
/// pixel takes it by how much of the pixel the band covers. Depth adds up, so a pixel
/// split between two bands of the sheet comes out exactly as one band would, with no
/// seam where they meet; the pixel's opacity is 1 - e^-depth.
fn lay_band(column: &mut [f32], (y0, a0): (f32, f32), (y1, a1): (f32, f32)) {
    let (lo, hi) = if y0 < y1 { (y0, y1) } else { (y1, y0) };
    let span = y1 - y0;
    let (first, last) = (lo.floor().max(0.) as usize, (hi.ceil().max(0.) as usize).min(column.len()));
    for (p, depth) in column.iter_mut().enumerate().take(last).skip(first) {
        let (top, bottom) = (lo.max(p as f32), hi.min(p as f32 + 1.));
        let cover = bottom - top;
        if cover > 0. {
            let along = if span.abs() > 1e-6 { (((top + bottom) / 2. - y0) / span).clamp(0., 1.) } else { 0.5 };
            *depth -= (1. - mix(a0, a1, along).min(0.999)).ln() * cover;
        }
    }
}

/// The gradient's top and bottom: the album hue, saturated and mid-toned like the PS3's
/// blue (about #2032a0 to #2d55e0), a touch darker so the UI's light text still reads.
pub fn gradient(accent: Rgba) -> (Rgba, Rgba) {
    let a = Hsla::from(accent);
    let s = (a.s * 1.1).min(0.75);
    (Hsla { h: a.h, s, l: 0.28, a: 1. }.to_rgb(), Hsla { h: (a.h - 0.01).rem_euclid(1.), s, l: 0.45, a: 1. }.to_rgb())
}

/// How fast the wave runs for `look`'s speed: a quarter of the original's pace up to
/// nearly three times it, the original's at the middle.
pub fn pace(look: XrbLook) -> f32 {
    2f32.powf((look.speed - 0.5) * 3.)
}

/// The colour the gradient's drawn in: the album's (`album`), the user's hue, or the
/// PS3's colour for this month.
pub fn accent(look: XrbLook, album: Rgba) -> Rgba {
    match look.colour {
        XrbColour::Album => album,
        XrbColour::Hue => Hsla { h: look.hue, s: 0.7, l: 0.6, a: 1. }.to_rgb(),
        XrbColour::Monthly => gpui::rgb(MONTHS[now().0 as usize - 1]),
    }
}

/// The XRB's colour when it isn't the album's: the user's own or the PS3's month. The
/// UI's highlight and the analogous washes are made from it, as they are from an album's.
pub fn own(look: XrbLook) -> Option<Hsla> {
    (look.colour != XrbColour::Album).then(|| Hsla::from(accent(look, Rgba::default())))
}

/// The gradient for `look` over `album`: as `gradient`; the user's own colour kept as dark
/// as the PS3's blue, so the light text reads on any hue (a green or yellow at the same
/// saturation and lightness is far brighter); and the PS3's month lit for the time of day
/// as the console lights it.
pub fn backdrop(look: XrbLook, album: Rgba) -> (Rgba, Rgba) {
    let colour = accent(look, album);
    let (top, bottom) = if look.style.is_classic() {
        let a = Hsla::from(colour);
        let s = (a.s * 0.55).min(0.42);
        let shade = |l| Hsla { h: a.h, s, l, a: 1. }.to_rgb();
        (shade(0.175), shade(0.53))
    } else {
        gradient(colour)
    };
    if look.colour == XrbColour::Hue && !look.style.is_classic() {
        return (no_brighter(top), no_brighter(bottom));
    }
    if look.colour != XrbColour::Monthly {
        return (top, bottom);
    }
    // Never quite black: the PS3's 2 am is, but LARPlayer's text has to stay on something.
    let light = 0.2 + 0.8 * daylight(now().1);
    let dim = |c: Rgba| Rgba { r: c.r * light, g: c.g * light, b: c.b * light, a: 1. };
    (dim(top), dim(bottom))
}

/// The PS3's blue at the foot of its gradient (#2d55e0), as relative luminance: as bright
/// as a background gets under the light text.
const BRIGHTEST: f32 = 0.125;

/// `c` darkened, if it must be, to `BRIGHTEST`'s luminance, its hue and saturation kept.
fn no_brighter(c: Rgba) -> Rgba {
    let linear = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    let luminance = 0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b);
    if luminance <= BRIGHTEST {
        return c;
    }
    let k = (BRIGHTEST / luminance).powf(1. / 2.4);
    Rgba { r: c.r * k, g: c.g * k, b: c.b * k, a: 1. }
}

/// The PS3's colour filter for each month, January to December (psdevwiki's XMB colours).
const MONTHS: [u32; 12] = [
    0xCBCBCB, 0xD8BF1A, 0x6DB217, 0xE17E9A, 0x178816, 0x9A61C8, 0x02CDC7, 0x0C76C0, 0xB444C0, 0xE5A708, 0x875B1E, 0xE3412A,
];

/// How bright the PS3 lights its background at each hour, 00 to 23 (psdevwiki's XMB
/// brightness): darkest at 2 am, brightest at 10 am.
const DAYLIGHT: [u8; 24] = [
    0x1e, 0x0f, 0x00, 0x1f, 0x3e, 0x5d, 0x7c, 0x9b, 0xba, 0xd9, 0xf8, 0xe1, 0xd2, 0xc3, 0xb4, 0xa5, 0x96, 0x87, 0x78, 0x69, 0x5a, 0x4b, 0x3c, 0x2d,
];

/// The brightness, 0..1, at `hour` (0 to 24, with the minutes as a fraction), eased from
/// one hour's value to the next rather than stepping on the hour.
fn daylight(hour: f32) -> f32 {
    let at = hour.rem_euclid(24.);
    let (i, t) = (at.floor() as usize, at.fract());
    let (a, b) = (DAYLIGHT[i] as f32, DAYLIGHT[(i + 1) % 24] as f32);
    (a + (b - a) * t) / 255.
}

/// The month (1 to 12) and hour (with minutes as a fraction) on this computer's clock, or
/// in UTC where its offset can't be read.
fn now() -> (u8, f32) {
    let t = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    (t.month() as u8, t.hour() as f32 + t.minute() as f32 / 60.)
}

/// particles.js's vertex shader: sparkle `seed` at `t` seconds, as its centre in clip
/// space, its diameter in logical pixels and its alpha. `ratio` is clamp(aspect, 1, 2) * 0.375.
/// `lift` shifts sparkles vertically to track the ribbon's Position slider.
fn sparkle(seed: [f32; 3], t: f32, ratio: f32, lift: f32) -> (f32, f32, f32, f32) {
    let [sx, sy, sz] = seed;
    let time = t * PARTICLE_FLOW_SPEED;
    // Bias horizontal density gently toward the right end while drifting across the full width.
    let u = fract(time * (sx - 0.5) / 15. + sy * 50.);
    let x = (1.0 - (1.0 - u).powf(1.55)) * 2.0 - 1.0;
    // Spread wider vertically around the ribbon centerline (matching PS3 XMB's loose aura).
    let spread = ratio * 1.42;
    let raw_y = (time * (sy + 1.5) / 4. + sx * 100.).sin() / ((6. - sx * 4. * sy) / spread);
    let y = (raw_y + lift).clamp(-0.98, 0.98);
    let a = (time * (sx + 0.5) * 12. + sy * 10.).sin();
    let b = (time * (sy + 1.5) * 6. + sx * 4.).sin();
    let op = mix(a, b, y * 0.5 + 0.5) * sx + sy;
    let alpha = op * op * (1. - fract(sx + time * 0.00285));
    (x, y, sz * PARTICLE_SIZE_VAR + PARTICLE_SIZE_BASE, alpha)
}

/// Scales a sparkle's logical diameter gently with viewport height while staying DPI-independent.
fn sparkle_size(d: f32, h: f32) -> f32 {
    d * (h / 900.0).sqrt().clamp(0.85, 1.35)
}

/// The gradient over `bounds`, at `strength` (1: opaque; less lets what's under show).
#[cfg_attr(target_os = "macos", allow(dead_code))]
#[allow(dead_code)]
pub fn paint_gradient(accent: Rgba, strength: f32, bounds: Bounds<Pixels>, window: &mut Window) {
    let (top, bottom) = gradient(accent);
    let (top, bottom) = (Rgba { a: strength, ..top }, Rgba { a: strength, ..bottom });
    window.paint_quad(fill(bounds, linear_gradient(180., linear_color_stop(top, 0.), linear_color_stop(bottom, 1.))));
}

/// The wave and its sparkles, over whatever is already painted.
/// The newest frame of the sheet, scaled to `bounds`, and the sparkles over it at the
/// frame's moment.
pub fn paint(shown: &mut Shown, bounds: Bounds<Pixels>, window: &mut Window) {
    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    if w < 1. || h < 1. {
        return;
    }
    let Some((t, look)) = shown.paint(bounds, window) else { return };
    for (x, y, d, alpha) in particles(t, look, w, h) {
        let c = point(bounds.origin.x + px((x + 1.) * 0.5 * w), bounds.origin.y + px((1. - y) * 0.5 * h));
        let dot = Bounds::new(point(c.x - px(d / 2.), c.y - px(d / 2.)), size(px(d), px(d)));
        window.paint_quad(fill(dot, Rgba { r: 1., g: 1., b: 1., a: alpha }).corner_radii(px(d / 2.)));
    }
}

/// The same clip-space centres, logical diameters and opacities for both renderers.
fn particles(t: f32, look: XrbLook, w: f32, h: f32) -> impl Iterator<Item = (f32, f32, f32, f32)> {
    let lift = (look.position - 0.5) * 0.8;
    let sparkles = look.sparkles.clamp(0., 1.);
    let ratio = (w / h).clamp(1., 2.) * 0.375;
    let mut rng = fastrand::Rng::with_seed(0x5053_33);
    // Up to twice the original's count; below the middle, fewer and fainter too.
    let count = (PARTICLES as f32 * 2. * sparkles).round() as usize;
    let fade = (sparkles * 2.).min(1.);
    (0..count).filter_map(move |_| {
        let seed = [rng.f32(), rng.f32(), rng.f32().powi(8) + 0.1];
        #[cfg(not(target_os = "macos"))]
        if look.style.is_classic() {
            let (x, y, d, alpha) = classic::sparkle(seed, rng.f32(), t, look);
            return Some((x, y, sparkle_size(d, h), alpha * fade));
        }
        let (x, y, d, alpha) = sparkle(seed, t, ratio, lift);
        // The point sprite's (1 - r^2)^2 falloff averages to a third of its peak.
        let alpha = (alpha * PARTICLE_OPACITY * fade / 3.).min(1.);
        (alpha >= 0.01).then(|| (x, y, sparkle_size(d, h), alpha))
    })
}


/// Texels of the wave's height field, for the GPU vertex path on macOS.
#[cfg(target_os = "macos")]
pub const HEIGHT_TEXELS: usize = TEX_W * TEX_H;

/// Mesh points across and down, for the GPU vertex path's grid.
#[cfg(target_os = "macos")]
pub const GRID_SIDE: usize = GRID;

/// Advances `wave`'s height field to `t` for `look` and returns the shader's parameters:
/// `[t, ripple, lift, strength, power]`. The GPU path computes the mesh and its shading
/// from this field and these, instead of uploading a vertex a mesh point.
#[cfg(target_os = "macos")]
pub fn prepare_frame(wave: &mut Wave, t: f32, look: XrbLook) -> [f32; 5] {
    let ripple = look.ripple * 2.;
    wave.update_texture(t, BAND_AMPLITUDE * (0.4 + 1.2 * look.height), ripple);
    let lift = (look.position - 0.5) * 0.8;
    let strength = 0.4 + 1.2 * look.intensity;
    let power = FRESNEL_POWER as f32 * 2f32.powf((0.5 - look.glow) * 1.4);
    [t, ripple, lift, strength, power]
}

/// The height field `prepare_frame` just wrote, row 0 at the top, 256 across.
#[cfg(target_os = "macos")]
pub fn heights(wave: &Wave) -> &[f32] {
    &wave.tex
}

/// The sparkles at `t`, as six clip-space vertices a sparkle for a Metal/D3D11 underlay: each
/// vertex is (x, y, alpha, u, v) with u, v in -1..1 across the sparkle's square, its disc
/// cut by the fragment shader. `w` and `h` are logical size.
#[cfg(any(windows, target_os = "macos"))]
pub fn sparkle_vertices(t: f32, look: XrbLook, w: f32, h: f32) -> Vec<f32> {
    if w < 1. || h < 1. {
        return Vec::new();
    }
    let dots = particles(t, look, w, h);
    let mut out = Vec::with_capacity(dots.size_hint().1.unwrap_or(0) * 6 * 5);
    for (x, y, d, alpha) in dots {
        // Give the soft point sprite room for its falloff around the core.
        let d = if look.style.is_classic() { d * (2. + 1.5 * alpha) } else { d };
        let (hx, hy) = (d / w, d / h);
        for (u, v) in [(-1., -1.), (1., -1.), (-1., 1.), (-1., 1.), (1., -1.), (1., 1.)] {
            out.extend_from_slice(&[x + u * hx, y + v * hy, alpha, u, v]);
        }
    }
    out
}

/// The sheet's settings from the look's sliders: (ripple, lift, band, strength, power).
fn sheet_settings(look: XrbLook) -> (f32, f32, f32, f32, f32) {
    // At 50%, every slider gives the settings above.
    let ripple = look.ripple * 2.;
    let lift = (look.position - 0.5) * 0.8;
    let band = BAND_AMPLITUDE * (0.4 + 1.2 * look.height);
    let strength = 0.4 + 1.2 * look.intensity;
    // More glow spreads the light from the folds' edges over more of the sheet.
    let power = FRESNEL_POWER as f32 * 2f32.powf((0.5 - look.glow) * 1.4);
    (ripple, lift, band, strength, power)
}

fn sheet(wave: &mut Wave, t: f32, look: XrbLook) -> (Vec<[f32; 3]>, Vec<f32>) {
    #[cfg(not(target_os = "macos"))]
    if look.style.is_classic() {
        return classic::sheet(t, look);
    }
    let (ripple, lift, band, strength, power) = sheet_settings(look);
    wave.update_texture(t, band, ripple);
    let mesh: Vec<[f32; 3]> = (0..GRID * GRID)
        .map(|i| {
            let (gx, gy) = (i % GRID, i / GRID);
            let a = |g: usize| g as f32 / (GRID - 1) as f32 * 2. - 1.;
            wave.vertex(a(gx), a(gy), t, ripple, lift)
        })
        .collect();
    let at = |gx: usize, gy: usize| mesh[gy * GRID + gx];
    let shades: Vec<f32> = (0..(GRID - 1) * (GRID - 1))
        .map(|i| {
            let (qx, qy) = (i % (GRID - 1), i / (GRID - 1));
            shade(at(qx, qy), at(qx + 1, qy), at(qx, qy + 1), at(qx + 1, qy + 1), strength, power)
        })
        .collect();
    // Each mesh point takes the mean shade of the patches around it, and the shade
    // runs smoothly between points both ways, so the glass shades evenly instead of in
    // strands, one per row of the mesh.
    let vertex_shades: Vec<f32> = (0..GRID * GRID)
        .map(|i| {
            let (gx, gy) = (i % GRID, i / GRID);
            let (xs, ys) = (gx.saturating_sub(1)..gx.min(GRID - 2) + 1, gy.saturating_sub(1)..gy.min(GRID - 2) + 1);
            let mut sum = 0.;
            let count = xs.len() * ys.len();
            for qy in ys {
                for qx in xs.clone() {
                    sum += shades[qy * (GRID - 1) + qx];
                }
            }
            sum / count as f32
        })
        .collect();

    (mesh, vertex_shades)
}

/// The CPU reference the native GPU paths are tested against.
#[cfg(test)]
pub(crate) fn cpu_sheet(wave: &mut Wave, t: f32, look: XrbLook, iw: usize, ih: usize) -> Option<(usize, image::RgbaImage)> {
    draw(wave, t, look, iw, ih)
}

#[cfg(any(test, not(target_os = "macos")))]
/// The sheet at `t` as an `iw` x `ih` image of white over transparent, cropped to the
/// rows it spans: the first of them, and the image.
fn draw(wave: &mut Wave, t: f32, look: XrbLook, iw: usize, ih: usize) -> Option<(usize, image::RgbaImage)> {
    let (mesh, vertex_shades) = sheet(wave, t, look);
    let at = |gx: usize, gy: usize| mesh[gy * GRID + gx];
    // Draw only the rows the sheet spans.
    let to_row = |y: f32| (1. - y) * 0.5 * ih as f32;
    let (lo, hi) = mesh.iter().fold((f32::MAX, f32::MIN), |(lo, hi), p| (lo.min(to_row(p[1])), hi.max(to_row(p[1]))));
    let first = (lo.floor().max(0.) as usize).min(ih);
    let rows = ((hi.ceil().max(0.) as usize + 1).min(ih)).saturating_sub(first);
    if rows == 0 || iw == 0 {
        return None;
    }
    let mut depth = vec![0f32; iw * rows];
    let mut column = vec![0f32; rows];
    let (mut ys, mut alphas) = ([0f32; GRID], [0f32; GRID]);
    for ix in 0..iw {
        // Where this column crosses each row of the mesh, and the shade there.
        let g = ((ix as f32 + 0.5) / iw as f32 * (GRID - 1) as f32).clamp(0., (GRID - 1) as f32 - 1e-4);
        let (gx, fx) = (g as usize, fract(g));
        for gy in 0..GRID {
            ys[gy] = to_row(mix(at(gx, gy)[1], at(gx + 1, gy)[1], fx)) - first as f32;
            alphas[gy] = mix(vertex_shades[gy * GRID + gx], vertex_shades[gy * GRID + gx + 1], fx);
        }
        column.fill(0.);
        for gy in 0..GRID - 1 {
            lay_band(&mut column, (ys[gy], alphas[gy]), (ys[gy + 1], alphas[gy + 1]));
        }
        for (r, c) in column.iter().enumerate() {
            depth[r * iw + ix] = *c;
        }
    }
    // White, with what the layers cover as alpha (in GPUI's BGRA order). A little
    // dither keeps the soft falloffs from banding in 8 bits.
    let mut pixels = image::RgbaImage::new(iw as u32, rows as u32);
    for (i, px_) in pixels.pixels_mut().enumerate() {
        let dither = (fract(((i * 7919) % 104729) as f32 * 0.618034) - 0.5) / 255.;
        let a = ((1. - (-depth[i]).exp()) + dither).clamp(0., 1.);
        *px_ = image::Rgba([255, 255, 255, (a * 255.).round() as u8]);
    }
    Some((first, pixels))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spline_passes_through_a_constant() {
        let cp = [0.3; CONTROL_POINTS];
        for i in 0..=20 {
            assert!((eval_spline(&cp, i as f32 / 20.) - 0.3).abs() < 1e-5);
        }
    }

    #[test]
    fn height_texture_is_a_band_that_moves() {
        let mut wave = Wave::default();
        wave.update_texture(10., BAND_AMPLITUDE, 1.);
        let before = wave.tex.clone();
        assert!(before.iter().all(|h| h.abs() < 0.3), "rows stay within the band amplitude");
        let spread = before.iter().cloned().fold(f32::MIN, f32::max) - before.iter().cloned().fold(f32::MAX, f32::min);
        assert!(spread > 0.1, "the rows fan out: {spread}");
        wave.update_texture(11., BAND_AMPLITUDE, 1.);
        assert_ne!(before, wave.tex);
    }

    #[test]
    fn mesh_sits_on_screen() {
        let mut wave = Wave::default();
        for t in [0., 37., 500.] {
            wave.update_texture(t, BAND_AMPLITUDE * 1.6, 2.);
            for (ax, ay) in [(-1., -1.), (0., 0.), (1., 1.), (0.5, -0.3)] {
                let [_, y, _] = wave.vertex(ax, ay, t, 2., 0.);
                assert!(y.abs() < 0.6, "{t} {ax} {ay}: {y}");
            }
        }
    }

    #[test]
    fn clear_face_on_brightest_edge_on() {
        let flat = shade([0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [1., 1., 0.], 1., 8.);
        let edge_on = shade([0., 0., 0.], [1., 0., 0.], [0., 0., 1.], [1., 0., 1.], 1., 8.);
        assert!(flat < 1e-6);
        assert!((edge_on - FRESNEL_SCALE * OPACITY * BRIGHTNESS).abs() < 1e-5);
    }

    #[test]
    fn bands_cover_pixels_by_how_much_they_overlap() {
        let opacity = |depth: f32| 1. - (-depth).exp();
        let mut column = vec![0.; 6];
        lay_band(&mut column, (3.5, 0.5), (1.0, 0.5));
        let got: Vec<f32> = column.iter().map(|d| opacity(*d)).collect();
        for (g, want) in got.iter().zip([0., 0.5, 0.5, 1. - 0.5f32.sqrt(), 0., 0.]) {
            assert!((g - want).abs() < 1e-5, "{got:?}");
        }
        // Two bands meeting inside a pixel make it exactly as opaque as one: no seam.
        let mut split = vec![0.; 1];
        lay_band(&mut split, (0., 0.3), (0.4, 0.3));
        lay_band(&mut split, (0.4, 0.3), (1., 0.3));
        assert!((opacity(split[0]) - 0.3).abs() < 1e-5);
        // Off the image does nothing.
        let mut column = vec![0.; 2];
        lay_band(&mut column, (-5., 0.5), (-1., 0.5));
        lay_band(&mut column, (3., 0.5), (9., 0.5));
        assert_eq!(column, [0., 0.]);
        // The opacity runs from one end to the other.
        let mut column = vec![0.; 4];
        lay_band(&mut column, (0., 0.), (4., 0.8));
        assert!((opacity(column[0]) - 0.1).abs() < 1e-5 && (opacity(column[3]) - 0.7).abs() < 1e-5);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn sparkle_vertices_are_quads() {
        let look = XrbLook::default();
        let v = sparkle_vertices(1., look, 1200., 760.);
        assert!(!v.is_empty() && v.len() % 30 == 0, "six vertices of five floats a sparkle");
        for quad in v.chunks_exact(30) {
            for vertex in quad.chunks_exact(5) {
                assert!(vertex[2] >= 0.01 && vertex[2] <= 1., "visible alpha");
                assert!(vertex[3].abs() == 1. && vertex[4].abs() == 1., "square corners");
            }
        }
        // Position slider shifts sparkles vertically.
        let high = sparkle_vertices(1., XrbLook { position: 0.8, ..look }, 1200., 760.);
        let mean_y = |verts: &[f32]| {
            let ys: Vec<f32> = verts.chunks_exact(5).map(|q| q[1]).collect();
            ys.iter().sum::<f32>() / ys.len() as f32
        };
        assert!(mean_y(&high) > mean_y(&v) + 0.15, "sparkles follow ribbon position");
        assert!(sparkle_vertices(1., XrbLook { sparkles: 0., ..look }, 1200., 760.).is_empty(), "no sparkles at zero");
    }

    #[test]
    fn sparkles_stay_in_view() {
        let mut rng = fastrand::Rng::with_seed(1);
        let mut right_count = 0usize;
        for _ in 0..500 {
            let seed = [rng.f32(), rng.f32(), rng.f32().powi(8) + 0.1];
            let (x, y, d, a) = sparkle(seed, rng.f32() * 1000., 0.75, 0.0);
            let min_d = PARTICLE_SIZE_BASE + 0.1 * PARTICLE_SIZE_VAR - 1e-4;
            let max_d = PARTICLE_SIZE_BASE + 1.1 * PARTICLE_SIZE_VAR + 1e-4;
            assert!(x.abs() <= 1. && y.abs() <= 0.98 && (min_d..=max_d).contains(&d) && a >= 0.);
            if x > 0. {
                right_count += 1;
            }
        }
        assert!(right_count > 260, "sparkles should bunch more toward the right end: {right_count}/500");
    }

    /// Renders frames over the gradient to PNGs in `LARPLAYER_XRB_FRAMES`, and times
    /// them: `cargo test --release xrb_frames -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn xrb_frames() {
        let dir = std::path::PathBuf::from(std::env::var("LARPLAYER_XRB_FRAMES").expect("set LARPLAYER_XRB_FRAMES"));
        let (w, h) = (1280usize, 720usize);
        let (top, bottom) = gradient(Hsla { h: 0.63, s: 0.7, l: 0.75, a: 1. }.to_rgb());
        let mut wave = Wave::default();
        let look = XrbLook::default();
        let (iw, ih) = (w, h);
        let start = std::time::Instant::now();
        let mut frames = 0;
        for i in 0..600 {
            let t = 20. + i as f32 / 60.;
            let drawn = draw(&mut wave, t, look, iw, ih);
            frames += 1;
            if i % 150 != 0 {
                continue;
            }
            let (first, sheet) = drawn.unwrap();
            let out = image::RgbImage::from_fn(w as u32, h as u32, |x, y| {
                let g = y as f32 / h as f32;
                // linkev's own gradient, with the colour its controls were tuned on, to
                // compare against it like for like.
                let _ = (top, bottom);
                let c = [14. / 255., 161. / 255., 179. / 255.];
                let (lo, hi) = ([c[0] * 0.11, c[1] * 0.11, c[2] * 0.11 * 1.2], c.map(|v| v * 0.62));
                let g = g * g * (3. - 2. * g);
                let bg = [mix(lo[0], hi[0], g), mix(lo[1], hi[1], g), mix(lo[2], hi[2], g)];
                let row = y as i64 - first as i64;
                let a = if (0..sheet.height() as i64).contains(&row) { sheet.get_pixel(x, row as u32)[3] as f32 / 255. } else { 0. };
                image::Rgb(bg.map(|c| ((c * (1. - a) + a) * 255.) as u8))
            });
            out.save(dir.join(format!("xrb-{i:03}.png"))).unwrap();
        }
        eprintln!("{:.2} ms a frame", start.elapsed().as_secs_f64() * 1000. / frames as f64);
    }

    #[test]
    fn the_months_and_hours() {
        assert_eq!(Hsla::from(gpui::rgb(MONTHS[0])).s, 0., "January is silver");
        assert_eq!(daylight(2.), 0., "darkest at 2 am");
        // The user's green comes down to about the PS3 blue's brightness; its blue stays.
        let green = no_brighter(Hsla { h: 0.33, s: 0.75, l: 0.45, a: 1. }.to_rgb());
        assert!(green.g < 0.5 && green.g > 0.35 && green.r < green.g * 0.2, "{green:?}");
        let blue = gpui::rgb(0x2d55e0);
        assert_eq!(no_brighter(blue), blue);
        assert!((daylight(10.) - 0xf8 as f32 / 255.).abs() < 1e-6, "brightest at 10 am");
        assert!((daylight(2.5) - 0x1f as f32 / 510.).abs() < 1e-6, "halfway to 3 am");
        assert!((daylight(23.5) - (0x2d + 0x1e) as f32 / 510.).abs() < 1e-6, "on round midnight");
    }

    #[test]
    fn every_slider_at_the_middle_is_the_original() {
        let look = XrbLook::default();
        assert_eq!(pace(look), 1.);
        let (mut a, mut b) = (Wave::default(), Wave::default());
        let (one, two) = (draw(&mut a, 30., look, 320, 180).unwrap(), draw(&mut b, 30., look, 320, 180).unwrap());
        assert_eq!(one.1.as_raw(), two.1.as_raw(), "the same frame from the same settings");
        // Raised, the sheet starts higher up the image.
        let up = draw(&mut Wave::default(), 30., XrbLook { position: 0.9, ..look }, 320, 180).unwrap();
        assert!(up.0 < one.0, "{} vs {}", up.0, one.0);
        // A hue of the user's colours the gradient whatever the album.
        let own = XrbLook { colour: XrbColour::Hue, hue: 0.3, ..look };
        assert!((Hsla::from(accent(own, Hsla { h: 0.9, s: 0.8, l: 0.5, a: 1. }.to_rgb())).h - 0.3).abs() < 0.01);
    }

    #[test]
    fn gradient_takes_the_album_hue_and_grey_stays_grey() {
        let (top, bottom) = gradient(Hsla { h: 0.63, s: 0.8, l: 0.75, a: 1. }.to_rgb());
        assert!(top.b > top.g && top.g > top.r && Hsla::from(top).s > 0.6, "vivid blue");
        assert!(Hsla::from(bottom).l > Hsla::from(top).l + 0.1, "lighter towards the bottom");
        let (top, _) = gradient(Rgba { r: 0.95, g: 0.95, b: 0.95, a: 1. });
        assert!(Hsla::from(top).s < 0.01);
    }
}


#[cfg(not(target_os = "macos"))]
mod classic;
#[cfg(windows)]
pub mod native;
