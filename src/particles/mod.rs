//! 120k GPU particle visualizer backdrop.

#[cfg(windows)]
pub mod native;

use crate::audio_tap::{Analyzer, AudioTap};
use crate::config::{ParticleShape, ParticlesLook};
use std::time::Instant;

pub const MAX_PARTICLES: u32 = 120_000;
pub const MIN_PARTICLES: u32 = 30_000;
pub const MAX_BURSTS: usize = 8;

const MORPH_SECONDS: f32 = 1.6;

/// Per-frame uniforms passed to the GPU particle shader.
#[derive(Clone, Copy)]
pub struct FrameUniforms {
    pub time: f32,
    pub real: f32,
    pub shape: f32,
    pub shape_prev: f32,
    pub shape_from2: f32,
    pub from_mix: f32,
    pub morph: f32,
    pub hue: f32,
    pub sat: f32,
    pub flow: f32,
    pub size: f32,
    pub aspect: f32,
    pub scale: f32,
    pub pixel_ratio: f32,
    pub center: [f32; 2],
    pub mouse: [f32; 2],
    pub mouse_vel: [f32; 2],
    pub mouse_on: f32,
    pub bass: f32,
    pub mid: f32,
    pub treble: f32,
    pub light_mode: bool,
    pub count: u32,
    pub bursts: [[f32; 4]; MAX_BURSTS],
}

#[derive(Clone, Copy)]
struct Burst {
    x: f32,
    y: f32,
    at: f32,
}

/// CPU-side simulation state: morph history, pointer velocity, shockwave bursts, and FFT bands.
pub struct State {
    shape: ParticleShape,
    shape_prev: ParticleShape,
    shape_from2: ParticleShape,
    from_mix: f32,
    morph_start: f32,
    flow_time: f32,
    start: Instant,
    last_tick: Instant,
    mouse_x: f32,
    mouse_y: f32,
    mouse_vx: f32,
    mouse_vy: f32,
    mouse_on: f32,
    hovering: bool,
    last_mouse: Option<(f32, f32)>,
    colour: Option<(f32, f32)>,
    bursts: [Burst; MAX_BURSTS],
    burst_next: usize,
    analyzer: Analyzer,
}

impl Default for State {
    fn default() -> Self {
        Self::new(ParticleShape::Galaxy)
    }
}

impl State {
    pub fn new(shape: ParticleShape) -> Self {
        let now = Instant::now();
        Self {
            shape,
            shape_prev: shape,
            shape_from2: shape,
            from_mix: 1.0,
            morph_start: -10.0,
            flow_time: 0.0,
            start: now,
            last_tick: now,
            mouse_x: 0.0,
            mouse_y: 0.0,
            mouse_vx: 0.0,
            mouse_vy: 0.0,
            mouse_on: 0.0,
            hovering: false,
            last_mouse: None,
            colour: None,
            bursts: [Burst {
                x: 0.0,
                y: 0.0,
                at: -100.0,
            }; MAX_BURSTS],
            burst_next: 0,
            analyzer: Analyzer::new(),
        }
    }

    pub fn set_shape(&mut self, next: ParticleShape) {
        if next == self.shape {
            return;
        }
        let now = self.start.elapsed().as_secs_f32();
        let t = ((now - self.morph_start) / MORPH_SECONDS).clamp(0.0, 1.0);
        let e = t * t * (3.0 - 2.0 * t);
        if e < 1.0 {
            if self.from_mix < 0.5 {
                self.shape_prev = self.shape_from2;
            }
            self.shape_from2 = self.shape_prev;
            self.from_mix = e;
        } else {
            self.from_mix = 1.0;
        }
        self.shape_prev = self.shape;
        self.shape = next;
        self.morph_start = now;
    }

    fn layout(viewport: (f32, f32)) -> (f32, f32, [f32; 2]) {
        let w = viewport.0.max(1.0);
        let h = viewport.1.max(1.0);
        let aspect = w / h;
        let scale = (aspect * 0.50).min(0.66);
        (aspect, scale, [0.0, 0.0])
    }

    fn to_world(pos: (f32, f32), viewport: (f32, f32)) -> (f32, f32) {
        let (aspect, scale, center) = Self::layout(viewport);
        let nx = (pos.0 / viewport.0.max(1.0)) * 2.0 - 1.0;
        let ny = -((pos.1 / viewport.1.max(1.0)) * 2.0 - 1.0);
        ((nx - center[0]) * aspect / scale, (ny - center[1]) / scale)
    }

