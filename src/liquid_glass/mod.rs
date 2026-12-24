//! LiquidGlass (github.com/ybouane/liquidglass, MIT) run for real: its own WebGL shaders
//! (`shaders.rs`, copied unchanged) as a gpui-webgl effect, drawn on GPUI's own device in its
//! frame (Direct3D 11, wgpu or Metal), the passes its `GlassRenderer.ts` runs.
//!
//! Per panel, as the library does: the scene behind it (padded by `SHADOW_PAD` all round)
//! is drawn through its blit shader, a draw per picture (whose scale and offset place the
//! panel on the picture behind), with the glass drawn before it over that; blurred if
//! `blur_amount` asks; and the glass shader draws the panel into a cleared canvas, blending
//! as WebGL's `blendFunc(SRC_ALPHA, ONE_MINUS_SRC_ALPHA)` does. What a canvas holds is what
//! the library's does: colours not premultiplied (`premultipliedAlpha: false`).
//!
//! Textures keep WebGL's rows (bottom first) between passes, as the flipped blit writes them
//! and the pictures are uploaded (`UNPACK_FLIP_Y`); the panel is drawn the right way up, as
//! GPUI shows it.

#[cfg(target_os = "windows")]
pub mod d3d11;
pub mod shaders;
pub mod translate;

use std::{collections::HashMap, sync::Arc};

use anyhow::Result;
use gpui_webgl::{Blend, Draw, Effect, Image, Input, Pass, Program, Snapshot, Stream, Surface};

/// LiquidGlass's per-panel settings (`GlassConfig` in its `defaults.ts`), in its units:
/// lengths in CSS pixels.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub blur_amount: f32,
    pub refraction: f32,
    pub chrom_aberration: f32,
    pub edge_highlight: f32,
    pub specular: f32,
    pub fresnel: f32,
    pub distortion: f32,
    pub corner_radius: f32,
    pub z_radius: f32,
    pub opacity: f32,
    pub saturation: f32,
    pub tint_strength: f32,
    pub brightness: f32,
    pub shadow_opacity: f32,
    pub shadow_spread: f32,
    pub shadow_offset_y: f32,
    pub bevel_mode: f32,
}

/// Its `DEFAULTS`.
pub const DEFAULTS: Config = Config {
    blur_amount: 0.00,
    refraction: 0.69,
    chrom_aberration: 0.05,
    edge_highlight: 0.05,
    specular: 0.00,
    fresnel: 1.00,
    distortion: 0.00,
    corner_radius: 65.,
    z_radius: 40.,
    opacity: 1.00,
    saturation: 0.00,
    tint_strength: 0.00,
    brightness: 0.00,
    shadow_opacity: 0.30,
    shadow_spread: 10.,
    shadow_offset_y: 1.,
    bevel_mode: 0.,
};

/// Its `BLUR_ITERATIONS`.
pub(crate) const BLUR_ITERATIONS: u32 = 6;
/// Its `SHADOW_PAD`: extra room round each panel for the drop shadow, CSS pixels.
pub const SHADOW_PAD: f32 = 20.;
/// A picture behind a panel (BGRA, top row first), whose pixel at logical point p is
/// p × `scale` − `offset`, over the whole panel or only inside `clip` (logical x0, y0, x1, y1),
/// at `opacity`. Uploaded once for every panel that shows it, while it lives.
#[derive(Clone, Debug)]
pub struct Layer {
    pub picture: Arc<image::RgbaImage>,
    pub scale: f32,
    pub offset: (f32, f32),
    pub clip: Option<[f32; 4]>,
    /// How much of it shows over the layers under it, 0..1 (a wallpaper fading in).
    pub opacity: f32,
}

/// One glass panel to draw: the library's element. `origin` is the top left of its canvas,
/// the panel and its shadow padding, in logical pixels, `side` device pixels across;
/// `size` the panel itself in CSS (logical) pixels. Behind it lie `layers`, first to last
/// (the first covering the whole canvas), and any earlier panel of the same `group`, as
/// the library composes what's painted before a glass element.
#[derive(Clone, Debug)]
pub struct Panel {
    pub layers: Vec<Layer>,
    pub group: u32,
    pub origin: (f32, f32),
    pub side: i32,
    pub size: (f32, f32),
    pub dpr: f32,
    pub config: Config,
}

