//! Authentic Windows 98 ("Stereo 98") visual primitives:
//! 3D double-edge bevels, album-adaptive Win98 palette, CD jewel case artwork frame,
//! 7-segment VFD/LCD digits, and segmented LED peak-hold equalizer.

use crate::audio_tap::{self, AudioTap};
use crate::icons;
use gpui::prelude::*;
use gpui::{Bounds, Div, Hsla, Image, Pixels, RenderImage, Rgba, Window, canvas, div, fill, point, px, rgb, size};
use resvg::{tiny_skia, usvg};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

pub const FACE: u32 = 0xc0c0c0;
pub const FACE_HOVER: u32 = 0xd4d4d4;
pub const HIGHLIGHT: u32 = 0xffffff;
pub const LIGHT: u32 = 0xdfdfdf;
pub const SHADOW: u32 = 0x808080;
pub const DARK: u32 = 0x383838;
pub const INK: u32 = 0x101010;
pub const LCD_BG: u32 = 0x11191d;

/// Adaptive or classic Win98 colour set for the title bar, selections and VFD display.
#[derive(Clone, Copy, Debug)]
pub struct StereoPalette {
    pub title_left: Rgba,
    pub title_right: Rgba,
    pub selection: Rgba,
    pub led: Rgba,
    pub led_peak: Rgba,
    pub led_dim: Rgba,
}

impl StereoPalette {
    pub fn from_accent(accent: Rgba, adaptive: bool) -> Self {
        let hsla = Hsla::from(accent);
        if !adaptive || hsla.s < 0.14 {
            return Self {
                title_left: rgb(0x000080),
                title_right: rgb(0x1084d0),
                selection: rgb(0x000080),
                led: rgb(0x89cdff),
                led_peak: rgb(0xffffff),
                led_dim: rgb(0x1e3548),
            };
        }
        let h = hsla.h;
        Self {
            title_left: Rgba::from(gpui::hsla(h, 0.78, 0.20, 1.)),
            title_right: Rgba::from(gpui::hsla((h + 0.03) % 1.0, 0.54, 0.46, 1.)),
            selection: Rgba::from(gpui::hsla(h, 0.80, 0.22, 1.)),
            led: Rgba::from(gpui::hsla(h, 0.82, 0.64, 1.)),
            led_peak: rgb(0xffffff),
            led_dim: Rgba::from(gpui::hsla(h, 0.45, 0.16, 1.)),
        }
    }
}

/// Paint a crisp 2-pixel Windows 98 3D bevel around `bounds`.
pub fn paint_bevel(bounds: Bounds<Pixels>, sunken: bool, window: &mut Window) {
    let x = bounds.left();
    let y = bounds.top();
    let w = bounds.size.width;
    let h = bounds.size.height;
    if w <= px(3.) || h <= px(3.) {
        return;
    }
    let (o_tl, o_br, i_tl, i_br) = if sunken {
        (rgb(SHADOW), rgb(HIGHLIGHT), rgb(DARK), rgb(LIGHT))
    } else {
        (rgb(HIGHLIGHT), rgb(DARK), rgb(LIGHT), rgb(SHADOW))
    };
    let one = px(1.);
    let two = px(2.);
    // Outer top & left
    window.paint_quad(fill(Bounds::new(point(x, y), size(w - one, one)), o_tl));
    window.paint_quad(fill(Bounds::new(point(x, y), size(one, h - one)), o_tl));
    // Outer bottom & right
    window.paint_quad(fill(Bounds::new(point(x, y + h - one), size(w, one)), o_br));
    window.paint_quad(fill(Bounds::new(point(x + w - one, y), size(one, h)), o_br));
    // Inner top & left
    window.paint_quad(fill(
        Bounds::new(point(x + one, y + one), size(w - two - one, one)),
        i_tl,
    ));
    window.paint_quad(fill(
        Bounds::new(point(x + one, y + one), size(one, h - two - one)),
        i_tl,
    ));
    // Inner bottom & right
    window.paint_quad(fill(
        Bounds::new(point(x + one, y + h - two), size(w - two, one)),
        i_br,
    ));
    window.paint_quad(fill(
        Bounds::new(point(x + w - two, y + one), size(one, h - two)),
        i_br,
    ));
}