    pub fn pointer_move(&mut self, pos: (f32, f32), viewport: (f32, f32)) {
        let (wx, wy) = Self::to_world(pos, viewport);
        if let Some((lx, ly)) = self.last_mouse {
            self.mouse_vx = ((wx - lx) * 6.0).clamp(-3.0, 3.0);
            self.mouse_vy = ((wy - ly) * 6.0).clamp(-3.0, 3.0);
        }
        self.last_mouse = Some((wx, wy));
        self.mouse_x = wx;
        self.mouse_y = wy;
        self.hovering = true;
    }

    pub fn pointer_leave(&mut self) {
        self.hovering = false;
        self.last_mouse = None;
    }

    pub fn burst(&mut self, pos: (f32, f32), viewport: (f32, f32)) {
        let (wx, wy) = Self::to_world(pos, viewport);
        let now = self.start.elapsed().as_secs_f32();
        self.bursts[self.burst_next] = Burst {
            x: wx,
            y: wy,
            at: now,
        };
        self.burst_next = (self.burst_next + 1) % MAX_BURSTS;
        self.mouse_x = wx;
        self.mouse_y = wy;
        self.hovering = true;
    }

    pub fn step(
        &mut self,
        look: ParticlesLook,
        (target_hue, target_sat): (f32, f32),
        light_mode: bool,
        tap: Option<&AudioTap>,
        moving: bool,
        viewport: (f32, f32),
        scale_factor: f32,
    ) -> FrameUniforms {
        self.set_shape(look.shape);
        let now_inst = Instant::now();
        let dt = now_inst.duration_since(self.last_tick).as_secs_f32().clamp(0.001, 0.05);
        self.last_tick = now_inst;
        let real = self.start.elapsed().as_secs_f32();

        let (h, s) = self.colour.get_or_insert((target_hue, target_sat));
        let ck = 1.0 - (-dt / 0.4).exp();
        *h = (*h + ((target_hue - *h + 0.5).rem_euclid(1.0) - 0.5) * ck).rem_euclid(1.0);
        *s += (target_sat - *s) * ck;

        if moving {
            self.flow_time += dt * (0.25 + look.flow * 1.9);
            self.analyzer.update(tap, dt, real);
            let decay = 0.88f32.powf(dt * 60.0);
            self.mouse_vx *= decay;
            self.mouse_vy *= decay;
        }
        let target_on = if self.hovering { 1.0 } else { 0.0 };
        let mouse_k = 1.0 - (-dt / if self.hovering { 0.08 } else { 0.22 }).exp();
        self.mouse_on += (target_on - self.mouse_on) * mouse_k;

        let (aspect, scale, center) = Self::layout(viewport);
        let size_mul = 0.4 + look.size.clamp(0.0, 1.0) * 2.6;
        let size = size_mul * 2.1 * (viewport.1 / 850.0).clamp(0.7, 1.4);
        let morph = ((real - self.morph_start) / MORPH_SECONDS).clamp(0.0, 1.0);
        let mut bursts = [[0.0f32; 4]; MAX_BURSTS];
        for (i, b) in self.bursts.iter().enumerate() {
            bursts[i] = [b.x, b.y, (real - b.at).min(10.0), 0.0];
        }

        let density_count = (MAX_PARTICLES as f32 * (scale * viewport.1 / (0.72 * 900.0)).powi(2))
            .clamp(MIN_PARTICLES as f32, MAX_PARTICLES as f32) as u32;
        let count = if look.high_count {
            density_count
        } else {
            (density_count / 2).max(MIN_PARTICLES)
        };

        FrameUniforms {
            time: self.flow_time,
            real,
            shape: self.shape.as_u32() as f32,
            shape_prev: self.shape_prev.as_u32() as f32,
            shape_from2: self.shape_from2.as_u32() as f32,
            from_mix: self.from_mix,
            morph,
            hue: *h,
            sat: s.clamp(0.0, 1.0),
            flow: look.flow.clamp(0.0, 1.0),
            size,
            aspect,
            scale,
            pixel_ratio: scale_factor.clamp(1.0, 2.0),
            center,
            mouse: [self.mouse_x, self.mouse_y],
            mouse_vel: [self.mouse_vx, self.mouse_vy],
            mouse_on: self.mouse_on,
            bass: self.analyzer.bass,
            mid: self.analyzer.mid,
            treble: self.analyzer.treble,
            light_mode,
            count,
            bursts,
        }
    }
}