impl Panel {
    /// Where layer `l` lands in the canvas, device pixels from its top left (x, y, w, h),
    /// if anywhere.
    pub fn rect(&self, l: &Layer) -> Option<[f32; 4]> {
        let n = self.side as f32;
        let [x0, y0, x1, y1] = match l.clip {
            Some([a, b, c, d]) => [a - self.origin.0, b - self.origin.1, c - self.origin.0, d - self.origin.1]
                .map(|v| (v * self.dpr).round().clamp(0., n)),
            None => [0., 0., n, n],
        };
        (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
    }

    /// The library's blit shader's `u_scale` and `u_offset` drawing layer `l`'s picture,
    /// `w` x `h` pixels, onto `rect` of the canvas. The picture is uploaded bottom row first.
    pub fn blit(&self, l: &Layer, rect: [f32; 4], w: f32, h: f32) -> ([f32; 2], [f32; 2]) {
        let [x, y, rw, rh] = rect;
        let (sw, sh) = (rw * l.scale / self.dpr, rh * l.scale / self.dpr);
        let ox = (self.origin.0 + x / self.dpr) * l.scale - l.offset.0;
        let oy = (self.origin.1 + y / self.dpr) * l.scale - l.offset.1;
        ([sw / w, sh / h], [ox / w, 1. - (oy + sh) / h])
    }
}

/// The glass: the library's passes as two effects, without and with its blur, and a canvas
/// for each panel a batch draws.
pub struct Glass {
    plain: Arc<Effect>,
    blurred: Arc<Effect>,
    /// Canvases by batch (`pool`), place in it, and blur: each panel of a frame its own.
    surfaces: HashMap<(u8, usize, bool), Surface>,
}

/// The device pixels from `p`'s canvas to `q`'s, and whether they're of a group and overlap.
fn offset(q: &Panel, p: &Panel) -> (i32, i32, bool) {
    let dx = ((q.origin.0 - p.origin.0) * p.dpr).round() as i32;
    let dy = ((q.origin.1 - p.origin.1) * p.dpr).round() as i32;
    let n = p.side;
    (dx, dy, q.group == p.group && dx < n && dy < n && dx + q.side > 0 && dy + q.side > 0)
}

impl Glass {
    pub fn new() -> Result<Self> {
        let blit = Arc::new(Program::glsl_flipped(shaders::VS_QUAD, shaders::FS_BLIT, true)?);
        let blur = Arc::new(Program::glsl_flipped(shaders::VS_QUAD, shaders::FS_BLUR, true)?);
        let glass = Arc::new(Program::glsl(shaders::VS_GLASS, shaders::FS_GLASS)?);
        // Every draw of the scene names its own picture.
        let scene = Pass::new(blit).input("u_tex", Input::image("picture"));
        let panel = |blurred: &str| {
            Pass::new(glass.clone())
                .geometry(vec![Stream { widths: vec![2], data: vec![-0.5, -0.5, 0.5, -0.5, -0.5, 0.5, 0.5, 0.5], per_instance: false }])
                .input("u_bgTex", Input::pass("scene"))
                .input("u_blurTex", Input::pass(blurred))
                .blend(Blend::SrcAlpha)
        };
        let plain = Effect::new().pass("scene", scene.clone()).pass("glass", panel("scene")).build()?;
        let mut with_blur = Effect::new().pass("scene", scene);
        let mut last = "scene".to_string();
        for k in 0..BLUR_ITERATIONS {
            for axis in ["x", "y"] {
                let name = format!("blur_{axis}{k}");
                with_blur = with_blur.pass(&name, Pass::new(blur.clone()).input("u_tex", Input::pass(&last)));
                last = name;
            }
        }
        let blurred = with_blur.pass("glass", panel(&last)).build()?;
        plain.prewarm();
        blurred.prewarm();
        Ok(Self { plain, blurred, surfaces: HashMap::new() })
    }

    /// Each panel's frame, drawn as the library would over what lies behind it, to paint:
    /// its canvas with a clear texel round it (`None` with nothing behind it). A panel shows
    /// the earlier glass of its group drawn into it when that glass is painted first.
    pub fn frames(&mut self, panels: &[Panel], pool: u8) -> Result<Vec<Option<Arc<Snapshot>>>> {
        (0..panels.len()).map(|i| self.frame(panels, i, pool)).collect()
    }