/// Paint a crisp 1-pixel sunken status-bar pane border.
pub fn paint_thin_sunken(bounds: Bounds<Pixels>, window: &mut Window) {
    let x = bounds.left();
    let y = bounds.top();
    let w = bounds.size.width;
    let h = bounds.size.height;
    if w <= px(2.) || h <= px(2.) {
        return;
    }
    let one = px(1.);
    window.paint_quad(fill(Bounds::new(point(x, y), size(w - one, one)), rgb(SHADOW)));
    window.paint_quad(fill(Bounds::new(point(x, y), size(one, h - one)), rgb(SHADOW)));
    window.paint_quad(fill(Bounds::new(point(x, y + h - one), size(w, one)), rgb(HIGHLIGHT)));
    window.paint_quad(fill(Bounds::new(point(x + w - one, y), size(one, h)), rgb(HIGHLIGHT)));
}

/// Overlay canvas that paints a Win98 3D bevel inside its parent container.
pub fn bevel_overlay(sunken: bool) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| paint_bevel(bounds, sunken, window),
    )
    .absolute()
    .inset_0()
}

/// Overlay canvas that paints a thin 1px sunken status-bar bevel.
pub fn thin_sunken_overlay() -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| paint_thin_sunken(bounds, window),
    )
    .absolute()
    .inset_0()
}

/// Paint an authentic Windows 9x 1px alternating dotted focus rectangle (`DrawFocusRect`).
pub fn paint_focus_rect(bounds: Bounds<Pixels>, window: &mut Window) {
    let x0 = f32::from(bounds.left()).floor();
    let y0 = f32::from(bounds.top()).floor();
    let w = f32::from(bounds.size.width).floor();
    let h = f32::from(bounds.size.height).floor();
    if w < 3.0 || h < 3.0 {
        return;
    }
    let dot = rgb(INK);
    let one = px(1.);
    // Top and bottom edges: alternating 1px dots every 2px
    let mut x = x0;
    while x <= x0 + w - 1.0 {
        window.paint_quad(fill(Bounds::new(point(px(x), px(y0)), size(one, one)), dot));
        window.paint_quad(fill(Bounds::new(point(px(x), px(y0 + h - 1.0)), size(one, one)), dot));
        x += 2.0;
    }
    // Left and right edges: alternating 1px dots every 2px
    let mut y = y0 + 2.0;
    while y < y0 + h - 1.0 {
        window.paint_quad(fill(Bounds::new(point(px(x0), px(y)), size(one, one)), dot));
        window.paint_quad(fill(Bounds::new(point(px(x0 + w - 1.0), px(y)), size(one, one)), dot));
        y += 2.0;
    }
}

/// Overlay canvas that paints a Windows 9x dotted focus rectangle inset by `pad` px.
pub fn focus_rect_inset(pad: f32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let p = px(pad);
            let inner = Bounds::new(
                bounds.origin + point(p, p),
                size(
                    (bounds.size.width - p - p).max(px(0.)),
                    (bounds.size.height - p - p).max(px(0.)),
                ),
            );
            paint_focus_rect(inner, window);
        },
    )
    .absolute()
    .inset_0()
}

/// Overlay canvas that paints a Windows 9x dotted focus rectangle around its parent.
pub fn focus_rect_overlay() -> impl IntoElement {
    focus_rect_inset(0.)
}

/// Wrap a playing song's title tightly in a Windows 9x dotted focus rectangle.
pub fn focused_song_name(title: String) -> Div {
    div()
        .flex()
        .min_w(px(0.))
        .max_w_full()
        .child(
            div()
                .relative()
                .max_w_full()
                .px(px(3.))
                .py(px(1.))
                .truncate()
                .text_color(rgb(INK))
                .child(focus_rect_overlay())
                .child(title),
        )
}

/// Horizontal etched Win98 separator groove.
pub fn groove() -> Div {
    div()
        .w_full()
        .h(px(2.))
        .flex_none()
        .flex()
        .flex_col()
        .child(div().w_full().h(px(1.)).bg(rgb(SHADOW)))
        .child(div().w_full().h(px(1.)).bg(rgb(HIGHLIGHT)))
}

