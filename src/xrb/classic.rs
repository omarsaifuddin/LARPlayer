//! Each vertical section projects a depth coordinate v (-1..1) into clip-space Y.
//! The same projection guides the denser part of the sparkle cloud.

use super::{GRID, XrbLook};

struct Section {
    center: f32,
    scale: f32,
    twist: f32,
    roll: f32,
    ripple: f32,
}

impl Section {
    fn new(u: f32, t: f32, look: XrbLook) -> Self {
        let phase = 0.095 * t;
        let bend = 0.56 + 0.75 * phase.sin();
        let height = 0.58 + 0.7 * look.height;
        let swell = (3.85 * u - bend).cos();
        let width = 1. + 0.14 * (5. * u - phase).sin();
        Self {
            center: -0.16 + (look.position - 0.5) * 0.8 - 2. * height * 0.082 * swell,
            scale: -2. * height * width,
            twist: 4.3 * u + 1.2 * (phase * 1.3 - 2. * u).sin() + phase * 1.7,
            roll: 5. * u - phase * 1.2,
            ripple: 0.028 * look.ripple,
        }
    }

    /// Height and local slope. The slope determines where a fold reflects light.
    fn project(&self, v: f32) -> (f32, f32) {
        let (s1, c1) = (5.8 * v + self.twist).sin_cos();
        let (s2, c2) = (10. * v - self.roll).sin_cos();
        let fold = 0.045 * v + 0.043 * s1 + self.ripple * s2;
        let slope = 0.045 + 0.043 * 5.8 * c1 + self.ripple * 10. * c2;
        (self.center + self.scale * fold, slope)
    }
}

pub(super) fn sheet(t: f32, look: XrbLook) -> (Vec<[f32; 3]>, Vec<f32>) {
    let mut mesh = vec![[0.; 3]; GRID * GRID];
    let mut alpha = vec![0.; GRID * GRID];
    let strength = 0.4 + 1.2 * look.intensity;
    let rim_width = 0.022 + 0.050 * look.glow;
    for col in 0..GRID {
        let u = col as f32 / (GRID - 1) as f32;
        let section = Section::new(u, t, look);
        let highlight = (section.roll * 0.8 + 0.7).sin();
        for row in 0..GRID {
            let v = 2. * row as f32 / (GRID - 1) as f32 - 1.;
            let (y, slope) = section.project(v);
            let i = row * GRID + col;
            mesh[i] = [2. * u - 1., y, v];

            // Nearly clear face-on. Catch light sharply near grazing angles, and
            // move the strongest reflection across the folds as they turn.
            let rim = 1. / (1. + (slope / rim_width).powi(2));
            let glint = 1. / (1. + (2.6 * (v - highlight)).powi(2));
            let sheen = 1. / (1. + ((slope - 0.105) / 0.038).powi(2));
            // The exposed edges pick up a crisp thin reflection as they turn.
            let edge = v.powi(36) * (0.5 + 0.5 * v * highlight);
            let light =
                0.011 + (0.095 + 0.36 * glint) * rim + (0.055 + 0.19 * glint) * sheen + 0.30 * edge;
            alpha[i] = strength * light;
        }
    }
    (mesh, alpha)
}