    fn frame(&mut self, panels: &[Panel], i: usize, pool: u8) -> Result<Option<Arc<Snapshot>>> {
        let p = &panels[i];
        if p.layers.is_empty() {
            return Ok(None);
        }
        let (c, dpr) = (&p.config, p.dpr);
        let blurred = c.blur_amount > 0.;
        let effect = if blurred { self.blurred.clone() } else { self.plain.clone() };
        // The canvas: the panel and its padding, and a clear texel round that, as an image
        // would have.
        let canvas = Panel { origin: (p.origin.0 - 1. / dpr, p.origin.1 - 1. / dpr), side: p.side + 2, ..p.clone() };
        let side = canvas.side as f32;
        let picture = |l: &Layer| Image::bgra(l.picture.clone(), 0).flip_y();
        let earlier: Vec<(usize, i32, i32)> = (0..i)
            .filter_map(|j| match offset(&panels[j], p) {
                (dx, dy, true) => Some((j, dx, dy)),
                _ => None,
            })
            .collect();
        let mut frame = effect.frame();
        // With one picture behind it and no earlier glass over that, the glass reads the
        // picture itself: the panel placed on it as the library places one on its page
        // (u_center in the page, u_res the page), the viewport shifted so the panel lands in
        // its canvas. No scene to draw first.
        let direct = match p.layers.as_slice() {
            [l] if l.clip.is_none() && earlier.is_empty() && !blurred => Some(l),
            _ => None,
        };
        let (center, res, viewport) = match direct {
            Some(l) => {
                let (w, h) = (l.picture.width() as f32, l.picture.height() as f32);
                // The picture's top left in logical pixels; the canvas's in the page's.
                let at = (-l.offset.0 / l.scale, -l.offset.1 / l.scale);
                let (x, y) = ((canvas.origin.0 - at.0) * dpr, (canvas.origin.1 - at.1) * dpr);
                let res = [w / l.scale * dpr, h / l.scale * dpr];
                frame = frame.draws("scene", [])?;
                ([x + side / 2., y + side / 2.], res, Some([-x, -y, res[0], res[1]]))
            }
            None => {
                // Each picture through the blit shader, its u_scale and u_offset placing the
                // canvas on it, later ones over earlier ones (in WebGL's rows, so viewports
                // count from the bottom).
                let mut draws = Vec::new();
                for (li, l) in p.layers.iter().enumerate() {
                    let Some(rect) = canvas.rect(l) else { continue };
                    let (scale, offset) = canvas.blit(l, rect, l.picture.width() as f32, l.picture.height() as f32);
                    let [x, y, w, h] = rect;
                    let draw = Draw::new()
                        .viewport([x, side - (y + h), w, h])
                        .values(&[("u_scale", &scale), ("u_offset", &offset)])
                        .image("u_tex", picture(l));
                    draws.push(match () {
                        _ if l.opacity < 1. => draw.blend(Blend::Constant).constant(l.opacity),
                        _ if li > 0 => draw.blend(Blend::Alpha),
                        _ => draw,
                    });
                }
                // Earlier glass of its group over it: its canvas, turned to WebGL's rows.
                for &(j, dx, dy) in &earlier {
                    let q = &panels[j];
                    let Some(surface) = self.surfaces.get(&(pool, j, q.config.blur_amount > 0.)) else { continue };
                    let m = (q.side + 2) as f32;
                    draws.push(
                        Draw::new()
                            .viewport([dx as f32, side - (dy as f32 + m), m, m])
                            .values(&[("u_scale", &[1., -1.]), ("u_offset", &[0., 1.])])
                            .image("u_tex", Image::surface(surface))
                            .blend(Blend::Alpha),
                    );
                }
                frame = frame.draws("scene", draws)?;
                if blurred {
                    let spread = c.blur_amount * 2.5 / side;
                    for k in 0..BLUR_ITERATIONS {
                        frame = frame.draws(&format!("blur_x{k}"), [Draw::new().values(&[("u_dir", &[spread, 0.])])])?;
                        frame = frame.draws(&format!("blur_y{k}"), [Draw::new().values(&[("u_dir", &[0., spread])])])?;
                    }
                }
                ([side / 2.; 2], [side; 2], None)
            }
        };
        // renderGlassPanel, into its canvas (cleared).
        let size = [p.size.0 * dpr, p.size.1 * dpr];
        let mut glass = Draw::new().values(&[
            ("u_center", &center),
            ("u_size", &size),
            ("u_res", &res),
            ("u_pad", &[SHADOW_PAD * dpr]),
            ("u_radius", &[c.corner_radius * dpr]),
            ("u_refract", &[c.refraction]),
            ("u_chroma", &[c.chrom_aberration]),
            ("u_edgeHL", &[c.edge_highlight]),
            ("u_spec", &[c.specular]),
            ("u_fresnel", &[c.fresnel]),
            ("u_distort", &[c.distortion]),
            ("u_alpha", &[c.opacity]),
            ("u_sat", &[c.saturation]),
            ("u_tint", &[c.tint_strength]),
            ("u_zRadius", &[c.z_radius * dpr]),
            ("u_brightness", &[c.brightness]),
            ("u_shadowAlpha", &[c.shadow_opacity]),
            ("u_shadowSpread", &[c.shadow_spread * dpr]),
            ("u_shadowOffY", &[c.shadow_offset_y * dpr]),
            ("u_bevelMode", &[c.bevel_mode]),
        ]);
        if let Some(v) = viewport {
            glass = glass.viewport(v);
        }
        if let Some(l) = direct {
            glass = glass.image("u_bgTex", picture(l)).image("u_blurTex", picture(l));
        }
        frame = frame.draws("glass", [glass])?;
        let surface = self.surfaces.entry((pool, i, blurred)).or_insert_with(|| effect.surface());
        Ok(Some(surface.snapshot([canvas.side as u32; 2], frame)?))
    }
}