fn jewel_case_overlay_image(w: u32, h: u32) -> Arc<RenderImage> {
    static TREE: LazyLock<usvg::Tree> = LazyLock::new(|| {
        usvg::Tree::from_str(
            include_str!("../../assets/icons/stereo98-jewel-case.svg"),
            &usvg::Options::default(),
        )
        .expect("stereo98 jewel case SVG")
    });
    thread_local! {
        static CACHE: RefCell<HashMap<(u32, u32), Arc<RenderImage>>> = RefCell::default();
    }
    CACHE.with_borrow_mut(|cache| {
        if let Some(img) = cache.get(&(w, h)) {
            return img.clone();
        }
        if cache.len() >= 16 {
            cache.clear();
        }
        let mut pixels = tiny_skia::Pixmap::new(w, h).unwrap();
        let transform = tiny_skia::Transform::from_scale(w as f32 / 368.0, h as f32 / 334.0);
        resvg::render(&TREE, transform, &mut pixels.as_mut());
        let padded = icons::padded(w, h, |x, y| {
            let p = pixels.pixel(x, y).unwrap().demultiply();
            image::Rgba([p.blue(), p.green(), p.red(), p.alpha()])
        });
        let img = Arc::new(RenderImage::new([image::Frame::new(padded)]));
        cache.insert((w, h), img.clone());
        img
    })
}

/// Classic CD jewel case frame (B3: continuous smoked ribbed spine, uniform 4px clear acrylic
/// top/bottom/right rails, diagonal sheen, and 4 translucent half-circle booklet tabs over the
/// album art). Strictly fits within `max_width` so it never encroaches on the Now Playing divider.
pub fn jewel_case(image: Option<Arc<Image>>, max_width: f32) -> Div {
    let total_w = max_width.floor().max(160.);
    let scale = total_w / 368.0;
    let total_h = (334.0 * scale).round();
    let art_left = (38.0 * scale).floor();
    let art_top = (4.0 * scale).floor();
    let art_side = (326.0 * scale).ceil();

    div()
        .relative()
        .w(px(total_w))
        .h(px(total_h))
        .flex_none()
        // Album artwork tucked precisely inside the transparent 326x326 window of the SVG overlay
        .child(
            div()
                .absolute()
                .left(px(art_left))
                .top(px(art_top))
                .size(px(art_side))
                .bg(rgb(0x1f2629))
                .overflow_hidden()
                .when_some(image, |d, img| {
                    d.child(gpui::img(img).size(px(art_side)).object_fit(gpui::ObjectFit::Cover))
                }),
        )
        // Single cached HiDPI SVG overlay (spine, acrylic rails, sheen, 4 half-circle tabs)
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let sf = window.scale_factor();
                    let pw = (f32::from(bounds.size.width) * sf).round().max(1.) as u32;
                    let ph = (f32::from(bounds.size.height) * sf).round().max(1.) as u32;
                    icons::paint(bounds, jewel_case_overlay_image(pw, ph), window);
                },
            )
            .absolute()
            .inset_0(),
        )
}