pub(super) fn sparkle(
    [x, y, z]: [f32; 3],
    scatter: f32,
    t: f32,
    look: XrbLook,
) -> (f32, f32, f32, f32) {
    use std::f32::consts::TAU;

    let travel = super::fract(x + t * (0.002 + 0.003 * y));
    let drift = (x * 85. + t * (0.12 + 0.08 * y)).sin();
    // A fixed fraction roams the whole window, independent of the wave sliders.
    const AMBIENT: f32 = 0.18;
    let (u, height) = if scatter < AMBIENT {
        (travel, 0.94 * (2. * y - 1.) + 0.06 * drift)
    } else {
        // Slow the flow at both ends without ever pinning a point to an edge.
        let u = travel - 0.77 * (TAU * travel).sin() / TAU;
        let section = Section::new(u, t, look);
        let (fold, _) = section.project(2. * y - 1.);
        // Many specks hover close to the folds, with a soft tail above and below.
        let offset = 2. * (scatter - AMBIENT) / (1. - AMBIENT) - 1.;
        let height = super::mix(section.center, fold, 0.8) + 0.32 * offset.powi(3) + 0.045 * drift;
        (u, height)
    };
    let twinkle = (x * 93. + t * (1. + y)).sin() * 0.5 + 0.5;
    let size = 1.2 + 1.45 * z;
    let alpha = 0.045 + (0.11 + 0.65 * z.powi(3)) * twinkle.powi(3);
    (u * 2. - 1., height, size, alpha)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::XrbStyle;
    use crate::xrb::{Wave, draw, particles};

    #[test]
    fn folds_stay_connected_and_translucent() {
        let mut wave = Wave::default();
        let look = XrbLook {
            style: XrbStyle::Classic,
            ..Default::default()
        };
        for t in [0., 7., 15., 26., 43., 60.] {
            let (top, frame) = draw(&mut wave, t, look, 320, 180).unwrap();
            assert!(top > 50 && top + (frame.height() as usize) < 160);
            for x in 0..frame.width() {
                // Each column, even at the window edges, crosses a filled sheet.
                let mut rows = (0..frame.height()).filter(|&y| frame.get_pixel(x, y)[3] > 2);
                let first = rows.next().expect("empty column");
                let last = rows.next_back().expect("thin strand");
                assert!(last - first >= 10);
                for y in first..=last {
                    let alpha = frame.get_pixel(x, y)[3];
                    assert!((3..180).contains(&alpha), "t={t}, ({x}, {y}) alpha={alpha}");
                }
            }
        }
    }

    #[test]
    fn sparkles_gather_at_both_ends_and_spread_beyond_the_sheet() {
        let mut wave = Wave::default();
        for (t, height, ripple) in [(0., 0.6, 0.5), (14., 1., 1.), (37., 0., 0.)] {
            let look = XrbLook {
                style: XrbStyle::Classic,
                position: 0.68,
                sparkles: 1.,
                height,
                ripple,
                ..Default::default()
            };
            let (first, image) = draw(&mut wave, t, look, 1200, 760).unwrap();
            let (mut left, mut right, mut middle) = (0, 0, 0);
            let (mut on_sheet, mut above, mut below) = (0, 0, 0);
            for (x, y, _, _) in particles(t, look, 1200., 760.) {
                let col = ((1. + x) * 600.) as u32;
                let row = ((1. - y) * 380.) as i32 - first as i32;
                if image
                    .get_pixel_checked(col, row as u32)
                    .is_some_and(|p| p[3] > 0)
                {
                    on_sheet += 1;
                    // Compare equal-width regions at the ends and the centre.
                    left += usize::from(x < -0.7);
                    right += usize::from(x > 0.7);
                    middle += usize::from(x.abs() < 0.15);
                }
                above += usize::from(y > 0.65);
                below += usize::from(y < -0.65);
            }
            assert!(
                left > middle * 2 && right > middle * 2,
                "{left} {middle} {right}"
            );
            assert!(above > 5 && below > 5);
            assert!((200..560).contains(&on_sheet), "on sheet: {on_sheet}");
        }
    }

    #[test]
    fn sheet_moves_and_dust_follows_position() {
        let look = XrbLook {
            style: XrbStyle::Classic,
            ..Default::default()
        };
        let up = XrbLook {
            position: 0.75,
            ..look
        };
        let (mesh, alpha) = sheet(0., look);
        assert_ne!(mesh, sheet(1., look).0);
        let (raised, raised_alpha) = sheet(0., up);
        assert_eq!(alpha, raised_alpha);
        assert!((raised[0][1] - mesh[0][1] - 0.2).abs() < 1e-5);
        let dust = |look| particles(0., look, 1280., 720.).map(|p| p.1);
        let mut moved = 0;
        for (y, raised) in dust(look).zip(dust(up)) {
            if y != raised {
                assert!((raised - y - 0.2).abs() < 1e-5);
                moved += 1;
            }
        }
        assert!((crate::xrb::PARTICLES / 2..crate::xrb::PARTICLES).contains(&moved));
    }
}