/// Paint a 7-segment digit (`0`-`9` or `:`) inside `bounds`.
fn paint_seven_seg_char(ch: char, x: f32, y: f32, w: f32, h: f32, on: Rgba, off: Rgba, window: &mut Window) {
    if ch == ':' {
        let dot = (w * 0.45).max(3.0);
        let cx = x + (w - dot) * 0.5;
        window.paint_quad(fill(Bounds::new(point(px(cx), px(y + h * 0.28)), size(px(dot), px(dot))), on));
        window.paint_quad(fill(Bounds::new(point(px(cx), px(y + h * 0.64)), size(px(dot), px(dot))), on));
        return;
    }
    // Segments: 0=top, 1=top-right, 2=bot-right, 3=bottom, 4=bot-left, 5=top-left, 6=middle
    let mask: u8 = match ch {
        '0' => 0b0111111,
        '1' => 0b0000110,
        '2' => 0b1011011,
        '3' => 0b1001111,
        '4' => 0b1100110,
        '5' => 0b1101101,
        '6' => 0b1111101,
        '7' => 0b0000111,
        '8' => 0b1111111,
        '9' => 0b1101111,
        '-' => 0b1000000,
        _ => 0,
    };
    let t = (w * 0.19).clamp(2.5, 4.5);
    let mid_y = y + (h - t) * 0.5;
    let half_h = (h - t * 3.0) * 0.5;
    let segs = [
        (x + t, y, w - 2. * t, t),                         // top
        (x + w - t, y + t, t, half_h),                     // top-right
        (x + w - t, mid_y + t, t, half_h),                 // bot-right
        (x + t, y + h - t, w - 2. * t, t),                 // bottom
        (x, mid_y + t, t, half_h),                         // bot-left
        (x, y + t, t, half_h),                             // top-left
        (x + t, mid_y, w - 2. * t, t),                     // middle
    ];
    for (idx, (sx, sy, sw, sh)) in segs.into_iter().enumerate() {
        let col = if (mask & (1 << idx)) != 0 { on } else { off };
        window.paint_quad(fill(
            Bounds::new(point(px(sx), px(sy)), size(px(sw.max(1.)), px(sh.max(1.)))),
            col,
        ));
    }
}

/// 7-segment elapsed time widget (`MM:SS` or `HH:MM:SS`) for the Stereo 98 VFD display.
pub fn vfd_clock(text: String, pal: StereoPalette) -> impl IntoElement {
    let chars: Vec<char> = text.chars().collect();
    let total_w: f32 = chars
        .iter()
        .map(|&c| if c == ':' { 10.0 } else { 22.0 })
        .sum::<f32>()
        + (chars.len().saturating_sub(1) as f32 * 5.0);
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let mut x = f32::from(bounds.left());
            let y = f32::from(bounds.top()) + 2.0;
            let h = (f32::from(bounds.size.height) - 4.0).max(16.0);
            for &ch in &chars {
                let cw = if ch == ':' { 10.0 } else { 22.0 };
                paint_seven_seg_char(ch, x, y, cw, h, pal.led, pal.led_dim, window);
                x += cw + 5.0;
            }
        },
    )
    .w(px(total_w.max(96.)))
    .h(px(38.))
    .flex_none()
}

struct AnalyzerState {
    levels: [f32; 24],
    peaks: [f32; 24],
    last: Instant,
    active: bool,
}

impl Default for AnalyzerState {
    fn default() -> Self {
        Self {
            levels: [0.; 24],
            peaks: [0.; 24],
            last: Instant::now(),
            active: false,
        }
    }
}

thread_local! {
    static ANALYZER: RefCell<AnalyzerState> = RefCell::new(AnalyzerState::default());
}

/// Whether any bar or peak-hold marker is still decaying above zero.
pub fn analyzer_active() -> bool {
    ANALYZER.with_borrow(|s| s.active)
}

/// Advance the shared 24-band FFT + peak-hold state once per tick (~30 fps).
/// Returns `true` while bars or peaks are non-zero.
pub fn step_analyzer(tap: &AudioTap, playing: bool) -> bool {
    let target = if playing {
        audio_tap::stereo_spectrum(tap)
    } else {
        [0.; 24]
    };
    ANALYZER.with_borrow_mut(|s| {
        let now = Instant::now();
        let dt = now.duration_since(s.last).as_secs_f32().min(0.1);
        s.last = now;
        let mut any = false;
        for i in 0..24 {
            s.levels[i] = target[i].max(s.levels[i] - dt * 2.1).max(0.0);
            s.peaks[i] = s.levels[i].max(s.peaks[i] - dt * 0.38).max(0.0);
            if s.levels[i] > 0.005 || s.peaks[i] > 0.005 {
                any = true;
            }
        }
        s.active = any;
        any
    })
}

/// Paint a segmented LED/VFD spectrum analyzer with falling peak-hold markers using
/// scanline masking (~45-85 quads instead of `bands * rows` = 384+ quads per frame).
pub fn paint_led_analyzer(
    bounds: Bounds<Pixels>,
    pal: StereoPalette,
    bands: usize,
    rows: usize,
    pad: f32,
    mini: bool,
    window: &mut Window,
) {
    let (levels, peaks) = ANALYZER.with_borrow(|s| (s.levels, s.peaks));
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let avail_w = (width - pad * 2.0).max(1.0);
    let avail_h = (height - pad * 2.0).max(1.0);
    let col_gap = if mini { 2.0 } else { 4.0 };
    let row_gap = if mini { 2.0 } else { 3.0 };
    let bar_w = ((avail_w - col_gap * (bands.saturating_sub(1) as f32)) / bands as f32).max(2.0);
    let seg_h = ((avail_h - row_gap * (rows.saturating_sub(1) as f32)) / rows as f32).max(2.0);
    let x0 = f32::from(bounds.left()) + pad;
    let y_bottom = f32::from(bounds.bottom()) - pad;
    let grid_w = bands as f32 * bar_w + bands.saturating_sub(1) as f32 * col_gap;
    let grid_h = rows as f32 * seg_h + rows.saturating_sub(1) as f32 * row_gap;
    let y_top = y_bottom - grid_h;

    let hsla = Hsla::from(pal.led);
    let top_col = Rgba::from(gpui::hsla(
        (hsla.h + 0.06) % 1.0,
        (hsla.s * 0.95).min(1.0),
        (hsla.l + 0.14).min(0.88),
        1.0,
    ));

    // 1) Single dim background quad for all unlit LED segments
    window.paint_quad(fill(
        Bounds::new(point(px(x0), px(y_top)), size(px(grid_w), px(grid_h))),
        pal.led_dim,
    ));

    // 2) Lit columns + peak-hold caps (1-3 quads per active band)
    let step_y = seg_h + row_gap;
    for i in 0..bands.min(24) {
        let src = if bands < 24 { (i * 24 / bands).min(23) } else { i };
        let lit_rows = (levels[src] * rows as f32).round() as usize;
        let peak_row = ((peaks[src] * rows as f32).ceil() as usize)
            .saturating_sub(1)
            .min(rows - 1);
        let bx = x0 + i as f32 * (bar_w + col_gap);

        if lit_rows > 0 {
            let main_rows = lit_rows.min(rows.saturating_sub(2));
            if main_rows > 0 {
                let h = main_rows as f32 * seg_h + (main_rows - 1) as f32 * row_gap;
                window.paint_quad(fill(
                    Bounds::new(point(px(bx), px(y_bottom - h)), size(px(bar_w), px(h))),
                    pal.led,
                ));
            }
            if lit_rows > main_rows {
                let top_count = lit_rows - main_rows;
                let h = top_count as f32 * seg_h + (top_count - 1) as f32 * row_gap;
                let top_y = y_bottom - (lit_rows as f32 * seg_h + (lit_rows - 1) as f32 * row_gap);
                window.paint_quad(fill(
                    Bounds::new(point(px(bx), px(top_y)), size(px(bar_w), px(h))),
                    top_col,
                ));
            }
        }
        if peaks[src] > 0.02 && peak_row >= lit_rows {
            let sy = y_bottom - (peak_row + 1) as f32 * seg_h - peak_row as f32 * row_gap;
            window.paint_quad(fill(
                Bounds::new(point(px(bx), px(sy)), size(px(bar_w), px(seg_h))),
                pal.led_peak,
            ));
        }
    }

    // 3) Scanline grid mask: vertical column gaps + horizontal row gaps in LCD_BG
    let mask = rgb(LCD_BG);
    for i in 1..bands.min(24) {
        let gx = x0 + i as f32 * bar_w + (i - 1) as f32 * col_gap;
        window.paint_quad(fill(
            Bounds::new(point(px(gx), px(y_top)), size(px(col_gap), px(grid_h))),
            mask,
        ));
    }
    for r in 1..rows {
        let gy = y_bottom - r as f32 * step_y;
        window.paint_quad(fill(
            Bounds::new(point(px(x0), px(gy)), size(px(grid_w), px(row_gap))),
            mask,
        ));
    }
}
