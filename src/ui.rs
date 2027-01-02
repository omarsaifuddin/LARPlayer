//! GPUI front end: login, sidebar of library views, list, detail, player bar.

use crate::aero;
use crate::config::{
    self, AeroStyle, DefaultLook, DefaultTone, NowPlayingTab, Settings, SidebarMode, Theme,
    XrbColour, XrbLook,
};
use crate::discord;
use crate::icons::{self, Control, Glyph};
use crate::input::{self, InputEvent, TextInput};
use crate::palette::{self, Scene};
use crate::provider::{
    Album, AlbumId, AlbumList, Artist, ArtistId, CoverKey, Credit, Genre, GenreId, ItemRef, Playlist,
    PlaylistId, Provider, SourceId, Track, TrackId,
};
use crate::queue::{self, Queue, Repeat, Shuffle};
use crate::scrobble;
use crate::sources::Sources;
use crate::stream::{self, Playback as Decoded};
use crate::xrb;
use crate::{musicbrainz, tags};
use anyhow::Result;
use gpui::{
    AnyElement, AnyView, App, AppContext, Bounds, ClickEvent, Context, Div, Entity, FocusHandle,
    Focusable, FontWeight, Hsla, Image, ImageFormat, KeyBinding, MouseButton, MouseDownEvent,
    MouseMoveEvent, ObjectFit, PathPromptOptions, Pixels, RenderImage, Rgba, ScrollDelta,
    ScrollEvent, SharedString, Stateful, StyleRefinement, TitlebarOptions, UniformListScrollHandle,
    Window, WindowBounds, WindowControlArea, WindowOptions, actions, anchored, canvas, deferred,
    div, ease_in_out, fill, img, point, prelude::*, px, relative, rgb, rgba, size, uniform_list,
};
#[cfg(target_os = "macos")]
use gpui::{Menu, MenuItem, WindowBackgroundAppearance};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(crate) const BG: u32 = 0x121212;
const SIDEBAR: u32 = 0x0a0a0a;
const PANEL: u32 = 0x1c1c1c;
const LIGHT_BG: u32 = 0xe6e6e8;
const LIGHT_SIDEBAR: u32 = 0xdadadd;
const LIGHT_PANEL: u32 = 0xf4f4f6;
const LIGHT_TEXT: u32 = 0x18181b;
const LIGHT_DIM: u32 = 0x5c5c66;
const LIGHT_GLASS: u32 = 0x00000012;
const LIGHT_GLASS_HOVER: u32 = 0x00000020;
/// See-through fills for buttons and highlights, so they sit on any backdrop.
pub(crate) const GLASS: u32 = 0xffffff14;
const GLASS_HOVER: u32 = 0xffffff2a;
/// The Aero theme is on: panels are glass and buttons glossy. Set as the main view
/// renders, so the free helpers below can follow it.
static AERO: AtomicBool = AtomicBool::new(false);
static LIGHT: AtomicBool = AtomicBool::new(false);
static STEREO98: AtomicBool = AtomicBool::new(false);

fn stereo98() -> bool {
    STEREO98.load(Ordering::Relaxed)
}
/// LARPlayer's own default font, built in: Libre Franklin (SIL Open Font License 1.1,
/// assets/fonts/OFL.txt), a variable font from Thin to Black.
pub const DEFAULT_FONT: &str = "Libre Franklin";
const DEFAULT_FONT_DATA: &[u8] = include_bytes!("../assets/fonts/LibreFranklin-VF.ttf");
/// Stereo 98's default font when the user leaves font on "Default":
/// MS Gothic on Windows (native system font), DotGothic16 on Linux/macOS (bundled, SIL OFL 1.1,
/// assets/fonts/OFL-DotGothic16.txt).
#[cfg(target_os = "windows")]
const STEREO98_FONT: &str = "MS Gothic";
#[cfg(not(target_os = "windows"))]
const STEREO98_FONT: &str = "DotGothic16";
const STEREO98_FONT_DATA: &[u8] = include_bytes!("../assets/fonts/DotGothic16-Regular.ttf");

/// Resolves the UI font family for the active theme when the user left font on "Default".
fn active_font(settings: &Settings) -> String {
    if settings.font == DEFAULT_FONT && settings.theme == Theme::Stereo98 {
        STEREO98_FONT.to_string()
    } else {
        settings.font.clone()
    }
}
/// The default font is in use, set each render like `AERO`: then nothing is bold, large
/// text is Thin and smaller text Regular (`weight`).
static DEFAULT_FONT_ON: AtomicBool = AtomicBool::new(false);
/// Aero's highlights: a pale sky-blue glaze, in Frutiger Aero styling.
const AERO_GLASS: u32 = 0xbfe4ff26;
const AERO_GLASS_HOVER: u32 = 0xbfe4ff4d;
/// The bright edge round a pane of Aero glass.
const AERO_EDGE: u32 = 0xffffff4d;
const TEXT: u32 = 0xe8e8e8;
pub(crate) const DIM: u32 = 0x9a9a9a;
pub(crate) const ACCENT: u32 = 0xf2f2f2;
/// The accent currently on screen, so widgets that draw themselves (the text input's
/// border, caret and selection) follow the album like the rest of the UI.
#[derive(Clone, Copy)]
pub struct Accent(pub Rgba);
impl gpui::Global for Accent {}
/// Covers are kept at the size they're drawn, in device pixels, rounded up to a step so a
/// window resize doesn't refetch them all; never past `COVER_MAX`.
const COVER_STEP: u32 = 64;
const COVER_MAX: u32 = 1280;
/// The largest the Now Playing cover is drawn, in logical pixels.
const NP_COVER_MAX: f32 = 420.;
/// Now Playing's rows of next songs, and what goes above the short list under the song.
const UP_NEXT_ROW: f32 = 48.;
const UP_NEXT_GAP: f32 = 20.;
const UP_NEXT_HEADING: f32 = 26.;
/// The fewest next songs worth listing under the song.
const UP_NEXT_LEAST: usize = 4;
/// How long the song column takes to glide between its two layouts, in seconds.
const NP_GLIDE: f32 = 0.35;

/// The sidebar folded to its rail of icons.
const RAIL_W: f32 = 56.;
/// The full sidebar's narrowest and widest.
const SIDEBAR_MIN: f32 = 160.;
const SIDEBAR_MAX: f32 = 320.;
/// Gallery tile: a 168 px cover plus padding.
const TILE_W: f32 = 184.;
const GALLERY_GAP: f32 = 12.;
const GALLERY_PAD: f32 = 16.;
const TICK: Duration = Duration::from_millis(250);
/// How often the XRB wave moves on: smooth for something this slow, and a fraction of
/// a high refresh rate's redraws.
const WAVE_FRAME: Duration = if cfg!(target_os = "macos") {
    // The background wave needs less motion sampling than the UI. 30 divides evenly into
    // both 60 Hz and 120 Hz Mac displays; "Match display refresh rate" opts into full rate.
    Duration::from_nanos(1_000_000_000 / 30)
} else {
    Duration::from_millis(22)
};
/// Slow album colour drift needs only 1 timer tick per second when steady.
#[cfg(not(target_os = "macos"))]
const ALBUM_FRAME: Duration = Duration::from_secs(1);
/// Shared timer for other animated effects.
const DEFAULT_FRAME: Duration = Duration::from_millis(33);
/// The same on macOS, where the washes are only re-baked every [`WASH_REBAKE`] (100 ms):
/// drawing them 10 times a second is the motion the eye already sees, without twenty
/// identical full-window redraws between.
#[cfg(target_os = "macos")]
const ALBUM_FRAME_MAC: Duration = Duration::from_millis(100);
/// The theme's icons among the Discord app's art assets (`assets/discord/`):
/// `(large_image fallback, circular small_image badge)`.
fn theme_art(theme: Theme) -> (&'static str, &'static str) {
    match theme {
        Theme::Album => ("album", "album-circle"),
        Theme::Xrb => ("xmb", "xrb-circle"),
        Theme::Aero => ("aero", "aero-circle"),
        Theme::Stereo98 => ("stereo98", "stereo98-circle"),
    }
}

/// The window's and taskbar's icon follows the theme: the monochrome logo, the XRB record or
/// the Aero buddy (icons 4, 3 and 2 in assets/larplayer.rc). Explorer keeps icon 1.
#[cfg(windows)]
fn theme_icon(window: &Window, theme: Theme) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::WindowsAndMessaging::*;
    thread_local!(static SHOWN: Cell<Option<Theme>> = const { Cell::new(None) });
    if SHOWN.get() == Some(theme) {
        return;
    }
    let Ok(RawWindowHandle::Win32(handle)) =
        HasWindowHandle::window_handle(window).map(|h| h.as_raw())
    else {
        return;
    };
    SHOWN.set(Some(theme));
    let hwnd = HWND(handle.hwnd.get() as _);
    let id: usize = match theme {
        Theme::Aero => 2,
        Theme::Xrb => 3,
        Theme::Album => 4,
        Theme::Stereo98 => 5,
    };
    // SAFETY: plain Win32 calls on our own window and module.
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        let dpi = GetDpiForWindow(hwnd);
        for (which, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
            let size = GetSystemMetricsForDpi(metric, dpi);
            // ponytail: each theme change leaves the last pair of icons loaded (a few KB).
            if let Ok(icon) = LoadImageW(
                Some(module.into()),
                windows::core::PCWSTR(id as _),
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR,
            ) {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(which as usize)),
                    Some(LPARAM(icon.0 as isize)),
                );
            }
        }
    }
}

/// How far the seek bar's catch reaches above and below the bar itself.
const SEEK_CATCH: f32 = 6.;
/// How often the Aero bubbles move on (45 fps), unless set to the display's rate. Each step
/// redraws the whole window, which is most of their cost.
const BUBBLE_FRAME: Duration = Duration::from_millis(22);
/// LiquidGlass's renderer for the glass bubbles, made on first use and shared with the
/// pass over the covers; `Err` once it couldn't be made (no OpenGL), and the bubbles stay
/// soap.
#[cfg(any(target_os = "windows", target_os = "linux"))]
type Liquid = Rc<std::cell::RefCell<Option<Result<crate::liquid_glass::Glass, String>>>>;

/// Lets GPUI drop the images of lenses no longer shown. The glass drawn on GPUI's own
/// device keeps the same images frame to frame; those still shown are kept.
fn drop_stale(old: Vec<Option<aero::Lens>>, fresh: &[Option<aero::Lens>], window: &mut Window) {
    for (lens, _) in old.into_iter().flatten() {
        let aero::LensImage::Image(image) = lens else {
            continue;
        };
        let kept = fresh
            .iter()
            .flatten()
            .any(|(k, _)| matches!(k, aero::LensImage::Image(k) if Arc::ptr_eq(k, &image)));
        if !kept {
            window.drop_image(image).ok();
        }
    }
}
/// The wallpaper as the screen shows it, as layers for the glass: while a new one fades in,
/// the one it's fading in over and the new one over that at the fade's opacity, so the
/// bubbles change colour with the backdrop rather than ahead of it. `w` is the window's
/// logical width.
#[cfg(any(target_os = "windows", target_os = "linux"))]
fn wall_layers<'a>(
    wall: &'a Arc<image::RgbaImage>,
    fade: &'a Option<(Arc<image::RgbaImage>, f32)>,
    w: f32,
) -> Vec<aero::GlassSource<'a>> {
    let layer = |image: &'a Arc<image::RgbaImage>, opacity| aero::GlassSource {
        image,
        scale: image.width() as f32 / w.max(1.),
        offset: (0., 0.),
        clip: None,
        opacity,
    };
    match fade {
        Some((previous, t)) if *t < 1. => vec![
            layer(previous, 1.),
            layer(wall, *t),
        ],
        _ => vec![layer(wall, 1.)],
    }
}

/// Inverse of the centered ObjectFit::Cover transform, in source pixels per logical pixel.
fn cover_transform(
    (pw, ph): (f32, f32),
    frame: Bounds<Pixels>,
    origin: gpui::Point<Pixels>,
) -> (f32, (f32, f32)) {
    let (fw, fh) = (f32::from(frame.size.width), f32::from(frame.size.height));
    let scale = (pw / fw).min(ph / fh);
    let x = f32::from(frame.origin.x - origin.x) * scale - (pw - fw * scale) / 2.;
    let y = f32::from(frame.origin.y - origin.y) * scale - (ph - fh * scale) / 2.;
    (scale, (x, y))
}

/// The glass of the bubbles over album covers: each bubble touching a cover, its lens (one
/// panel per bubble, seeing what's really round it: the wallpaper through the main area's
/// smoke, every cover in reach over that) and the covers it's to be painted inside.
#[cfg(any(target_os = "windows", target_os = "linux"))]
fn glass_over_covers(
    g: &mut crate::liquid_glass::Glass,
    bubbles: &[aero::Bubble],
    wall: &Arc<image::RgbaImage>,
    wall_fade: &Option<(Arc<image::RgbaImage>, f32)>,
    bounds: Bounds<Pixels>,
    scale: f32,
) -> (
    Vec<aero::Bubble>,
    Vec<Option<aero::Lens>>,
    Vec<Vec<ShownCover>>,
) {
    let all = COVERS.with_borrow(Clone::clone);
    let rect = |b: &Bounds<Pixels>| {
        [
            f32::from(b.origin.x - bounds.origin.x),
            f32::from(b.origin.y - bounds.origin.y),
            f32::from(b.origin.x - bounds.origin.x + b.size.width),
            f32::from(b.origin.y - bounds.origin.y + b.size.height),
        ]
    };
    let touching = |b: &aero::Bubble, r: [f32; 4], reach: f32| {
        b.x + b.r + reach > r[0]
            && b.x - b.r - reach < r[2]
            && b.y + b.r + reach > r[1]
            && b.y - b.r - reach < r[3]
    };
    let fitted: Vec<_> = all
        .iter()
        .map(|c| (c, rect(&c.shown), cover_pixels(&c.image, c.round)))
        .collect();
    let mut near = Vec::new();
    let mut behind = Vec::new();
    let mut covers_touched = Vec::new();
    for b in bubbles {
        let touched: Vec<ShownCover> = fitted
            .iter()
            .filter(|(_, r, _)| touching(b, *r, 0.))
            .map(|(c, _, _)| (*c).clone())
            .collect();
        if touched.is_empty() {
            continue;
        }
        // Drawn controls only receive soap film, never refracted LiquidGlass.
        if !touched.iter().any(|c| !c.drawn) {
            near.push(*b);
            behind.push(Vec::new());
            covers_touched.push(touched);
            continue;
        }
        let mut layers = wall_layers(wall, wall_fade, f32::from(bounds.size.width));
        layers.push(aero::GlassSource {
            image: smoke_pixel(),
            scale: 1.,
            offset: (0., 0.),
            clip: None,
            opacity: 1.,
        });
        for (c, r, pixels) in &fitted {
            let Some(pixels) = pixels.as_ref().filter(|_| !c.drawn) else { continue };
            if !touching(b, *r, crate::liquid_glass::SHADOW_PAD) {
                continue;
            }
            let (s, offset) = cover_transform(
                (pixels.width() as f32, pixels.height() as f32), c.full, bounds.origin,
            );
            layers.push(aero::GlassSource {
                image: pixels,
                scale: s,
                offset,
                clip: Some(*r),
                opacity: 1.,
            });
        }
        near.push(*b);
        behind.push(layers);
        covers_touched.push(touched);
    }
    let lenses =
        aero::glass_lenses(g, &near, &behind, scale, 1).unwrap_or_else(|_| vec![None; near.len()]);
    (near, lenses, covers_touched)
}

/// Aero on its own composition layers (`aero_layer`): what it draws from, shared with the
/// canvas that presents them after a GPUI paint (when the covers' places are current) and
/// with the ticks that move the bubbles without redrawing GPUI.
#[cfg(windows)]
#[derive(Clone)]
struct AeroParts {
    soap: bool,
    layers: Rc<std::cell::RefCell<Option<crate::aero_layer::Layers>>>,
    failed: Rc<std::cell::Cell<bool>>,
    aero: Rc<std::cell::RefCell<aero::Shown>>,
    bubbles: Rc<std::cell::RefCell<Vec<aero::Bubble>>>,
    cover_lenses: Rc<std::cell::RefCell<Vec<Option<aero::Lens>>>>,
    liquid: Liquid,
}

#[cfg(windows)]
impl AeroParts {
    /// Presents the underlay (wallpaper, and the bubbles with their glass) and, with
    /// `over`, the overlay (the bubbles over album covers and the settings pane). A failure
    /// gives the layers up for good: GPUI draws Aero itself from the next frame.
    fn present(&self, over: bool, window: &mut Window) -> bool {
        match self.try_present(over, window) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("Aero layers unavailable, drawing in GPUI: {e:#}");
                *self.layers.borrow_mut() = None;
                self.failed.set(true);
                window.refresh();
                false
            }
        }
    }

    fn try_present(&self, over: bool, window: &mut Window) -> Result<()> {
        use crate::aero_layer::{Quad, Tex};
        let viewport = window.viewport_size();
        let scale = window.scale_factor();
        let (w, h) = (f32::from(viewport.width), f32::from(viewport.height));
        let size = (
            (w * scale).round().max(1.) as u32,
            (h * scale).round().max(1.) as u32,
        );
        let mut slot = self.layers.borrow_mut();
        if slot.as_ref().is_none_or(|l| !l.current()) {
            *slot = None;
            *slot = Some(crate::aero_layer::Layers::new(window, size)?);
        }
        let layers = slot.as_mut().unwrap();
        layers.resize(size)?;
        self.aero.borrow_mut().frame(window);
        let shown = self.aero.borrow();
        let (wall, fade) = (shown.pixels.clone(), shown.fade());
        let wall = wall.ok_or_else(|| anyhow::anyhow!("no wallpaper yet"))?;
        let film = |b: &aero::Bubble, dim: f32, clip| Quad {
            tex: Tex::Film {
                side: (2. * b.r * scale).round().max(2.) as u32,
                dim,
            },
            rect: [b.x - b.r, b.y - b.r, 2. * b.r, 2. * b.r],
            opacity: 1.,
            clip,
            circle: None,
        };
        // The layers present themselves, outside GPUI's frame: each lens's glass is drawn
        // on GPUI's device now, in order, so later glass sees earlier glass drawn.
        fn drawn(lenses: &[Option<aero::Lens>]) -> Vec<Option<(gpui::SurfaceTexture, [f32; 4])>> {
            lenses
                .iter()
                .map(|lens| match lens {
                    Some((aero::LensImage::Glass(frame), rect)) => crate::liquid_glass::d3d11::draw_now(frame)
                        .map_err(|e| eprintln!("liquid glass: {e:#}"))
                        .ok()
                        .map(|t| (t, *rect)),
                    _ => None,
                })
                .collect()
        }
        fn glass(
            lens: &Option<(gpui::SurfaceTexture, [f32; 4])>,
            clip: Option<[f32; 4]>,
        ) -> Option<crate::aero_layer::Quad<'_>> {
            lens.as_ref().map(|(texture, rect)| Quad {
                tex: Tex::Padded(texture.view()),
                rect: *rect,
                opacity: 1.,
                clip,
                circle: None,
            })
        }
        // As GPUI draws it: the wallpaper (the one it's fading in over, then it), then each
        // bubble's glass and soap film.
        let full = [0., 0., w, h];
        let mut under = Vec::new();
        if let Some((previous, _)) = &fade {
            under.push(Quad {
                tex: Tex::Picture {
                    key: 1,
                    stamp: Arc::as_ptr(previous) as usize,
                    bgra: previous,
                },
                rect: full,
                opacity: 1.,
                clip: None,
                circle: None,
            });
        }
        let t = fade.as_ref().map_or(1., |(_, t)| *t);
        under.push(Quad {
            tex: Tex::Picture {
                key: 0,
                stamp: Arc::as_ptr(&wall) as usize,
                bgra: &wall,
            },
            rect: full,
            opacity: t,
            clip: None,
            circle: None,
        });
        let bubbles = self.bubbles.borrow();
        let clip = |b: Bounds<Pixels>| {
            [
                f32::from(b.origin.x),
                f32::from(b.origin.y),
                f32::from(b.origin.x + b.size.width),
                f32::from(b.origin.y + b.size.height),
            ]
        };
        if self.soap {
            let mut clips = Vec::new();
            if over {
                COVERS.with_borrow(|covers| {
                    clips.extend(covers.iter().flat_map(ShownCover::clips).map(clip))
                });
                BUBBLE_PANES.with_borrow(|panes| {
                    clips.extend(panes.iter().copied().map(clip));
                });
            }
            return layers.present_soap(&wall, &under, fade.is_some(), &bubbles, &clips, scale, MAIN_SMOKE);
        }
        layers.clear_soap();
        layers.present_glass_under(&wall, fade.as_ref(), &bubbles, scale)?;
        if !over {
            layers.drop_over();
            return Ok(());
        }
        // Over the covers each bubble touches, inside each, its glass and film; then every
        // bubble's film over the settings pane.
        let bounds = Bounds::new(point(px(0.), px(0.)), viewport);
        let has_covers = COVERS.with_borrow(|c| !c.is_empty());
        let (near, cover_lenses, touched) = if has_covers {
            let mut liquid = self.liquid.borrow_mut();
            let renderer = liquid.get_or_insert_with(|| {
                crate::liquid_glass::Glass::new().map_err(|e| format!("{e:#}"))
            });
            match renderer {
                Ok(g) => glass_over_covers(g, &bubbles, &wall, &fade, bounds, scale),
                Err(_) => Default::default(),
            }
        } else {
            Default::default()
        };
        let clip = |b| Some(clip(b));
        let mut over = Vec::new();
        let drawn_covers = drawn(&cover_lenses);
        for ((b, lens), covers) in near.iter().zip(&drawn_covers).zip(&touched) {
            for cover in covers {
                if cover.drawn {
                    over.extend(cover.clips().into_iter().map(|row| film(b, MAIN_SMOKE, clip(row))));
                    continue;
                }
                let circle = cover.round.then(|| {
                    // A pixel past the picture's soft edge: cut at the edge itself, the two
                    // blends leave a hairline of the picture round the bubble's view of it.
                    let centre = cover.full.center();
                    [f32::from(centre.x), f32::from(centre.y), f32::from(cover.full.size.width) / 2. + 1. / scale]
                });
                over.extend(glass(lens, clip(cover.shown)).map(|q| Quad { circle, ..q }));
                over.push(Quad { circle, ..film(b, MAIN_SMOKE, clip(cover.shown)) });
            }
        }
        BUBBLE_PANES.with_borrow(|panes| {
            for &pane in panes {
                over.extend(bubbles.iter().map(|b| film(b, MAIN_SMOKE, clip(pane))));
            }
        });
        layers.present_over(&over, scale)?;
        drop(over);
        *self.cover_lenses.borrow_mut() = cover_lenses;
        Ok(())
    }
}

fn smoke_pixel() -> &'static Arc<image::RgbaImage> {
    static SMOKE: std::sync::OnceLock<Arc<image::RgbaImage>> = std::sync::OnceLock::new();
    SMOKE.get_or_init(|| {
        Arc::new(image::RgbaImage::from_pixel(
            1,
            1,
            image::Rgba([0, 0, 0, ((1. - MAIN_SMOKE) * 255.).round() as u8]),
        ))
    })
}
/// Under Aero, the main area lets this much of the wallpaper's light through its smoke.
const MAIN_SMOKE: f32 = 0.7;

thread_local! {
    /// Where album covers were last painted (clipped to what shows of them), so the Aero
    /// bubbles can pass over the covers while staying under text. Kept by `cover_box`,
    /// read by the window's root, which draws after the (cached) main view.
    static COVERS: std::cell::RefCell<Vec<ShownCover>> = Default::default();
    /// Covers decoded for the bubbles' lenses (BGRA), by image id.
    static COVER_PIXELS: std::cell::RefCell<CoverPixels> = Default::default();
    /// Bounds of opaque Aero panes/buttons that bubbles should drift over.
    static BUBBLE_PANES: std::cell::RefCell<Vec<Bounds<Pixels>>> = Default::default();
}

/// Marks an element's bounds (clipped to its scroll/content mask) so Aero bubbles drift over it.
fn mark_bubble_pane() -> impl IntoElement {
    canvas(
        move |bounds, window, _| {
            let shown = window.content_mask().bounds.intersect(&bounds);
            if shown.size.width > px(0.) && shown.size.height > px(0.) {
                BUBBLE_PANES.with_borrow_mut(|panes| panes.push(shown));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

/// A cover as painted: what shows of it, all of it, and its image.
#[derive(Clone)]
struct ShownCover {
    shown: Bounds<Pixels>,
    full: Bounds<Pixels>,
    image: Arc<Image>,
    /// An artist's picture, a circle.
    round: bool,
    /// A drawn control: the bubbles' film goes over its shape, but their glass leaves it be.
    drawn: bool,
}


impl ShownCover {
    /// Where bubbles go over this cover, for what can only clip to rectangles: what shows of
    /// it, or a circle's rows. A drawn control's are its own rows: what's round it
    /// shows the film already on the bubble beneath.
    fn clips(&self) -> Vec<Bounds<Pixels>> {
        if self.drawn {
            return self.drawn_rows();
        }
        if !self.round {
            return vec![self.shown];
        }
        let r = f32::from(self.full.size.width) / 2.;
        (0..(2. * r).ceil() as usize)
            .filter_map(|row| {
                let y = row as f32 + 0.5 - r;
                let half = (r * r - y * y).max(0.).sqrt();
                let strip = Bounds::new(
                    point(self.full.origin.x + px(r - half), self.full.origin.y + px(row as f32)),
                    size(px(2. * half), px(1.)),
                )
                .intersect(&self.shown);
                (strip.size.width > px(0.) && strip.size.height > px(0.)).then_some(strip)
            })
            .collect()
    }

    fn drawn_rows(&self) -> Vec<Bounds<Pixels>> {
        let Some(pixels) = cover_pixels(&self.image, false) else { return Vec::new() };
        let texel = f32::from(self.full.size.width) / pixels.width() as f32;
        let solid = |x: u32, y: u32| pixels.get_pixel(x, y).0[3] > 96;
        let mut rows = Vec::new();
        for row in 0..f32::from(self.full.size.height) as u32 {
            let y = (((row as f32 + 0.5) / texel) as u32).min(pixels.height() - 1);
            let mut from = None;
            for x in 0..=pixels.width() {
                let inside = x < pixels.width() && solid(x, y);
                match from {
                    None if inside => from = Some(x),
                    Some(start) if !inside => {
                        let strip = Bounds::new(
                            self.full.origin + point(px(start as f32 * texel), px(row as f32)),
                            size(px((x - start) as f32 * texel), px(1.)),
                        )
                        .intersect(&self.shown);
                        if strip.size.width > px(0.) && strip.size.height > px(0.) {
                            rows.push(strip);
                        }
                        from = None;
                    }
                    _ => {}
                }
            }
        }
        rows
    }
}

/// Notes where a picture is painted, for the bubbles to pass over it.
fn mark_cover(image: Arc<Image>, round: bool) -> impl IntoElement {
    mark(image, round, false)
}

fn mark(image: Arc<Image>, round: bool, drawn: bool) -> impl IntoElement {
    canvas(
        move |full, window, _| {
            let shown = window.content_mask().bounds.intersect(&full);
            if shown.size.width > px(0.) && shown.size.height > px(0.) {
                COVERS.with_borrow_mut(|covers| {
                    covers.push(ShownCover { shown, full, image, round, drawn })
                });
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

// Keep decoded derivatives separate from compressed GPUI images. Evict the
// least recently sampled cover instead of flushing every visible lens at once.
#[derive(Default)]
struct CoverPixels {
    entries: HashMap<u64, (u64, Arc<image::RgbaImage>)>,
    clock: u64,
    bytes: usize,
}

impl CoverPixels {
    const LIMIT: usize = 12 * 1024 * 1024;

    fn get(&mut self, id: u64) -> Option<Arc<image::RgbaImage>> {
        let (used, pixels) = self.entries.get_mut(&id)?;
        self.clock += 1;
        *used = self.clock;
        Some(pixels.clone())
    }

    fn insert(&mut self, id: u64, pixels: Arc<image::RgbaImage>) {
        let size = pixels.as_raw().len();
        if size > Self::LIMIT || self.get(id).is_some() {
            return;
        }
        while self.bytes + size > Self::LIMIT {
            let Some((&oldest, _)) = self.entries.iter().min_by_key(|(_, (used, _))| *used)
                else { break };
            if let Some((_, old)) = self.entries.remove(&oldest) {
                self.bytes -= old.as_raw().len();
            }
        }
        self.bytes += size;
        self.clock += 1;
        self.entries.insert(id, (self.clock, pixels));
    }

    fn remove(&mut self, id: u64) {
        for key in [id, id ^ 1] {
            if let Some((_, old)) = self.entries.remove(&key) {
                self.bytes -= old.as_raw().len();
            }
        }
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
}

fn swap_red_blue(pixels: &mut image::RgbaImage) {
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
}

/// Clears what a round frame doesn't show of its picture: it shows the circle in the
/// middle square.
fn clear_outside_circle(pixels: &mut image::RgbaImage) {
    let (cx, cy) = (pixels.width() as f32 / 2., pixels.height() as f32 / 2.);
    let r = cx.min(cy);
    for (x, y, pixel) in pixels.enumerate_pixels_mut() {
        let inside = r - (x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy) + 0.5;
        pixel.0[3] = (f32::from(pixel.0[3]) * inside.clamp(0., 1.)) as u8;
    }
}

fn cover_pixels(image: &Image, round: bool) -> Option<Arc<image::RgbaImage>> {
    COVER_PIXELS.with_borrow_mut(|cache| {
        let key = image.id ^ u64::from(round);
        if let Some(pixels) = cache.get(key) {
            return Some(pixels);
        }
        let mut pixels = image::load_from_memory(&image.bytes).ok()?.into_rgba8();
        swap_red_blue(&mut pixels);
        if round {
            clear_outside_circle(&mut pixels);
        }
        let pixels = Arc::new(pixels);
        cache.insert(key, pixels.clone());
        Some(pixels)
    })
}

/// At the capped rate the wave moves at this fraction of its speed (1.0: full speed); lower makes
/// each frame's step smaller, for a smoother look at a lower frame rate.
const WAVE_SLOW: f32 = 1.0;
/// Download the next track this long before the current one ends.
const PREFETCH_MS: u64 = 20_000;
/// Queue it on the audio device this close to the end, for a gapless join.
const APPEND_MS: u64 = 1_500;
/// Lollypop's Left/Right seek step.
const SEEK_STEP: Duration = Duration::from_secs(10);

actions!(
    larplayer,
    [
        PlayPause,
        Play,
        Stop,
        Next,
        Previous,
        SeekForward,
        SeekBack,
        FocusSearch,
        Unfocus,
        ToggleSidebar,
        Quit,
        Minimize,
        Hide,
        HideOthers
    ]
);

pub fn run() {
    gpui_platform::application().run(|cx: &mut App| {
        let settings = Settings::load();
        apply_shortcuts(&settings, cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        #[cfg(target_os = "macos")]
        {
            cx.set_menus([
                Menu::new("LARPlayer").items([
                    MenuItem::action("Hide LARPlayer", Hide),
                    MenuItem::action("Hide Others", HideOthers),
                    MenuItem::separator(),
                    MenuItem::action("Quit LARPlayer", Quit),
                ]),
                Menu::new("Window").items([MenuItem::action("Minimize", Minimize)]),
            ]);
        }
        let bounds = Bounds::centered(None, size(px(1200.), px(760.)), cx);
        let mut options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // LARPlayer draws its own title strip (see `title_bar`), over the Default backdrop.
            titlebar: Some(TitlebarOptions {
                title: Some("LARPlayer".into()),
                appears_transparent: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        // GPUI draws an inactive window at 30 fps at most, unless set to keep the full rate.
        if settings.full_rate_unfocused {
            options.inactive_frame_interval = None;
        }
        cx.open_window(options, |window, cx| cx.new(|cx| Shell::new(window, cx)))
            .detach_and_log_err(cx);
        cx.activate(true);
    });
}

/// A keyboard shortcut people can change: its id in the settings, its name, its default
/// key (Lollypop's single keys, empty for none), its action and where it works.
struct Shortcut {
    id: &'static str,
    label: &'static str,
    default: &'static str,
    action: fn() -> Box<dyn gpui::Action>,
    /// Single keys stay off while typing in a text box.
    context: &'static str,
}

const PLAYER: &str = "Player && !TextInput";

const SHORTCUTS: [Shortcut; 11] = [
    Shortcut {
        id: "play-pause",
        label: "Play or pause",
        default: "space",
        action: || Box::new(PlayPause),
        context: PLAYER,
    },
    Shortcut {
        id: "play-pause-2",
        label: "Play or pause (second key)",
        default: "c",
        action: || Box::new(PlayPause),
        context: PLAYER,
    },
    Shortcut {
        id: "play",
        label: "Play",
        default: "x",
        action: || Box::new(Play),
        context: PLAYER,
    },
    Shortcut {
        id: "stop",
        label: "Stop",
        default: "v",
        action: || Box::new(Stop),
        context: PLAYER,
    },
    Shortcut {
        id: "next",
        label: "Next song",
        default: if cfg!(target_os = "macos") {
            "cmd-right"
        } else {
            "n"
        },
        action: || Box::new(Next),
        context: PLAYER,
    },
    Shortcut {
        id: "previous",
        label: "Previous song",
        default: if cfg!(target_os = "macos") {
            "cmd-left"
        } else {
            "p"
        },
        action: || Box::new(Previous),
        context: PLAYER,
    },
    Shortcut {
        id: "seek-forward",
        label: "Seek forward 10 s",
        default: "right",
        action: || Box::new(SeekForward),
        context: PLAYER,
    },
    Shortcut {
        id: "seek-back",
        label: "Seek back 10 s",
        default: "left",
        action: || Box::new(SeekBack),
        context: PLAYER,
    },
    Shortcut {
        id: "search",
        label: "Search",
        default: if cfg!(target_os = "macos") {
            "cmd-f"
        } else {
            "ctrl-f"
        },
        action: || Box::new(FocusSearch),
        context: "Player",
    },
    Shortcut {
        id: "sidebar",
        label: "Expand or collapse the sidebar",
        default: if cfg!(target_os = "macos") {
            "cmd-b"
        } else {
            "ctrl-b"
        },
        action: || Box::new(ToggleSidebar),
        context: "Player",
    },
    Shortcut {
        id: "unfocus",
        label: "Leave a text box",
        default: "escape",
        action: || Box::new(Unfocus),
        context: "TextInput",
    },
];

/// The key `shortcut` is on: the user's, or its default.
fn shortcut_key<'a>(settings: &'a Settings, shortcut: &'a Shortcut) -> &'a str {
    settings
        .shortcuts
        .get(shortcut.id)
        .map_or(shortcut.default, String::as_str)
}

/// Binds every shortcut as `settings` has them, over the text boxes' own keys (and on macOS
/// the system's). Run again whenever one changes.
fn apply_shortcuts(settings: &Settings, cx: &mut App) {
    cx.clear_key_bindings();
    input::bind_keys(cx);
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("cmd-alt-h", HideOthers, None),
    ]);
    let mut bindings = Vec::new();
    for s in &SHORTCUTS {
        let key = shortcut_key(settings, s);
        if key.is_empty() {
            continue;
        }
        let context = gpui::KeyBindingContextPredicate::parse(s.context)
            .ok()
            .map(Into::into);
        match KeyBinding::load(key, (s.action)(), context, false, None, cx) {
            Ok(binding) => bindings.push(binding),
            Err(e) => eprintln!("shortcut {}: can't bind {key}: {e}", s.id),
        }
    }
    cx.bind_keys(bindings);
}

/// A key as GPUI spells it (`ctrl-shift-b`), from a key pressed.
fn spell_keystroke(k: &gpui::Keystroke) -> String {
    let m = &k.modifiers;
    let mut out = String::new();
    for (on, name) in [
        (m.control, "ctrl-"),
        (m.alt, "alt-"),
        (m.shift, "shift-"),
        (
            m.platform,
            if cfg!(target_os = "macos") {
                "cmd-"
            } else {
                "win-"
            },
        ),
        (m.function, "fn-"),
    ] {
        if on {
            out.push_str(name);
        }
    }
    out.push_str(&k.key);
    out
}

/// A key for people to read: `ctrl-shift-b` as Ctrl+Shift+B.
fn key_label(key: &str) -> String {
    if key.is_empty() {
        return "None".into();
    }
    key.split('-')
        .map(|part| match part {
            "ctrl" => "Ctrl".to_string(),
            "cmd" => "\u{2318}".to_string(),
            "win" => "Win".to_string(),
            "alt" => {
                if cfg!(target_os = "macos") {
                    "\u{2325}".to_string()
                } else {
                    "Alt".to_string()
                }
            }
            "shift" => "Shift".to_string(),
            "fn" => "Fn".to_string(),
            "right" => "\u{2192}".to_string(),
            "left" => "\u{2190}".to_string(),
            "up" => "\u{2191}".to_string(),
            "down" => "\u{2193}".to_string(),
            other => {
                let mut c = other.chars();
                c.next()
                    .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                    .unwrap_or_default()
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    History,
    Albums(AlbumList),
    Loved,
    Playlists,
    Artists,
    Genres,
    Years,
    Search,
    /// Big cover, controls and what's up next (Lollypop's fullscreen and current playback).
    NowPlaying,
    /// A streaming service's own home page: Quick picks and its shelves.
    Home,
    /// A streaming service's moods and genres.
    Moods,
}

mod navigation;
mod shelves;
mod soloist;
mod stereo98;
use shelves::ShelfScroll;

enum List {
    Albums(Vec<Album>),
    Playlists(Vec<Playlist>),
    Artists(Vec<Artist>),
    Genres(Vec<Genre>),
    Decades(Vec<u16>),
    /// A service's home page.
    Home(crate::provider::HomeFeed),
    /// A mood or genre page of a service, as its shelves.
    Shelves(Vec<crate::provider::Shelf>),
}

impl List {
    fn len(&self) -> usize {
        match self {
            List::Albums(a) => a.len(),
            List::Artists(a) => a.len(),
            List::Playlists(p) => p.len(),
            List::Genres(g) => g.len(),
            List::Decades(d) => d.len(),
            List::Home(feed) => feed.deck_len() + feed.shelves.len(),
            List::Shelves(shelves) => shelves.len(),
        }
    }
}

enum Detail {
    Empty,
    Album(Album, Vec<Track>),
    Playlist(Playlist, Vec<Track>, u32),
    Tracks(SharedString, Vec<Track>),
}

impl Detail {
    fn playlist(playlist: Playlist, songs: Vec<Track>) -> Self {
        let seconds = songs.iter().fold(0u32, |total, s| total.saturating_add(s.duration));
        Self::Playlist(playlist, songs, seconds)
    }

    fn songs(&self) -> &[Track] {
        match self {
            Detail::Album(_, songs) | Detail::Playlist(_, songs, _) | Detail::Tracks(_, songs) => {
                songs
            }
            Detail::Empty => &[],
        }
    }
}

/// The box for naming a playlist: its input, what the name's for, and whether it's been
/// given the keyboard yet.
struct Naming {
    input: Entity<TextInput>,
    purpose: NamingFor,
    focused: bool,
}

enum NamingFor {
    /// A new native playlist, holding these songs.
    New(Vec<Track>),
    /// A new multi-source bucket playlist, holding these songs.
    NewBucket(Vec<Track>),
    Rename(Playlist),
}

#[derive(Clone)]
enum Open {
    Album(AlbumId),
    Playlist(PlaylistId),
    Artist(ArtistId, String),
    Genre(GenreId),
    Decade(u16),
}

/// Home mixes use the provider's playlist IDs, including dynamic mixes.
#[derive(Clone, Debug, PartialEq)]
enum Collection {
    Album(AlbumId),
    Playlist(PlaylistId),
}

impl Collection {
    fn from_card(item: &crate::provider::ShelfItem) -> Option<Self> {
        use crate::provider::ShelfItem;
        match item {
            ShelfItem::Album(a) => Some(Self::Album(a.id.clone())),
            ShelfItem::Playlist(p) => Some(Self::Playlist(p.id.clone())),
            ShelfItem::Artist(_) | ShelfItem::Track(_) => None,
        }
    }

    fn source(&self) -> &SourceId {
        match self {
            Self::Album(id) => id.source(),
            Self::Playlist(id) => id.source(),
        }
    }

    fn load(&self, provider: &dyn Provider) -> Result<(Option<Playlist>, Vec<Track>)> {
        let (playlist, tracks) = match self {
            Self::Album(id) => (None, provider.album(id)?.1),
            Self::Playlist(id) => {
                let (playlist, tracks) = provider.playlist(id)?;
                (Some(playlist), tracks)
            }
        };
        anyhow::ensure!(!tracks.is_empty(), "No playable songs in this collection");
        Ok((playlist, tracks))
    }
}

fn middle_play(
    card: Stateful<Div>,
    collection: Option<Collection>,
    cx: &mut Context<Main>,
) -> Stateful<Div> {
    card.when_some(collection, |d, target| {
        d.on_mouse_down(
            MouseButton::Middle,
            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                this.play_collection(target.clone(), cx);
            }),
        )
    })
}

struct Login {
    server: Entity<TextInput>,
    user: Entity<TextInput>,
    secret: Entity<TextInput>,
    api_key: bool,
    busy: bool,
    error: Option<SharedString>,
    focused: bool,
}

/// The Tidal device-code sign-in, while it waits for approval.
struct TidalLogin {
    code: Option<String>,
    url: Option<String>,
    open: Option<String>,
    error: Option<SharedString>,
    busy: bool,
    cancel: Arc<AtomicBool>,
}

/// The Spotify browser sign-in, while it waits for the account to approve it.
struct SpotifyLogin {
    error: Option<SharedString>,
    busy: bool,
    cancel: Arc<AtomicBool>,
}

/// Sign-in and channel selection state for a YouTube Music Google account.
struct YouTubeLogin {
    seq: u64,
    page: Option<webview::Page>,
    cookies: Option<String>,
    channels: Vec<crate::youtube::Channel>,
    existing_source: Option<SourceId>,
    active_channel: Option<(usize, Option<String>)>,
    error: Option<SharedString>,
    busy: bool,
}

/// Sign-in state for an Apple Music account via embedded WebView.
struct AppleLogin {
    seq: u64,
    page: Option<webview::Page>,
    error: Option<SharedString>,
    busy: bool,
}

/// The tag editor for one album: edit by hand, or fill it in from a MusicBrainz release,
/// then save into the files with lofty.
struct Editor {
    album: Album,
    songs: Vec<Track>,
    /// Album, album artist, year, genre.
    album_inputs: [Entity<TextInput>; 4],
    /// Disc, track, title, artist, per song.
    rows: Vec<[Entity<TextInput>; 4]>,
    /// Each song's fields as they started, so only changes are written.
    before: Vec<tags::Form>,
    // The folder entity is unique to this editor, even when reopening the same album.
    folder: Entity<TextInput>,
    prefix: Entity<TextInput>,
    local: bool,
    lookup: u64,
    mapping: Option<(String, String)>,
    /// Each song's file on this PC, once found.
    files: Vec<Option<PathBuf>>,
    candidates: Vec<musicbrainz::Candidate>,
    /// The MusicBrainz release filled in, and each song's recording on it.
    release: Option<String>,
    recordings: Vec<Option<String>>,
    busy: bool,
    message: SharedString,
}

#[derive(Clone, Copy, PartialEq)]
enum SettingsTab {
    /// Theme and font.
    Appearance,
    /// Lyrics.
    Playback,
    /// Discord.
    Integrations,
    /// Keyboard shortcuts.
    Shortcuts,
    /// What the sidebar lists.
    Interface,
}

/// The settings pane. Its font dropdown lists installed families, and any loaded from a
/// file, filtered as you type.
struct SettingsPane {
    tab: SettingsTab,
    filter: Entity<TextInput>,
    discord_app: Entity<TextInput>,
    lb_url: Entity<TextInput>,
    lb_token: Entity<TextInput>,
    lb_status: SharedString,
    lfm_key: Entity<TextInput>,
    lfm_secret: Entity<TextInput>,
    lfm_pending_token: Option<String>,
    lfm_status: SharedString,
    names: Vec<SharedString>,
    font_menu: bool,
    /// The pointer is on the dropdown's button, whose own click toggles the menu.
    on_font_button: bool,
    message: SharedString,
    /// Where the XRB sliders were drawn, to turn a click into a level.
    default_slider: Rc<Cell<Bounds<Pixels>>>,
    xrb_sliders: [Rc<Cell<Bounds<Pixels>>>; 8],
    aero_sliders: [Rc<Cell<Bounds<Pixels>>>; 3],
}

impl Editor {
    fn new(album: Album, songs: Vec<Track>, local: bool, folder: String, prefix: String, cx: &mut App) -> Self {
        let input = |text: String, cx: &mut App| {
            cx.new(|cx| {
                let mut input = TextInput::new("", false, cx);
                input.set_text(&text, cx);
                input
            })
        };
        let number = |n: Option<u32>| n.map(|n| n.to_string()).unwrap_or_default();
        let album_inputs = [
            input(album.name.clone(), cx),
            input(album.artist.clone(), cx),
            input(album.year.map(|y| y.to_string()).unwrap_or_default(), cx),
            input(album.genre.clone().unwrap_or_default(), cx),
        ];
        let rows: Vec<_> = songs
            .iter()
            .map(|s| {
                [
                    input(number(s.disc_number), cx),
                    input(number(s.track), cx),
                    input(s.title.clone(), cx),
                    input(s.artist.clone(), cx),
                ]
            })
            .collect();
        let folder = input(folder, cx);
        let prefix = input(prefix, cx);
        let count = songs.len();
        let mut editor = Editor {
            album,
            songs,
            album_inputs,
            rows,
            before: Vec::new(),
            folder,
            prefix,
            local,
            lookup: 0,
            mapping: None,
            files: Vec::new(),
            candidates: Vec::new(),
            release: None,
            recordings: vec![None; count],
            busy: false,
            message: SharedString::default(),
        };
        editor.before = (0..count).map(|i| editor.form(i, cx)).collect();
        editor.message = "Confirm the music folder for this server with Enter.".into();
        editor
    }

    fn finish_lookup(
        &mut self,
        session: gpui::EntityId,
        lookup: u64,
        found: Result<Vec<Option<PathBuf>>>,
        cx: &App,
    ) {
        if !self.accepts_lookup(session, lookup, cx) {
            return;
        }
        self.message = match found {
            Ok(files) => {
                let n = files.iter().filter(|f| f.is_some()).count();
                let total = files.len();
                self.files = files;
                if n == total {
                    format!("All {n} files found.")
                } else if n == 0 {
                    "None of the files are there. Check the folder, and in Navidrome turn on \
                     Report Real Path for LARPlayer (Settings, Players) so it says where files really are."
                        .to_string()
                } else {
                    format!("{n} of {total} files found; the others can't be saved.")
                }
            }
            Err(e) => format!("{e:#}"),
        }
        .into();
    }

    fn folders(&self, cx: &App) -> (String, String) {
        (self.folder.read(cx).text().trim().to_owned(), self.prefix.read(cx).text().trim().to_owned())
    }

    fn invalidate_files(&mut self) {
        self.lookup += 1;
        self.files.clear();
        self.mapping = None;
    }

    fn can_save(&self, cx: &App) -> bool {
        !self.busy && self.files.iter().any(Option::is_some)
            && self.mapping.as_ref() == Some(&self.folders(cx))
    }

    fn accepts_lookup(&self, session: gpui::EntityId, lookup: u64, cx: &App) -> bool {
        self.folder.entity_id() == session && self.lookup == lookup
            && self.mapping.as_ref() == Some(&self.folders(cx))
    }

    fn form(&self, i: usize, cx: &App) -> tags::Form {
        let text = |input: &Entity<TextInput>| input.read(cx).text().to_string();
        let [album, album_artist, year, genre] = &self.album_inputs;
        let [disc, track, title, artist] = &self.rows[i];
        tags::Form {
            album: text(album),
            album_artist: text(album_artist),
            year: text(year),
            genre: text(genre),
            disc: text(disc),
            track: text(track),
            title: text(title),
            artist: text(artist),
        }
    }
}

struct Audio {
    _device: rodio::MixerDeviceSink,
    player: Arc<rodio::Player>,
    tap: crate::audio_tap::AudioTap,
    seeking: bool,
    queued_seek: Option<Duration>,
    live: Option<stream::LiveReader>,
}

/// Opens an output sink whose buffer fits the device. rodio's own `open_default_sink`
/// asks for a fixed ~2048-frame buffer, which a Bluetooth output whose range tops out
/// at 960 rejects, leaving the app silent. Ask each device for its supported range and
/// clamp a 20 ms buffer into it instead.
fn open_audio() -> Result<rodio::MixerDeviceSink, String> {
    use rodio::DeviceTrait as _;
    use rodio::cpal::{BufferSize, SupportedBufferSize, traits::HostTrait};

    fn open(device: &rodio::Device) -> Result<rodio::MixerDeviceSink, String> {
        let config = device.default_output_config().map_err(|e| e.to_string())?;
        let buffer = match config.buffer_size() {
            SupportedBufferSize::Range { min, max } => {
                let wanted = (config.sample_rate() / 50).max(1);
                BufferSize::Fixed(wanted.clamp(*min, *max))
            }
            SupportedBufferSize::Unknown => BufferSize::Default,
        };
        rodio::DeviceSinkBuilder::default()
            .with_device(device.clone())
            .with_supported_config(&config)
            .with_buffer_size(buffer)
            .open_stream()
            .map_err(|e| e.to_string())
    }

    let host = rodio::cpal::default_host();
    if let Some(device) = host.default_output_device()
        && let Ok(sink) = open(&device)
    {
        return Ok(sink);
    }
    if let Ok(devices) = host.output_devices() {
        for device in devices {
            if let Ok(sink) = open(&device) {
                return Ok(sink);
            }
        }
    }
    Err("no output device accepted a supported buffer size".to_string())
}

/// A downloaded cover and its two main colours.
#[derive(Clone)]
struct Cover {
    image: Arc<Image>,
    colors: Option<Hsla>,
}

enum CoverState {
    Loading,
    Ready(Cover),
    Retry(u8),
}

impl CoverState {
    fn ready(&self) -> Option<&Cover> {
        if let Self::Ready(cover) = self { Some(cover) } else { None }
    }
}

const MAX_COVERS: usize = 120;

struct CoverEntry {
    state: CoverState,
    used: u64,
}

#[derive(Default)]
struct CoverCache {
    entries: HashMap<(CoverKey, u32), CoverEntry>,
    clock: u64,
}

impl CoverCache {
    fn peek(&self, slot: &(CoverKey, u32)) -> Option<&CoverState> {
        self.entries.get(slot).map(|entry| &entry.state)
    }

    fn touch_state(&mut self, slot: &(CoverKey, u32)) -> Option<&CoverState> {
        let entry = self.entries.get_mut(slot)?;
        self.clock += 1;
        entry.used = self.clock;
        Some(&entry.state)
    }

    fn iter(&self) -> impl Iterator<Item = (&(CoverKey, u32), &CoverState)> {
        self.entries.iter().map(|(slot, entry)| (slot, &entry.state))
    }

    fn insert(&mut self, slot: (CoverKey, u32), state: CoverState, cx: &mut App) {
        self.insert_with(slot, state, MAX_COVERS, |cover| {
            gpui::ImageSource::Image(cover.image).remove_asset(cx);
        });
    }

    fn insert_with(
        &mut self,
        slot: (CoverKey, u32),
        state: CoverState,
        limit: usize,
        mut on_release: impl FnMut(Cover),
    ) {
        self.clock += 1;
        let used = self.clock;
        if let Some(old) = self.entries.insert(slot, CoverEntry { state, used })
            && let CoverState::Ready(cover) = old.state
        {
            Self::release_if_unused(&self.entries, cover, &mut on_release);
        }
        while self.entries.len() > limit {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest)
                && let CoverState::Ready(cover) = removed.state
            {
                Self::release_if_unused(&self.entries, cover, &mut on_release);
            }
        }
    }

    fn retain_ready(&mut self, keep: &[CoverKey], cx: &mut App) {
        self.retain_ready_with(keep, |cover| {
            gpui::ImageSource::Image(cover.image).remove_asset(cx);
        });
    }

    fn retain_ready_with(&mut self, keep: &[CoverKey], on_release: impl FnMut(Cover)) {
        self.retain_entries_with(
            |slot, entry| keep.contains(&slot.0) && entry.state.ready().is_some(),
            on_release,
        );
    }

    fn remove_source(&mut self, source: &SourceId, cx: &mut App) {
        self.retain_entries_with(
            |slot, _| slot.0.source() != source,
            |cover| gpui::ImageSource::Image(cover.image).remove_asset(cx),
        );
    }

    fn retain_entries_with(
        &mut self,
        mut keep: impl FnMut(&(CoverKey, u32), &CoverEntry) -> bool,
        mut on_release: impl FnMut(Cover),
    ) {
        let old = std::mem::take(&mut self.entries);
        let mut dropped = Vec::new();
        for (slot, entry) in old {
            if keep(&slot, &entry) {
                self.entries.insert(slot, entry);
            } else if let CoverState::Ready(cover) = entry.state {
                dropped.push(cover);
            }
        }
        for cover in dropped {
            Self::release_if_unused(&self.entries, cover, &mut on_release);
        }
    }

    fn release_if_unused(
        entries: &HashMap<(CoverKey, u32), CoverEntry>,
        cover: Cover,
        on_release: &mut impl FnMut(Cover),
    ) {
        let id = cover.image.id;
        let still_used = entries
            .values()
            .any(|entry| entry.state.ready().is_some_and(|c| c.image.id == id));
        if !still_used {
            COVER_PIXELS.with_borrow_mut(|cache| cache.remove(id));
            on_release(cover);
        }
    }
}

#[derive(Default)]
struct HomeCache {
    feeds: HashMap<SourceId, crate::provider::HomeFeed>,
    order: Vec<SourceId>,
}

impl HomeCache {
    const LIMIT: usize = 2;

    fn touch(&mut self, source: &SourceId) {
        self.order.retain(|id| id != source);
        self.order.push(source.clone());
    }

    fn get(&mut self, source: &SourceId) -> Option<&crate::provider::HomeFeed> {
        if self.feeds.contains_key(source) {
            self.touch(source);
        }
        self.feeds.get(source)
    }

    fn peek(&self, source: &SourceId) -> Option<&crate::provider::HomeFeed> {
        self.feeds.get(source)
    }

    fn get_mut(&mut self, source: &SourceId) -> Option<&mut crate::provider::HomeFeed> {
        self.feeds.get_mut(source)
    }

    fn insert(&mut self, source: SourceId, feed: crate::provider::HomeFeed) {
        self.touch(&source);
        self.feeds.insert(source, feed);
        while self.order.len() > Self::LIMIT {
            let evicted = self.order.remove(0);
            self.feeds.remove(&evicted);
        }
    }

    fn remove(&mut self, source: &SourceId) {
        self.order.retain(|id| id != source);
        self.feeds.remove(source);
    }
}

#[derive(Default)]
struct LyricsCache {
    entries: HashMap<TrackId, Option<Option<Arc<crate::lyrics::Lyrics>>>>,
    order: Vec<TrackId>,
}

impl LyricsCache {
    const LIMIT: usize = 32;

    fn get(&mut self, id: &TrackId) -> Option<Option<Option<Arc<crate::lyrics::Lyrics>>>> {
        let found = self.entries.get(id)?.clone();
        self.order.retain(|k| k != id);
        self.order.push(id.clone());
        Some(found)
    }

    fn insert(&mut self, id: TrackId, value: Option<Option<Arc<crate::lyrics::Lyrics>>>) {
        self.order.retain(|k| k != &id);
        self.order.push(id.clone());
        self.entries.insert(id, value);
        while self.order.len() > Self::LIMIT {
            let evicted = self.order.remove(0);
            self.entries.remove(&evicted);
        }
    }
}

#[derive(Default)]
enum Prefetch {
    #[default]
    None,
    Opening(TrackId),
    Ready(TrackId, Decoded),
}

#[derive(Default)]
struct ListeningTime {
    heard: Duration,
    last: Option<(Duration, Instant)>,
}

impl ListeningTime {
    fn observe(&mut self, pos: Duration, now: Instant) {
        if let Some((prev, at)) = self.last.replace((pos, now)) {
            let delta = pos.saturating_sub(prev);
            // Allow for coarse position reports, but discard unexpected seeks.
            if delta <= now.duration_since(at) + Duration::from_millis(500) {
                self.heard += delta;
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum LibraryField {
    Song(TrackId),
    Album(AlbumId),
    Rating(AlbumId),
}

impl LibraryField {
    fn source(&self) -> &SourceId {
        match self {
            Self::Song(id) => id.source(),
            Self::Album(id) | Self::Rating(id) => id.source(),
        }
    }

    fn write(&self, p: &dyn Provider, value: u8) -> Result<()> {
        match self {
            Self::Song(id) => p.set_starred(ItemRef::Track(id), value != 0),
            Self::Album(id) => p.set_starred(ItemRef::Album(id), value != 0),
            Self::Rating(id) => p.set_rating(id, value),
        }
    }

    fn matches(&self, detail: &Detail) -> bool {
        match self {
            Self::Song(id) => detail.songs().iter().any(|s| s.id == *id),
            Self::Album(id) | Self::Rating(id) =>
                matches!(detail, Detail::Album(a, _) if a.id == *id),
        }
    }

    fn update_album(&self, a: &mut Album, value: u8) {
        match self {
            Self::Album(id) if a.id == *id => a.starred = (value != 0).then(String::new),
            Self::Rating(id) if a.id == *id => a.user_rating = value,
            _ => {}
        }
    }

    fn update_detail(&self, detail: &mut Detail, value: u8) {
        if let Detail::Album(album, _) = detail {
            self.update_album(album, value);
        }
        if let Self::Song(id) = self
            && let Detail::Album(_, rows) | Detail::Playlist(_, rows, _) | Detail::Tracks(_, rows) = detail
        {
            for song in rows.iter_mut().filter(|s| s.id == *id) {
                song.starred = (value != 0).then(String::new);
            }
        }
    }
}

struct Main {
    pending_edits: HashMap<LibraryField, u8>,
    failed_edit: Option<(LibraryField, u8)>,
    #[cfg(target_os = "macos")]
    media: crate::mac_media::Controls,
    #[cfg(windows)]
    media: crate::win_media::Controls,
    /// The Now Playing lyrics pane's Core Animation view over GPUI's view (macOS).
    #[cfg(target_os = "macos")]
    lyrics_overlay: Option<Rc<std::cell::RefCell<crate::mac_lyrics::LyricsOverlay>>>,
    focus: FocusHandle,
    sources: Sources,
    /// What the window waits on with nothing else to show: the stored sources being read
    /// from the Keychain, or a new local library being scanned.
    connecting: Option<&'static str>,
    /// Which loads are still wanted; bumped whenever the visible source changes.
    source_epoch: u64,
    /// Whether the source menu is open.
    source_menu_open: bool,
    /// A source awaiting confirmation before being removed from config and credentials.
    confirm_remove_source: Option<SourceId>,
    /// The pointer is over the source button, so its own click may close the menu.
    on_source_button: bool,
    login: Option<Login>,
    /// The add-to-playlist menu: the songs it adds, and where it opened.
    playlist_menu: Option<(Vec<Track>, gpui::Point<Pixels>)>,
    /// The source's playlists, for that menu.
    playlists: Vec<Playlist>,
    playlist_menu_seq: u64,
    playlist_notice: Option<SharedString>,
    playlist_busy: bool,
    /// Multi-source bucket playlists stored locally.
    buckets: crate::buckets::BucketsStore,
    /// Federated search inside an open bucket playlist.
    bucket_search: Entity<TextInput>,
    bucket_search_results: Vec<(Track, bool)>,
    bucket_search_seq: u64,
    bucket_searching: bool,
    bucket_search_yt_videos: bool,
    /// YouTube Music video hits returned alongside songs in `View::Search`.
    search_videos: Vec<Track>,
    /// Naming a playlist, new or renamed.
    naming: Option<Naming>,
    /// When Delete was first pressed on the open playlist: a second press soon after
    /// deletes it.
    delete_armed: Option<Instant>,
    /// No source is usable: the window shows the source picker.
    welcome: bool,
    tidal_login: Option<TidalLogin>,
    spotify_login: Option<SpotifyLogin>,
    youtube_login: Option<YouTubeLogin>,
    youtube_login_seq: u64,
    apple_login: Option<AppleLogin>,
    apple_login_seq: u64,
    /// Spotify's own player, once a song has needed it, and the screen that sets it up.
    soloist: Option<soloist::Soloist>,
    soloist_setup: Option<soloist::SoloistSetup>,
    /// The current song plays there rather than on `audio`.
    remote: bool,
    /// The account that needs it set up to play the song `play_error` is about.
    soloist_offer: Option<SourceId>,
    /// The set-up screen has opened by itself once, so a refused song doesn't keep opening it.
    soloist_asked: bool,
    /// A newer release than this copy, what's being done about it, and how that's gone.
    update: Option<crate::update::Release>,
    updating: bool,
    update_note: SharedString,
    /// The search page left for an artist's, to come back to.
    search_page: Option<(List, Detail, SharedString, SharedString)>,
    /// A provider sign-in's thread, Tidal or Spotify, until it answers.
    login_poll: Option<std::sync::mpsc::Receiver<Result<(config::SourceConfig, String), String>>>,
    search: Entity<TextInput>,
    search_seq: usize,
    view: View,
    /// Where Now Playing returns to when you open an album from it.
    browse_view: View,
    list: List,
    list_title: SharedString,
    /// Where the list's back button goes, after opening an artist or genre.
    back: Option<View>,
    /// Drops results from a list request that a newer one replaced.
    list_seq: usize,
    detail_seq: usize,
    /// Ignore a slow collection or radio response after a newer play request.
    play_seq: usize,
    settings_save: Option<gpui::Task<()>>,
    station_seq: usize,
    track_scroll: gpui::UniformListScrollHandle,
    list_scroll: gpui::UniformListScrollHandle,
    settings_scroll: gpui::ScrollHandle,
    sidebar_scroll: gpui::ScrollHandle,
    history: HashMap<SourceId, navigation::History>,
    detail: Detail,
    status: SharedString,
    covers: CoverCache,
    /// The window's scale factor at its last render, for the size covers are prepared at.
    scale: f32,
    /// Gallery mode: an album is open as its own page over the gallery.
    album_page: bool,
    /// Gallery mode, Loved and Search: the Tracks tab instead of the albums.
    show_tracks: bool,
    saved_results: Option<(Detail, gpui::UniformListScrollHandle, bool, SharedString)>,
    gallery_scroll: UniformListScrollHandle,
    /// The Home page: its scroll, sideways rows (Quick picks first),
    /// and the last feed per source, shown at once while a fresh one loads.
    home_scroll: gpui::ScrollHandle,
    shelf_scrolls: Vec<ShelfScroll>,
    home_cache: HomeCache,
    /// The window's colours, blending towards the current album's.
    backdrop: Backdrop,
    /// The cover the backdrop last saw asked for, and since when: while a new cover's
    /// colours load, the backdrop holds what it shows.
    backdrop_asked: (Option<BackdropKey>, Instant),
    /// The album last asked to open: until it's loaded, the page still holds the one before,
    /// whose colours the backdrop mustn't take up again.
    opening: Option<AlbumId>,
    /// The clock the backdrop drifts by.
    started: Instant,
    /// The album's accent this frame, for bars and highlights (LARPlayer's pink with no album).
    accent: Rgba,
    /// Playback as the player bar and Now Playing last drew it: the song, the whole
    /// second its clock and bar are on, whether it's playing, whether it's loading and what
    /// that's waiting for.
    playback_last: (Option<TrackId>, u64, bool, bool, Option<&'static str>),
    /// The slider being dragged: what a move does with the pointer's x. A drag follows the
    /// pointer anywhere in the window until the button's let go, so passing over another
    /// slider doesn't move that one.
    drag: Option<Rc<dyn Fn(&mut Main, gpui::Point<Pixels>, &mut Context<Main>)>>,
    /// The drag under way is the sidebar's edge, saved when it's let go.
    sidebar_dragged: bool,
    /// The sidebar sliding to a new state: from what width, to what, since when; the
    /// state it last showed, and the width it was last drawn at.
    sidebar_slide: Option<(f32, f32, Instant)>,
    sidebar_last: Option<SidebarMode>,
    sidebar_drawn: f32,
    /// The shortcut waiting for its new key, and what happened to the last one changed.
    capturing: Option<&'static str>,
    shortcut_note: SharedString,
    /// Lyrics by song: `None` while they're looked for, then what was found.
    lyrics: LyricsCache,
    lyrics_scroll: gpui::ScrollHandle,
    lyrics_motion: LyricsMotion,
    /// Now Playing's divider while it's dragged: where the drag started (window x) and the
    /// song column's width then.
    split_drag: Option<(f32, f32)>,
    /// Last user scroll/drag timestamp per overlay scrollbar id so inactive thumbs auto-hide.
    scroll_active: HashMap<&'static str, Instant>,
    /// Now Playing's song column as last laid out: its height, and the cover and song's.
    np_heights: Rc<Cell<(f32, f32)>>,
    visualizer_bounds: Rc<Cell<Bounds<Pixels>>>,
    particles: Rc<std::cell::RefCell<crate::particles::State>>,
    /// The song column easing between the next songs under it (0) and the song centred
    /// alone (1): from, to, and when it set off.
    np_lift: Option<(f32, f32, Instant)>,
    /// The tag editor, while it's open for an album.
    editor: Option<Editor>,
    /// The settings pane, while it's open.
    settings_pane: Option<SettingsPane>,
    queue: Queue,
    audio: Option<Audio>,
    /// Track being downloaded to play now. A newer request supersedes it.
    loading: Option<TrackId>,
    /// Why the current song isn't playing, shown under its title in the player bar.
    play_error: Option<SharedString>,
    /// The next track, opened ahead of time.
    prefetch: Prefetch,
    /// Next track already queued on the audio device (gapless).
    appended: Option<TrackId>,
    listening: ListeningTime,
    scrobbled: bool,
    track_started_at: u64,
    settings: Settings,
    /// Volume to go back to when unmuting.
    unmuted: f32,
    /// Where the volume slider was drawn, to turn a click into a level.
    volume_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The seek bar's bounds, and where it's being dragged to (a share of the song): the
    /// bar and time follow the drag, and the song seeks there when it's let go.
    seek_bounds: Rc<Cell<Bounds<Pixels>>>,
    scrub: Option<f32>,
    tap: crate::audio_tap::AudioTap,
}

impl Drop for Main {
    fn drop(&mut self) {
        if self.settings_save.is_some() {
            let _ = self.settings.save();
        }
    }
}

impl Main {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.on_focus_out(&focus, window, |this, _, _, cx| {
            this.cancel_capture(cx);
        }).detach();
        let search = cx.new(|cx| TextInput::new("Search", false, cx));
        cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            this.on_search(event, cx)
        })
        .detach();
        let mut status = SharedString::default();
        let tap = crate::audio_tap::AudioTap::new();
        let audio = match open_audio() {
            Ok(device) => {
                let player = rodio::Player::connect_new(device.mixer());
                Some(Audio {
                    _device: device,
                    player: Arc::new(player),
                    tap: tap.clone(),
                    seeking: false,
                    queued_seek: None,
                    live: None,
                })
            }
            Err(e) => {
                status = format!("No audio output: {e}").into();
                None
            }
        };
        #[cfg(any(target_os = "macos", windows))]
        let media = {
            #[cfg(target_os = "macos")]
            let (controls, mut commands) = crate::mac_media::Controls::new();
            #[cfg(windows)]
            let (controls, mut commands) = crate::win_media::Controls::new(window);
            cx.spawn(async move |this, cx| {
                while let Some(command) = commands.recv().await {
                    if this
                        .update(cx, |this, cx| this.media_command(command, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
            controls
        };
        // Player clock: end of track, gapless hand-off, play counting, progress.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this
                    .update(cx, |this, cx| {
                        this.tick(cx);
                        #[cfg(any(target_os = "macos", windows))]
                        this.sync_media();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let bucket_search = cx.new(|cx| TextInput::new("Search enabled sources to add…", false, cx));
        cx.subscribe(&bucket_search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Submit) {
                this.run_bucket_search(cx);
            }
        })
        .detach();
        let mut this = Self {
            #[cfg(any(target_os = "macos", windows))]
            media,
            #[cfg(target_os = "macos")]
            lyrics_overlay: None,
            focus,
            sources: Sources::load_configs(),
            connecting: None,
            source_epoch: 0,
            source_menu_open: false,
            confirm_remove_source: None,
            on_source_button: false,
            login: None,
            playlist_menu: None,
            playlists: Vec::new(),
            playlist_menu_seq: 0,
            playlist_notice: None,
            playlist_busy: false,
            buckets: crate::buckets::BucketsStore::load(),
            bucket_search,
            bucket_search_results: Vec::new(),
            bucket_search_seq: 0,
            bucket_searching: false,
            bucket_search_yt_videos: false,
            search_videos: Vec::new(),
            naming: None,
            delete_armed: None,
            welcome: false,
            tidal_login: None,
            spotify_login: None,
            youtube_login: None,
            youtube_login_seq: 0,
            apple_login: None,
            apple_login_seq: 0,
            soloist: None,
            soloist_setup: None,
            remote: false,
            soloist_offer: None,
            soloist_asked: false,
            update: None,
            updating: false,
            update_note: SharedString::default(),
            search_page: None,
            login_poll: None,
            search,
            search_seq: 0,
            view: View::Home,
            browse_view: View::Home,
            list: List::Albums(Vec::new()),
            list_title: SharedString::default(),
            back: None,
            list_seq: 0,
            detail_seq: 0,
            play_seq: 0,
            settings_save: None,
            station_seq: 0,
            track_scroll: gpui::UniformListScrollHandle::new(),
            list_scroll: gpui::UniformListScrollHandle::new(),
            settings_scroll: gpui::ScrollHandle::new(),
            sidebar_scroll: gpui::ScrollHandle::new(),
            history: HashMap::new(),
            detail: Detail::Empty,
            status,
            covers: CoverCache::default(),
            scale: 1.,
            queue: Queue::default(),
            audio,
            loading: None,
            play_error: None,
            prefetch: Prefetch::None,
            appended: None,
            listening: ListeningTime::default(),
            scrobbled: false,
            track_started_at: 0,
            settings: {
                let mut s = Settings::load();
                if std::env::var_os("LARPLAYER_STEREO98").is_some() {
                    s.theme = Theme::Stereo98;
                }
                s
            },
            unmuted: 1.0,
            volume_bounds: Rc::default(),
            seek_bounds: Rc::default(),
            scrub: None,
            album_page: false,
            show_tracks: false,
            pending_edits: HashMap::new(),
            failed_edit: None,
            saved_results: None,
            gallery_scroll: UniformListScrollHandle::new(),
            home_scroll: gpui::ScrollHandle::new(),
            shelf_scrolls: Vec::new(),
            home_cache: HomeCache::default(),
            backdrop: {
                let blank = palette::neutral(&palette::scene(rgb(BG).into(), 0));
                Backdrop {
                    from: blank,
                    to: blank,
                    since: Instant::now() - Backdrop::BLEND,
                    aim: (None, false),
                }
            },
            editor: None,
            settings_pane: None,
            backdrop_asked: (None, Instant::now()),
            opening: None,
            started: Instant::now(),
            accent: palette::ACCENT,
            playback_last: (None, 0, false, false, None),
            drag: None,
            sidebar_dragged: false,
            sidebar_slide: None,
            sidebar_last: None,
            sidebar_drawn: 0.,
            capturing: None,
            shortcut_note: SharedString::default(),
            lyrics: LyricsCache::default(),
            lyrics_scroll: gpui::ScrollHandle::new(),
            lyrics_motion: LyricsMotion::default(),
            split_drag: None,
            scroll_active: HashMap::new(),
            np_heights: Rc::default(),
            visualizer_bounds: Rc::default(),
            particles: Rc::new(std::cell::RefCell::new(crate::particles::State::new(
                config::ParticleShape::default(),
            ))),
            np_lift: None,
            tap,
        };
        if let Err(e) = cx.text_system().add_fonts(vec![
            std::borrow::Cow::Borrowed(DEFAULT_FONT_DATA),
            std::borrow::Cow::Borrowed(STEREO98_FONT_DATA),
        ]) {
            eprintln!("default fonts: {e:#}");
        }
        if !this.settings.font_file.is_empty()
            && let Err(e) = add_font_file(Path::new(&this.settings.font_file), cx)
        {
            this.status = format!("Couldn't load {}: {e:#}", this.settings.font_file).into();
        }
        this.queue.repeat = this.settings.repeat;
        this.queue.set_shuffle(this.settings.shuffle);
        this.apply_volume();
        scrobble::flush(&this.settings.scrobble);
        #[cfg(all(windows, test))]
        if screenshots::POSITION.get().is_some() {
            screenshots::prepare(&mut this, cx);
            return this;
        }
        if this.settings.check_updates {
            this.check_for_update(false, cx);
        }
        if this.sources.has_configs() {
            this.connecting = Some("Connecting…");
            this.connect_sources(cx);
        } else {
            this.show_welcome(cx);
            if this.sources.incomplete() {
                this.status = "Couldn't read your saved accounts. Sign in again: the old list is kept beside config.json.".into();
            }
        }
        this
    }

    // ---- Connecting ----

    /// Reads the stored sources off the UI thread, so a Keychain prompt no longer blocks
    /// the window from opening.
    fn connect_sources(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let sources = cx.background_spawn(async move { Sources::load() }).await;
            this.update(cx, |this, cx| {
                this.sources = sources;
                this.connecting = None;
                if this.sources.active().is_some() {
                    this.connected(cx);
                } else {
                    let problem = this
                        .sources
                        .list()
                        .into_iter()
                        .find_map(|info| info.problem);
                    this.show_login(problem.map(Into::into), cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn close_source_menu(&mut self) {
        self.source_menu_open = false;
        self.confirm_remove_source = None;
    }

    /// The first-run / add-source picker: which kind of source to set up.
    fn show_welcome(&mut self, cx: &mut Context<Self>) {
        self.close_source_menu();
        self.login = None;
        self.welcome = true;
        self.status = SharedString::default();
        cx.notify();
    }

    /// Asks for a music folder, scans it, and adds it as a local library.
    fn pick_local_folder(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Use this folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(folder) = paths.into_iter().next() else {
                return;
            };
            let Ok(mut sources) = this.update(cx, |this, cx| {
                this.connecting = Some("Scanning your music folder…");
                cx.notify();
                this.sources.clone()
            }) else {
                return;
            };
            let result = cx
                .background_spawn(async move { sources.add_local(&folder).map(|_| sources) })
                .await;
            this.update(cx, |this, cx| {
                this.connecting = None;
                match result {
                    Ok(sources) => {
                        this.sources = sources;
                        this.connected(cx);
                    }
                    Err(e) => this.status = format!("Couldn't add the folder: {e:#}").into(),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Re-reads the active source's library, then shows it again.
    fn rescan(&mut self, cx: &mut Context<Self>) {
        let Some(provider) = self.sources.active() else {
            return;
        };
        let page = (self.source_epoch, self.list_seq, self.detail_seq, self.view);
        let wait_for_scan = provider.kind() == crate::provider::SourceKind::Local;
        self.status = if wait_for_scan { "Rescanning…" } else { "Refreshing library…" }.into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    provider.refresh_library()?;
                    if wait_for_scan {
                        while provider.scanning()? {
                            std::thread::sleep(Duration::from_millis(500));
                        }
                    }
                    anyhow::Ok(())
                })
                .await;
            this.update(cx, |this, cx| {
                if page != (this.source_epoch, this.list_seq, this.detail_seq, this.view) {
                    return;
                }
                this.status = match result {
                    Ok(()) => {
                        this.select(this.view, cx);
                        "Library refreshed.".into()
                    }
                    Err(e) => format!("Couldn't refresh library: {e:#}").into(),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn show_login(&mut self, error: Option<SharedString>, cx: &mut Context<Self>) {
        let saved = self.sources.prefill();
        self.show_login_form(saved, error, cx);
    }

    /// Opens the login form for one stored source, so an unavailable one can be repaired.
    fn show_login_for(&mut self, id: &SourceId, cx: &mut Context<Self>) {
        let saved = self.sources.prefill_for(id);
        self.show_login_form(saved, None, cx);
    }

    fn show_login_form(
        &mut self,
        saved: Option<(String, String, bool)>,
        error: Option<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.discard_login();
        let server = cx.new(|cx| TextInput::new("music.example.com", false, cx));
        let user = cx.new(|cx| TextInput::new("username", false, cx));
        let secret = cx.new(|cx| TextInput::new("", true, cx));
        for input in [&server, &user, &secret] {
            cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Submit) {
                    this.connect(cx);
                }
            })
            .detach();
        }
        if let Some((server_text, user_text, _)) = &saved {
            server.update(cx, |i, cx| i.set_text(server_text, cx));
            user.update(cx, |i, cx| i.set_text(user_text, cx));
        }
        let api_key = saved.as_ref().is_some_and(|(_, _, api_key)| *api_key);
        self.welcome = false;
        self.login = Some(Login {
            server,
            user,
            secret,
            api_key,
            busy: false,
            error,
            focused: false,
        });
        cx.notify();
    }

    /// Dropping the receiver discards even a successful result waiting to be applied.
    fn discard_login(&mut self) {
        self.login_poll = None;
        if let Some(login) = self.tidal_login.take() {
            login.cancel.store(true, Ordering::Release);
        }
        if let Some(login) = self.spotify_login.take() {
            login.cancel.store(true, Ordering::Release);
            crate::spotify::cancel_login();
        }
        self.youtube_login = None;
        self.apple_login = None;
    }

    /// Starts the Tidal device flow and waits for approval off the UI thread.
    fn start_tidal_login(&mut self, cx: &mut Context<Self>) {
        self.discard_login();
        self.login = None;
        self.welcome = false;
        let cancel = Arc::new(AtomicBool::new(false));
        self.tidal_login = Some(TidalLogin {
            code: None,
            url: None,
            open: None,
            error: None,
            busy: true,
            cancel: cancel.clone(),
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let begun = cx
                .background_spawn(async move { crate::tidal::begin_auth() })
                .await;
            if cancel.load(Ordering::Acquire) { return; }
            let device = match begun {
                Ok(device) => device,
                Err(error) => {
                    this.update(cx, |this, cx| {
                        if let Some(login) = &mut this.tidal_login {
                            login.error = Some(format!("{error:#}").into());
                            login.busy = false;
                        }
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };
            let (code, url, open) = (device.code.clone(), device.url.clone(), device.open.clone());
            this.update(cx, |this, cx| {
                if let Some(login) = &mut this.tidal_login {
                    login.code = Some(code);
                    login.url = Some(url);
                    login.open = Some(open);
                }
                cx.notify();
            })
            .ok();
            // The poll sleeps between requests, so it gets its own thread rather than
            // holding one of the UI's background workers for minutes.
            let (sender, receiver) = std::sync::mpsc::channel();
            this.update(cx, |this, _| this.login_poll = Some(receiver))
                .ok();
            std::thread::spawn(move || {
                let result = (|| -> anyhow::Result<_> {
                    let session = crate::tidal::poll_auth(&device, &cancel)?;
                    if cancel.load(Ordering::Relaxed) {
                        anyhow::bail!("cancelled");
                    }
                    let secret = serde_json::to_string(&session.credentials)?;
                    let mut config = crate::config::SourceConfig::new(
                        crate::provider::SourceKind::Tidal,
                        crate::tidal::SERVER,
                        &session.username,
                        false,
                    );
                    if let Some(name) = session.display_name {
                        config = config.with_label(name);
                    }
                    Ok((config, secret))
                })()
                .map_err(|error| format!("{error:#}"));
                sender.send(result).ok();
            });
        })
        .detach();
    }

    /// Applies a provider sign-in once its thread answers.
    fn drain_login_poll(&mut self, cx: &mut Context<Self>) {
        let Some(receiver) = &self.login_poll else {
            return;
        };
        match receiver.try_recv() {
            Ok(result) => {
                self.login_poll = None;
                let committed = result.and_then(|(config, secret)| {
                    let current = match config.kind {
                        crate::provider::SourceKind::Tidal => self.tidal_login.is_some(),
                        crate::provider::SourceKind::Spotify => self.spotify_login.is_some(),
                        _ => false,
                    };
                    if !current { return Err("Sign-in was cancelled".to_owned()); }
                    self.sources.accept_login(config, secret).map_err(|e| format!("{e:#}"))
                });
                match committed {
                    Ok(()) => {
                        self.tidal_login = None;
                        self.spotify_login = None;
                        self.connected(cx);
                    }
                    Err(error) => {
                        if let Some(login) = &mut self.tidal_login {
                            login.error = Some(error.clone().into());
                            login.busy = false;
                        }
                        if let Some(login) = &mut self.spotify_login {
                            login.error = Some(error.into());
                            login.busy = false;
                        }
                        cx.notify();
                    }
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.login_poll = None;
                if let Some(login) = &mut self.tidal_login {
                    login.error = Some("the Tidal sign-in stopped".into());
                    login.busy = false;
                }
                if let Some(login) = &mut self.spotify_login {
                    login.error = Some("the Spotify sign-in stopped".into());
                    login.busy = false;
                }
                cx.notify();
            }
        }
    }

    fn cancel_tidal_login(&mut self, cx: &mut Context<Self>) {
        self.discard_login();
        if self.sources.active().is_some() {
            self.select(self.view, cx);
        } else {
            self.show_welcome(cx);
        }
        cx.notify();
    }

    /// Starts the Spotify browser sign-in on its own thread.
    fn start_spotify_login(&mut self, cx: &mut Context<Self>) {
        self.discard_login();
        self.login = None;
        self.welcome = false;
        let cancel = Arc::new(AtomicBool::new(false));
        self.spotify_login = Some(SpotifyLogin {
            error: None,
            busy: true,
            cancel: cancel.clone(),
        });
        let (sender, receiver) = std::sync::mpsc::channel();
        self.login_poll = Some(receiver);
        cx.notify();
        std::thread::spawn(move || {
            let result = (|| -> anyhow::Result<_> {
                let info = crate::spotify::sign_in()?;
                if cancel.load(Ordering::Relaxed) {
                    anyhow::bail!("cancelled");
                }
                let mut config = crate::config::SourceConfig::new(
                    crate::provider::SourceKind::Spotify,
                    crate::spotify::SERVER,
                    &info.username,
                    false,
                );
                if let Some(name) = info.display_name {
                    config = config.with_label(name);
                }
                Ok((config, info.grant))
            })()
            .map_err(|error| format!("{error:#}"));
            sender.send(result).ok();
        });
    }

    /// Opens Sonora's native ephemeral WebView for Google sign-in, then discovers the
    /// account's YouTube channels so the listener can pick a parent or Brand channel.
    fn start_youtube_login(&mut self, cx: &mut Context<Self>) {
        self.close_source_menu();
        self.discard_login();
        self.login = None;
        self.welcome = false;
        self.youtube_login_seq += 1;
        let seq = self.youtube_login_seq;
        self.youtube_login = Some(YouTubeLogin {
            seq,
            page: None,
            cookies: None,
            channels: Vec::new(),
            existing_source: None,
            active_channel: None,
            error: None,
            busy: true,
        });
        #[cfg(target_os = "windows")]
        {
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_spawn(async move {
                        let cookies = crate::youtube_webview::sign_in_interactive()?;
                        let channels = crate::youtube::discover_channels(&cookies)?;
                        Ok::<_, anyhow::Error>((cookies, channels))
                    })
                    .await;
                this.update(cx, |this, cx| {
                    let Some(login) = this.youtube_login.as_mut().filter(|l| l.seq == seq) else {
                        return;
                    };
                    match result {
                        Ok((cookies, channels)) => {
                            let single = channels.len() == 1 && login.existing_source.is_none();
                            let first = channels[0].clone();
                            login.cookies = Some(cookies);
                            login.channels = channels;
                            if single {
                                this.finish_youtube_channel(first, cx);
                            } else {
                                login.busy = false;
                                cx.notify();
                            }
                        }
                        Err(error) => {
                            login.busy = false;
                            login.error = Some(format!("{error:#}").into());
                            cx.notify();
                        }
                    }
                })
                .ok();
            })
            .detach();
        }
        #[cfg(not(target_os = "windows"))]
        match webview::Page::open(webview::Target {
            url: crate::youtube::LOGIN_URL.to_owned(),
            landing: "music.youtube.com".to_owned(),
            domain: "youtube.com".to_owned(),
            proof: vec!["SAPISID".to_owned(), "__Secure-3PAPISID".to_owned()],
            title: "Sign in to YouTube Music".to_owned(),
            agent: None,
            script: None,
            style: None,
            shown: true,
            sign_in: true,
        }) {
            Ok(page) => {
                if let Some(login) = &mut self.youtube_login {
                    login.page = Some(page);
                    login.busy = false;
                }
            }
            Err(error) => {
                if let Some(login) = &mut self.youtube_login {
                    login.error = Some(format!("Couldn't open sign-in: {error:#}").into());
                    login.busy = false;
                }
            }
        }
        cx.notify();
    }

    /// Opens the YouTube channel chooser for an already signed-in source so the listener can
    /// switch between parent and Brand channels without re-opening Google's login window.
    fn start_youtube_channel_switch(&mut self, source_id: SourceId, cx: &mut Context<Self>) {
        let Some(config) = self.sources.config_for(&source_id).cloned() else {
            return;
        };
        self.close_source_menu();
        self.discard_login();
        self.login = None;
        self.welcome = false;
        self.youtube_login_seq += 1;
        let seq = self.youtube_login_seq;
        self.youtube_login = Some(YouTubeLogin {
            seq,
            page: None,
            cookies: None,
            channels: Vec::new(),
            existing_source: Some(source_id.clone()),
            active_channel: None,
            error: None,
            busy: true,
        });
        cx.notify();
        let lookup_id = source_id;
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    let secret = config.secret()?;
                    let session = crate::youtube::StoredSession::parse(&secret)?;
                    let channels = match crate::youtube::discover_channels_for(
                        Some(&lookup_id),
                        &session.cookies,
                    ) {
                        Ok(channels) => channels,
                        Err(_) if !session.channels.is_empty() => session.channels,
                        Err(error) => return Err(error),
                    };
                    anyhow::Ok((
                        session.cookies,
                        channels,
                        (session.authuser, session.page_id),
                    ))
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(login) = this.youtube_login.as_mut().filter(|l| l.seq == seq) else {
                    return;
                };
                login.busy = false;
                match loaded {
                    Ok((cookies, channels, active)) => {
                        login.cookies = Some(cookies);
                        login.channels = channels;
                        login.active_channel = Some(active);
                    }
                    Err(error) => {
                        login.error = Some(format!("{error:#}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn poll_youtube_login(&mut self, cx: &mut Context<Self>) {
        let (seq, polled) = {
            let Some(login) = &mut self.youtube_login else {
                return;
            };
            let Some(page) = &mut login.page else {
                return;
            };
            (login.seq, page.poll())
        };
        match polled {
            webview::Poll::Pending => {}
            webview::Poll::Closed => {
                if let Some(login) = &mut self.youtube_login {
                    login.page = None;
                    login.error =
                        Some("Sign-in window closed before Google finished signing in.".into());
                    cx.notify();
                }
            }
            webview::Poll::Cookies(cookies) => {
                let cookies = match crate::youtube::validate_cookies(&cookies) {
                    Ok(cookies) => cookies,
                    Err(error) => {
                        if let Some(login) = &mut self.youtube_login {
                            login.page = None;
                            login.error = Some(format!("Sign-in failed: {error:#}").into());
                            login.busy = false;
                            cx.notify();
                        }
                        return;
                    }
                };
                if let Some(login) = &mut self.youtube_login {
                    login.page = None;
                    login.busy = true;
                    login.error = None;
                }
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let discovered = cx
                        .background_spawn(async move {
                            crate::youtube::discover_channels(&cookies).map(|ch| (cookies, ch))
                        })
                        .await;
                    this.update(cx, |this, cx| {
                        let Some(login) = this.youtube_login.as_mut().filter(|l| l.seq == seq) else {
                            return;
                        };
                        match discovered {
                            Ok((cookies, channels)) => {
                                let single = channels.len() == 1 && login.existing_source.is_none();
                                let first = channels[0].clone();
                                login.cookies = Some(cookies);
                                login.channels = channels;
                                if single {
                                    this.finish_youtube_channel(first, cx);
                                } else {
                                    login.busy = false;
                                    cx.notify();
                                }
                            }
                            Err(error) => {
                                login.busy = false;
                                login.error = Some(format!("{error:#}").into());
                                cx.notify();
                            }
                        }
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    fn finish_youtube_channel(&mut self, channel: crate::youtube::Channel, cx: &mut Context<Self>) {
        let Some(login) = &mut self.youtube_login else {
            return;
        };
        let Some(cookies) = login.cookies.clone() else {
            login.error = Some("Sign-in cookies are missing; cancel and try again.".into());
            login.busy = false;
            cx.notify();
            return;
        };
        let seq = login.seq;
        let channels = login.channels.clone();
        let existing = login.existing_source.clone();
        let session = crate::youtube::StoredSession::for_channel(cookies, &channel, channels);
        let secret = match session.encode() {
            Ok(secret) => secret,
            Err(error) => {
                login.error = Some(format!("{error:#}").into());
                login.busy = false;
                cx.notify();
                return;
            }
        };
        let is_new_login = existing.is_none();
        let verify_config = existing
            .as_ref()
            .and_then(|id| self.sources.config_for(id).cloned())
            .map(|c| c.with_label(channel.name.clone()))
            .unwrap_or_else(|| {
                let mut config = channel.source_config();
                config.id =
                    self.sources
                        .unique_source_id(config.kind, &config.server, &config.user);
                config
            });
        login.busy = true;
        login.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let verified = {
                let config = verify_config.clone();
                let secret = secret.clone();
                cx.background_spawn(async move {
                    let provider = if is_new_login {
                        crate::youtube::YouTubeProvider::new_signed_in(&config, &secret)?
                    } else {
                        crate::youtube::YouTubeProvider::new(&config, &secret)?
                    };
                    provider.ping()?;
                    anyhow::Ok(Arc::new(provider) as Arc<dyn crate::provider::Provider>)
                })
                .await
            };
            this.update(cx, |this, cx| {
                let Some(login) = this.youtube_login.as_mut().filter(|l| l.seq == seq) else {
                    return;
                };
                let provider = match verified {
                    Ok(provider) => provider,
                    Err(error) => {
                        login.busy = false;
                        login.error = Some(format!("{error:#}").into());
                        cx.notify();
                        return;
                    }
                };
                if let Some(id) = existing {
                    match this.sources.switch_youtube_channel_with(
                        &id,
                        channel.name,
                        secret,
                        provider,
                    ) {
                        Ok(()) => {
                            this.youtube_login = None;
                            this.source_epoch += 1;
                            this.saved_results = None;
                            this.clear_playlist_actions();
                            this.history.remove(&id);
                            this.home_cache.remove(&id);
                            this.shelf_scrolls.clear();
                            this.list = List::Albums(Vec::new());
                            this.detail = Detail::Empty;
                            this.clear_covers(cx);
                            this.select(this.view, cx);
                            cx.notify();
                        }
                        Err(error) => {
                            if let Some(login) = this.youtube_login.as_mut().filter(|l| l.seq == seq) {
                                login.busy = false;
                                login.error = Some(format!("{error:#}").into());
                                cx.notify();
                            }
                        }
                    }
                } else {
                    match this
                        .sources
                        .accept_verified_login(verify_config, secret, provider)
                    {
                        Ok(()) => {
                            this.youtube_login = None;
                            this.connected(cx);
                        }
                        Err(error) => {
                            if let Some(login) = this.youtube_login.as_mut().filter(|l| l.seq == seq) {
                                login.busy = false;
                                login.error = Some(format!("{error:#}").into());
                                cx.notify();
                            }
                        }
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn cancel_youtube_login(&mut self, cx: &mut Context<Self>) {
        self.discard_login();
        if self.sources.active().is_some() {
            self.select(self.view, cx);
        } else {
            self.show_welcome(cx);
        }
        cx.notify();
    }

    fn start_apple_login(&mut self, cx: &mut Context<Self>) {
        self.close_source_menu();
        self.discard_login();
        self.login = None;
        self.welcome = false;
        self.apple_login_seq += 1;
        let seq = self.apple_login_seq;
        self.apple_login = Some(AppleLogin {
            seq,
            page: None,
            error: None,
            busy: true,
        });
        match webview::Page::open(webview::Target {
            url: crate::apple::LOGIN_URL.to_owned(),
            landing: crate::apple::LANDING.to_owned(),
            domain: crate::apple::COOKIE_DOMAIN.to_owned(),
            proof: crate::apple::PROOF.iter().map(|s| (*s).to_owned()).collect(),
            title: "Sign in to Apple Music".to_owned(),
            agent: None,
            script: None,
            style: None,
            shown: true,
            sign_in: true,
        }) {
            Ok(page) => {
                if let Some(login) = &mut self.apple_login {
                    login.page = Some(page);
                    login.busy = false;
                }
            }
            Err(error) => {
                if let Some(login) = &mut self.apple_login {
                    login.error = Some(format!("Couldn't open sign-in: {error:#}").into());
                    login.busy = false;
                }
            }
        }
        cx.notify();
    }

    fn poll_apple_login(&mut self, cx: &mut Context<Self>) {
        let (seq, polled) = {
            let Some(login) = &mut self.apple_login else {
                return;
            };
            let Some(page) = &mut login.page else {
                return;
            };
            (login.seq, page.poll())
        };
        match polled {
            webview::Poll::Pending => {}
            webview::Poll::Closed => {
                if let Some(login) = &mut self.apple_login {
                    login.page = None;
                    login.error =
                        Some("Sign-in window closed before Apple finished signing in.".into());
                    cx.notify();
                }
            }
            webview::Poll::Cookies(cookies) => {
                let token = match crate::apple::extract_user_token(&cookies) {
                    Ok(token) => token,
                    Err(error) => {
                        if let Some(login) = &mut self.apple_login {
                            login.page = None;
                            login.error = Some(format!("Sign-in failed: {error:#}").into());
                            login.busy = false;
                            cx.notify();
                        }
                        return;
                    }
                };
                if let Some(login) = &mut self.apple_login {
                    login.page = None;
                    login.busy = true;
                    login.error = None;
                }
                cx.notify();
                let mut config = crate::config::SourceConfig::new(
                    crate::provider::SourceKind::AppleMusic,
                    crate::apple::SERVER,
                    "Apple Music",
                    false,
                )
                .with_label("Apple Music");
                config.id =
                    self.sources
                        .unique_source_id(config.kind, &config.server, &config.user);
                cx.spawn(async move |this, cx| {
                    let verified = {
                        let config = config.clone();
                        let secret = token.clone();
                        cx.background_spawn(async move {
                            let provider = crate::apple::AppleMusicProvider::new(&config, &secret)?;
                            provider.ping()?;
                            anyhow::Ok(Arc::new(provider) as Arc<dyn crate::provider::Provider>)
                        })
                        .await
                    };
                    this.update(cx, |this, cx| {
                        let Some(login) = this.apple_login.as_mut().filter(|l| l.seq == seq) else {
                            return;
                        };
                        match verified {
                            Ok(provider) => {
                                match this.sources.accept_verified_login(config, token, provider) {
                                    Ok(()) => {
                                        this.apple_login = None;
                                        this.connected(cx);
                                    }
                                    Err(error) => {
                                        login.busy = false;
                                        login.error = Some(format!("{error:#}").into());
                                        cx.notify();
                                    }
                                }
                            }
                            Err(error) => {
                                login.busy = false;
                                login.error = Some(format!("{error:#}").into());
                                cx.notify();
                            }
                        }
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    fn apple_login_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(login) = &self.apple_login else {
            return div().into_any_element();
        };
        let status = if login.busy {
            "Connecting to Apple Music…"
        } else if login.page.is_some() {
            "Finish signing in to Apple Music in the browser window."
        } else {
            "Apple Music sign-in"
        };
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(400.))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_6()
                    .rounded_lg()
                    .bg(panel())
                    .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("Apple Music"))
                    .child(div().text_sm().text_color(dim()).child(status))
                    .when_some(login.error.clone(), |d, err| {
                        d.child(div().text_xs().text_color(self.accent).child(err))
                    })
                    .child(
                        div()
                            .id("apple-login-cancel")
                            .text_xs()
                            .text_color(dim())
                            .cursor_pointer()
                            .hover(|s| s.text_color(text()))
                            .child("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_youtube_login(cx))),
                    ),
            )
            .into_any_element()
    }

    fn youtube_login_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(login) = &self.youtube_login else {
            return div().into_any_element();
        };
        let switching = login.existing_source.is_some();
        let choosing = !login.channels.is_empty();
        let busy = login.busy;
        let title = if choosing {
            "Choose a YouTube Music channel"
        } else if switching {
            "Switch YouTube Music channel"
        } else {
            "Sign in to YouTube Music"
        };
        let subtitle = if choosing {
            if busy {
                "Connecting to the selected channel…"
            } else {
                "Choose which channel or Brand Account to use with this library."
            }
        } else if busy {
            if switching {
                "Loading your YouTube Music channels…"
            } else {
                "Checking your Google account channels…"
            }
        } else {
            "Complete sign-in in the Google window."
        };
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(460.))
                    .p_6()
                    .rounded_lg()
                    .bg(panel())
                    .border_1()
                    .border_color(glass_hover())
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(weight(FontWeight::BOLD, true))
                            .child(title),
                    )
                    .child(div().text_color(dim()).child(subtitle))
                    .when(choosing, |d| {
                        d.child(
                            div()
                                .id("youtube-channels")
                                .max_h(px(320.))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .children(login.channels.iter().enumerate().map(|(ix, channel)| {
                                    let active = login
                                        .active_channel
                                        .as_ref()
                                        .is_some_and(|(u, p)| channel.is(*u, p.as_deref()));
                                    let picked = channel.clone();
                                    div()
                                        .id(("yt-channel", ix))
                                        .flex()
                                        .items_center()
                                        .gap_3()
                                        .px_3()
                                        .py_2()
                                        .rounded_md()
                                        .bg(glass())
                                        .when(busy, |row| row.opacity(0.6))
                                        .when(!busy, |row| {
                                            row.cursor_pointer()
                                                .hover(|s| s.bg(glass_hover()))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.finish_youtube_channel(picked.clone(), cx);
                                                }))
                                        })
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.))
                                                .flex()
                                                .flex_col()
                                                .child(
                                                    div()
                                                        .font_weight(weight(FontWeight::SEMIBOLD, true))
                                                        .truncate()
                                                        .when(active, |t| t.text_color(self.accent))
                                                        .child(channel.name.clone()),
                                                )
                                                .when_some(channel.detail.clone(), |col, detail| {
                                                    col.child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(dim())
                                                            .truncate()
                                                            .child(detail),
                                                    )
                                                }),
                                        )
                                        .when(active, |row| {
                                            row.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(self.accent)
                                                    .child("Current"),
                                            )
                                        })
                                })),
                        )
                    })
                    .when_some(login.error.clone(), |d, error| {
                        d.child(div().text_color(self.accent).child(error))
                    })
                    .child(button(
                        "youtube-cancel",
                        "Cancel",
                        cx.listener(|this, _, _, cx| this.cancel_youtube_login(cx)),
                    )),
            )
            .into_any_element()
    }

    fn cancel_spotify_login(&mut self, cx: &mut Context<Self>) {
        self.discard_login();
        if self.sources.active().is_some() {
            self.select(self.view, cx);
        } else {
            self.show_welcome(cx);
        }
        cx.notify();
    }

    fn spotify_login_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(login) = &self.spotify_login else {
            return div().into_any_element();
        };
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(460.))
                    .p_6()
                    .rounded_lg()
                    .bg(panel())
                    .border_1()
                    .border_color(glass_hover())
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(div().text_2xl().font_weight(weight(FontWeight::BOLD, true)).child("Sign in to Spotify"))
                    .child(div().text_color(dim()).child(
                        "A browser window should have opened. Approve the sign-in there and come back.",
                    ))
                    .child(
                        div().text_xs().text_color(dim()).child(
                            "Browsing and search work on free accounts; playback needs Spotify Premium.",
                        ),
                    )
                    .when(login.busy, |d| d.child(div().text_color(dim()).child("Waiting for Spotify…")))
                    .when_some(login.error.clone(), |d, error| d.child(div().text_color(self.accent).child(error)))
                    .child(button("spotify-cancel", "Cancel", cx.listener(|this, _, _, cx| this.cancel_spotify_login(cx)))),
            )
            .into_any_element()
    }

    fn tidal_login_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(login) = &self.tidal_login else {
            return div().into_any_element();
        };
        let code = login.code.clone().unwrap_or_else(|| "…".into());
        let intro = match &login.url {
            Some(url) => format!("Go to {url} and enter this code"),
            None => "Requesting a Tidal sign-in code…".to_owned(),
        };
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(460.))
                    .p_6()
                    .rounded_lg()
                    .bg(panel())
                    .border_1()
                    .border_color(glass_hover())
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(weight(FontWeight::BOLD, true))
                            .child("Sign in to Tidal"),
                    )
                    .child(div().text_color(dim()).child(intro))
                    .child(
                        div()
                            .text_xs()
                            .text_color(dim())
                            .child("Playback needs a paid Tidal plan."),
                    )
                    .child(
                        div()
                            .text_3xl()
                            .font_weight(weight(FontWeight::BOLD, true))
                            .text_color(self.accent)
                            .child(code),
                    )
                    .when_some(login.open.clone(), |d, open| {
                        d.child(button(
                            "open-tidal",
                            "Open Tidal",
                            cx.listener(move |_, _, _, cx| {
                                cx.open_url(&open);
                                cx.notify();
                            }),
                        ))
                    })
                    .when(login.busy, |d| {
                        d.child(div().text_color(dim()).child("Waiting for approval…"))
                    })
                    .when_some(login.error.clone(), |d, error| {
                        d.child(div().text_color(self.accent).child(error))
                    })
                    .child(button(
                        "tidal-cancel",
                        "Cancel",
                        cx.listener(|this, _, _, cx| this.cancel_tidal_login(cx)),
                    )),
            )
            .into_any_element()
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let Some(login) = &mut self.login else { return };
        if login.busy {
            return;
        }
        let server = config::normalize_server(login.server.read(cx).text());
        let user = login.user.read(cx).text().trim().to_string();
        let secret = login.secret.read(cx).text().to_string();
        if login.server.read(cx).text().trim().is_empty()
            || secret.is_empty()
            || (user.is_empty() && !login.api_key)
        {
            login.error = Some("Fill in every field.".into());
            cx.notify();
            return;
        }
        login.busy = true;
        login.error = None;
        let api_key = login.api_key;
        let config = self.sources.subsonic_config(&server, &user, api_key);
        let attempt = login.server.entity_id();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move {
                crate::sources::build_provider(&config, &secret)?.ping()?;
                anyhow::Ok((config, secret))
            }).await;
            this.update(cx, |this, cx| {
                if this.login.as_ref().is_none_or(|form| form.server.entity_id() != attempt) {
                    return;
                }
                match result.and_then(|(config, secret)| this.sources.accept_login(config, secret)) {
                    Ok(()) => this.connected(cx),
                    Err(e) => {
                        if let Some(login) = &mut this.login {
                            login.busy = false;
                            login.error = Some(format!("{e:#}").into());
                        }
                        cx.notify();
                    }
                }
            }).ok();
        })
        .detach();
    }

    fn connected(&mut self, cx: &mut Context<Self>) {
        self.close_source_menu();
        self.login = None;
        self.welcome = false;
        self.source_epoch += 1;
        self.saved_results = None;
        self.clear_playlist_actions();
        self.clear_covers(cx);
        self.select(View::Home, cx);
        self.refresh_subsonic_library(cx);
    }

    fn refresh_subsonic_library(&mut self, cx: &mut Context<Self>) {
        let Some(provider) = self.sources.active().filter(|p| p.kind() == crate::provider::SourceKind::Subsonic) else {
            return;
        };
        let epoch = self.source_epoch;
        let view = self.view;
        let seq = (self.list_seq, self.detail_seq);
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { provider.refresh_library() }).await;
            this.update(cx, |this, cx| {
                if !is_current(epoch, this.source_epoch) || seq != (this.list_seq, this.detail_seq)
                    || this.view != view || this.settings_pane.is_some() || this.album_page { return; }
                if let Err(error) = result {
                    this.status = format!("Library refresh failed: {error:#}").into();
                } else if view == View::Albums(AlbumList::All) {
                    this.select(view, cx);
                }
                cx.notify();
            }).ok();
        }).detach();
    }

    fn remove_source(&mut self, id: &SourceId, cx: &mut Context<Self>) {
        self.close_source_menu();
        let active = self.sources.active_id() == Some(id);
        if let Err(error) = self.sources.remove(id) {
            self.status = format!("Couldn't remove the source: {error:#}").into();
            cx.notify();
            return;
        }
        self.history.remove(id);
        self.home_cache.remove(id);
        self.remove_source_pins(id, cx);
        if self.queue.current().is_some_and(|t| t.id.source() == id)
            || self.loading.as_ref().is_some_and(|t| t.source() == id)
        {
            self.stop(cx);
        }
        self.queue.remove_source(id);
        self.drop_soloist(id, cx);
        if matches!(&self.prefetch, Prefetch::Opening(t) | Prefetch::Ready(t, _) if t.source() == id) {
            self.prefetch = Prefetch::None;
        }
        if active {
            self.source_epoch += 1;
            self.clear_playlist_actions();
            self.login = None;
            self.editor = None;
            self.list = List::Albums(Vec::new());
            self.detail = Detail::Empty;
            self.shelf_scrolls.clear();
            self.clear_covers(cx);
            if self.sources.active().is_some() {
                self.select(self.view, cx);
                self.refresh_subsonic_library(cx);
            } else {
                self.show_welcome(cx);
            }
        } else {
            self.covers.remove_source(id, cx);
        }
        cx.notify();
    }

    // ---- Browsing ----

    fn select(&mut self, view: View, cx: &mut Context<Self>) {
        let view = if self.view_offered(view) {
            view
        } else {
            View::Home
        };
        self.search_seq += 1;
        self.detail_seq += 1;
        self.detail = Detail::Empty;
        self.track_scroll = gpui::UniformListScrollHandle::new();
        self.opening = None;
        self.editor = None;
        self.settings_pane = None;
        self.view = view;
        self.saved_results = None;
        self.search_page = None;
        self.list = List::Albums(Vec::new());
        self.back = None;
        self.album_page = false;
        self.show_tracks = false;
        let title = view.label();
        match view {
            View::History => self.show_history(cx),
            View::Albums(which) => self.load_list(
                title,
                move |c| Ok((List::Albums(c.albums(which)?), None)),
                cx,
            ),
            View::Loved => {
                let tracks_title: SharedString = title.into();
                self.load_list(
                    title,
                    move |c| {
                        let found = c.starred()?;
                        Ok((
                            List::Albums(found.albums),
                            Some(Detail::Tracks(tracks_title, found.tracks)),
                        ))
                    },
                    cx,
                )
            }
            View::Playlists => {
                let buckets = self.buckets.playlists();
                self.load_list(
                    title,
                    move |c| {
                        let mut all = buckets;
                        all.extend(c.playlists()?);
                        Ok((List::Playlists(all), None))
                    },
                    cx,
                )
            }
            View::Artists => self.load_list(title, |c| Ok((List::Artists(c.artists()?), None)), cx),
            View::Genres => self.load_list(title, |c| Ok((List::Genres(c.genres()?), None)), cx),
            View::Years => {
                // Subsonic can't say which years exist, so list every decade, newest first.
                let secs = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs());
                let year = 1970 + (secs / 31_556_952) as u16;
                self.list_seq += 1; // drop any list still loading
                self.list_title = title.into();
                self.status = SharedString::default();
                self.list = List::Decades((1900..=year - year % 10).rev().step_by(10).collect());
                cx.notify();
            }
            View::Home => self.load_home(cx),
            View::Moods => self.load_list(title, |c| Ok((List::Genres(c.moods()?), None)), cx),
            View::Search | View::NowPlaying => {}
        }
    }

    /// Fill the middle column (and optionally the detail) from the active source.
    fn load_list(
        &mut self,
        title: impl Into<SharedString>,
        fetch: impl FnOnce(&dyn Provider) -> Result<(List, Option<Detail>)> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(provider) = self.sources.active() else {
            return;
        };
        self.list_seq += 1;
        let seq = self.list_seq;
        let epoch = self.source_epoch;
        self.list_title = title.into();
        self.status = "Loading…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { fetch(&*provider) }).await;
            this.update(cx, |this, cx| {
                if this.list_seq != seq || !is_current(epoch, this.source_epoch) {
                    return;
                }
                match result {
                    Ok((list, detail)) => {
                        let cards = match &list {
                            List::Shelves(shelves) => shelves.iter().map(|shelf| shelf.items.len()).sum(),
                            list => list.len(),
                        };
                        let count = cards + detail.as_ref().map_or(0, |d| d.songs().len());
                        this.status = format!("{count} items").into();
                        // Liked songs should open on songs even when a source also
                        // includes its saved albums in the response.
                        this.show_tracks = (this.view == View::Loved || list.len() == 0)
                            && detail.as_ref().is_some_and(|d| !d.songs().is_empty());
                        this.list = list;
                        if let Some(detail) = detail {
                            this.detail = detail;
                        }
                    }
                    Err(e) => this.status = format!("{e:#}").into(),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn open(&mut self, what: Open, cx: &mut Context<Self>) {
        self.editor = None;
        self.settings_pane = None;
        self.album_page = matches!(what, Open::Album(_) | Open::Playlist(_));
        self.delete_armed = None;
        if self.view == View::NowPlaying {
            self.view = self.browse_view; // back to browsing, where the album page lives
        }
        match what {
            Open::Album(id) => self.open_album(id, cx),
            Open::Playlist(id) => self.open_playlist(id, cx),
            Open::Artist(id, name) => {
                if !self.use_source(id.source(), cx) {
                    return;
                }
                self.back = Some(match self.view {
                    View::Home | View::Moods | View::Search => self.view,
                    _ => View::Artists,
                });
                if self.view == View::Search && matches!(self.list, List::Shelves(_)) {
                    self.search_page = Some((
                        std::mem::replace(&mut self.list, List::Albums(Vec::new())),
                        std::mem::replace(&mut self.detail, Detail::Empty),
                        self.list_title.clone(),
                        self.status.clone(),
                    ));
                }
                // Those three draw the artist's page themselves; anywhere else moves to Artists.
                if !matches!(self.view, View::Home | View::Moods | View::Search)
                    || self.view == View::Search && self.search_page.is_none()
                {
                    self.view = View::Artists;
                    self.back = Some(View::Artists);
                }
                // Whatever was open belongs to the page being left.
                self.detail = Detail::Empty;
                self.saved_results = None;
                self.show_tracks = false;
                self.detail_seq += 1;
                self.load_list(
                    name,
                    move |c| Ok((List::Albums(c.artist_albums(&id)?), None)),
                    cx,
                );
            }
            Open::Genre(id) if self.view == View::Moods => {
                if !self.use_source(id.source(), cx) {
                    return;
                }
                self.home_scroll = gpui::ScrollHandle::new();
                self.shelf_scrolls.clear();
                self.back = Some(View::Moods);
                let name = self.genre_name(&id);
                self.load_list(name, move |c| Ok((List::Shelves(c.mood(&id)?), None)), cx);
            }
            Open::Genre(id) => {
                if !self.use_source(id.source(), cx) {
                    return;
                }
                self.back = Some(View::Genres);
                let name: SharedString = id.as_str().to_owned().into();
                self.load_list(
                    name,
                    move |c| Ok((List::Albums(c.genre_albums(&id)?), None)),
                    cx,
                );
            }
            Open::Decade(decade) => {
                self.back = Some(View::Years);
                self.load_list(
                    format!("{decade}s"),
                    move |c| Ok((List::Albums(c.year_albums(decade, decade + 9)?), None)),
                    cx,
                );
            }
        }
    }

    /// Makes `source` the visible one, clearing what belonged to the old one.
    fn use_source(&mut self, source: &SourceId, cx: &mut Context<Self>) -> bool {
        if self.sources.active_id() == Some(source) {
            return true;
        }
        if !self.sources.set_active(source) {
            self.status = "That source is not signed in".into();
            cx.notify();
            return false;
        }
        self.source_epoch += 1;
        self.saved_results = None;
        self.clear_playlist_actions();
        self.list = List::Albums(Vec::new());
        self.detail = Detail::Empty;
        self.shelf_scrolls.clear();
        self.clear_covers(cx);
        cx.notify();
        true
    }

    /// Activates a source from the switcher and reloads the current view from it.
    fn switch_source(&mut self, id: &SourceId, cx: &mut Context<Self>) {
        self.close_source_menu();
        if self.use_source(id, cx) {
            self.select(self.view, cx);
            self.refresh_subsonic_library(cx);
        }
    }

    /// Asks GitHub for a newer release. `asked` says whether someone is waiting for the answer.
    fn check_for_update(&mut self, asked: bool, cx: &mut Context<Self>) {
        if asked {
            self.update_note = "Checking…".into();
            cx.notify();
        }
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async { crate::update::check() }).await;
            this.update(cx, |this, cx| {
                match found {
                    Ok(release) => {
                        if asked {
                            this.update_note = match &release {
                                Some(release) => format!("Version {} is available", release.version).into(),
                                None => "You have the latest release".into(),
                            };
                        }
                        this.update = release;
                    }
                    Err(error) if asked => this.update_note = format!("{error:#}").into(),
                    Err(error) => eprintln!("update check: {error:#}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Installs the newer release and restarts, or shows its page where that's by hand.
    fn install_update(&mut self, cx: &mut Context<Self>) {
        let Some(release) = self.update.clone().filter(|_| !self.updating) else { return };
        if !release.installable() {
            cx.open_url(&release.page);
            return;
        }
        self.updating = true;
        self.update_note = SharedString::default();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let done = cx.background_spawn(async move { crate::update::install(&release) }).await;
            this.update(cx, |this, cx| match done {
                Ok(()) => cx.quit(),
                Err(error) => {
                    this.updating = false;
                    this.update_note = format!("Update failed: {error:#}").into();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The back link: the view an artist, genre or decade was opened from.
    fn go_back(&mut self, back: View, cx: &mut Context<Self>) {
        if back != View::Search {
            return self.select(back, cx);
        }
        let Some((list, detail, title, status)) = self.search_page.take() else { return };
        self.list_seq += 1; // drop the artist if still loading
        self.detail_seq += 1;
        self.opening = None;
        self.saved_results = None;
        self.album_page = false;
        self.show_tracks = false;
        self.back = None;
        (self.list, self.detail, self.list_title, self.status) = (list, detail, title, status);
        cx.notify();
    }

    fn remember_results(&mut self) {
        if matches!(self.detail, Detail::Tracks(..)) && matches!(self.view, View::Search | View::Loved) {
            self.saved_results = Some((
                std::mem::replace(&mut self.detail, Detail::Empty),
                self.track_scroll.clone(),
                self.show_tracks,
                self.status.clone(),
            ));
        }
    }

    fn leave_album_page(&mut self) {
        self.album_page = false;
        self.opening = None;
        self.detail_seq += 1;
        if let Some((detail, scroll, tracks, status)) = self.saved_results.take() {
            self.detail = detail;
            self.track_scroll = scroll;
            self.show_tracks = tracks;
            self.status = status;
        }
    }

    fn open_album(&mut self, id: AlbumId, cx: &mut Context<Self>) {
        if !self.use_source(id.source(), cx) {
            return;
        }
        self.remember_results();
        self.opening = Some(id.clone());
        self.track_scroll = gpui::UniformListScrollHandle::new();
        self.detail_seq += 1;
        let seq = self.detail_seq;
        self.detail = Detail::Empty;
        self.status = "Loading album…".into();
        cx.notify();
        let Some(provider) = self.sources.provider(id.source()) else {
            return;
        };
        let epoch = self.source_epoch;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { provider.album(&id) })
                .await;
            this.update(cx, |this, cx| {
                if !is_current(epoch, this.source_epoch) || seq != this.detail_seq {
                    return;
                }
                this.status = SharedString::default();
                match result {
                    Ok((album, songs)) => this.detail = Detail::Album(album, songs),
                    Err(e) => {
                        this.leave_album_page();
                        this.status = format!("{e:#}").into();
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn open_playlist(&mut self, id: PlaylistId, cx: &mut Context<Self>) {
        self.bucket_search_results.clear();
        self.bucket_searching = false;
        if crate::buckets::is_bucket(&id) {
            self.remember_results();
            self.track_scroll = gpui::UniformListScrollHandle::new();
            let Some(bucket) = self.buckets.get(id.as_str()).cloned() else {
                self.status = "Bucket playlist not found".into();
                cx.notify();
                return;
            };
            self.detail_seq += 1;
            self.opening = None;
            if bucket.feeds.is_empty() {
                let (playlist, songs) = bucket.resolve_entries();
                self.status = SharedString::default();
                self.detail = Detail::playlist(playlist, songs);
                cx.notify();
                return;
            }
            let sources = self.sources.clone();
            let seq = self.detail_seq;
            self.detail = Detail::Empty;
            self.status = "Loading bucket…".into();
            cx.notify();
            cx.spawn(async move |this, cx| {
                let (playlist, songs) = cx
                    .background_spawn(async move { bucket.resolve(&sources) })
                    .await;
                this.update(cx, |this, cx| {
                    if seq != this.detail_seq {
                        return;
                    }
                    this.status = SharedString::default();
                    this.detail = Detail::playlist(playlist, songs);
                    cx.notify();
                })
                .ok();
            })
            .detach();
            return;
        }
        if !self.use_source(id.source(), cx) {
            return;
        }
        self.remember_results();
        self.track_scroll = gpui::UniformListScrollHandle::new();
        let Some(provider) = self.sources.provider(id.source()) else {
            return;
        };
        let epoch = self.source_epoch;
        self.detail_seq += 1;
        let seq = self.detail_seq;
        self.opening = None;
        self.detail = Detail::Empty;
        self.status = "Loading playlist…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { provider.playlist(&id) })
                .await;
            this.update(cx, |this, cx| {
                if !is_current(epoch, this.source_epoch) || seq != this.detail_seq {
                    return;
                }
                match result {
                    Ok((playlist, songs)) => {
                        this.status = SharedString::default();
                        if let Some(pin) = this.settings.playlist_pins.iter_mut().find(|p| p.matches(&playlist.id))
                            && pin.name != playlist.name
                        {
                            pin.name.clone_from(&playlist.name);
                            this.save_settings(cx);
                        }
                        this.history.entry(playlist.id.source().clone()).or_default().opened(&playlist);
                        this.detail = Detail::playlist(playlist, songs);
                    }
                    Err(e) => {
                        this.leave_album_page();
                        this.status = format!("{e:#}").into();
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- Playlists ----

    fn clear_playlist_actions(&mut self) {
        self.playlist_menu_seq += 1;
        self.playlist_menu = None;
        self.playlists.clear();
        self.playlist_notice = None;
        self.naming = None;
        self.delete_armed = None;
    }

    /// Opens the add-to-playlist menu at `at` for `songs`, showing buckets immediately and
    /// fetching native playlists when all songs belong to one writable source.
    fn open_playlist_menu(
        &mut self,
        songs: Vec<Track>,
        at: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.clear_playlist_actions();
        if songs.is_empty() {
            return;
        }
        let seq = self.playlist_menu_seq;
        let single_source = songs
            .first()
            .map(|s| s.id.source().clone())
            .filter(|src| songs.iter().all(|s| s.id.source() == src));
        let provider = single_source
            .as_ref()
            .and_then(|src| self.sources.provider(src))
            .filter(|p| p.can_add_to_playlists());
        self.playlist_menu = Some((songs, at));
        let Some(provider) = provider else {
            cx.notify();
            return;
        };
        let source = provider.id().clone();
        self.playlist_notice = Some("Loading playlists…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move { provider.playlists() })
                .await;
            this.update(cx, |this, cx| {
                if seq != this.playlist_menu_seq || this.playlist_menu.is_none() {
                    return;
                }
                match found {
                    Ok(found) => {
                        this.playlists = found
                            .into_iter()
                            .filter(|p| p.id.source() == &source && p.editable)
                            .collect();
                        this.playlist_notice = this
                            .playlists
                            .is_empty()
                            .then(|| "No editable playlists".into());
                    }
                    Err(e) => {
                        this.playlist_notice =
                            Some(format!("Could not load playlists: {e:#}").into())
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn refresh_playlists_list(&mut self, cx: &mut Context<Self>) {
        if self.view != View::Playlists {
            return;
        }
        let title = self.list_title.clone();
        let buckets = self.buckets.playlists();
        self.load_list(
            title,
            move |c| {
                let mut all = buckets;
                all.extend(c.playlists()?);
                Ok((List::Playlists(all), None))
            },
            cx,
        );
    }

    fn source_badge(&self, source: &SourceId) -> String {
        self.sources
            .provider(source)
            .map(|p| p.kind().name().to_owned())
            .unwrap_or_else(|| "Offline".to_owned())
    }

    /// Updates the currently open bucket playlist in place without clearing `self.detail`,
    /// resetting scroll position, or dropping open search results.
    fn refresh_open_bucket(&mut self, bucket_id: &str, cx: &mut Context<Self>) {
        let is_open = matches!(
            &self.detail,
            Detail::Playlist(p, _, _) if crate::buckets::is_bucket(&p.id) && p.id.as_str() == bucket_id
        );
        if !is_open {
            cx.notify();
            return;
        }
        let Some(bucket) = self.buckets.get(bucket_id).cloned() else {
            return;
        };
        if bucket.feeds.is_empty() {
            let (playlist, songs) = bucket.resolve_entries();
            self.detail = Detail::playlist(playlist, songs);
            cx.notify();
            return;
        }
        let sources = self.sources.clone();
        self.detail_seq += 1;
        let seq = self.detail_seq;
        cx.spawn(async move |this, cx| {
            let (playlist, songs) = cx
                .background_spawn(async move { bucket.resolve(&sources) })
                .await;
            this.update(cx, |this, cx| {
                if seq != this.detail_seq {
                    return;
                }
                this.detail = Detail::playlist(playlist, songs);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn add_to_bucket(&mut self, bucket_id: String, songs: Vec<Track>, cx: &mut Context<Self>) {
        self.playlist_menu = None;
        let name = self
            .buckets
            .get(&bucket_id)
            .map(|b| b.name.clone())
            .unwrap_or_else(|| "bucket".into());
        match self.buckets.add_tracks(&bucket_id, &songs).and_then(|n| {
            self.buckets.save()?;
            Ok(n)
        }) {
            Ok(1) => self.status = format!("Added to {name}").into(),
            Ok(n) => self.status = format!("Added {n} songs to {name}").into(),
            Err(e) => {
                self.status = format!("{e:#}").into();
                cx.notify();
                return;
            }
        }
        self.bucket_search_results.clear();
        self.bucket_searching = false;
        self.refresh_open_bucket(&bucket_id, cx);
        self.refresh_playlists_list(cx);
        cx.notify();
    }

    fn toggle_bucket_source(&mut self, bucket_id: String, source: SourceId, cx: &mut Context<Self>) {
        let all_ids: Vec<SourceId> = self.sources.list().into_iter().map(|i| i.id).collect();
        if let Err(e) = self
            .buckets
            .toggle_source(&bucket_id, source, &all_ids)
            .and_then(|()| self.buckets.save())
        {
            self.status = format!("{e:#}").into();
            cx.notify();
            return;
        }
        if !self.bucket_search.read(cx).text().trim().is_empty() {
            self.run_bucket_search(cx);
        } else {
            cx.notify();
        }
    }

    fn cycle_bucket_mix(&mut self, bucket_id: String, cx: &mut Context<Self>) {
        match self.buckets.cycle_mix(&bucket_id).and_then(|mode| {
            self.buckets.save()?;
            Ok(mode)
        }) {
            Ok(mode) => {
                self.status = format!("Bucket mix: {}", mode.label()).into();
                self.refresh_open_bucket(&bucket_id, cx);
            }
            Err(e) => {
                self.status = format!("{e:#}").into();
                cx.notify();
            }
        }
    }

    fn run_bucket_search(&mut self, cx: &mut Context<Self>) {
        let Detail::Playlist(playlist, _, _) = &self.detail else { return };
        if !crate::buckets::is_bucket(&playlist.id) {
            return;
        }
        let query = self.bucket_search.read(cx).text().trim().to_string();
        if query.is_empty() {
            self.bucket_search_results.clear();
            self.bucket_searching = false;
            cx.notify();
            return;
        }
        let enabled = self
            .buckets
            .get(playlist.id.as_str())
            .map(|b| b.sources.clone())
            .unwrap_or_default();
        let providers: Vec<Arc<dyn Provider>> = self
            .sources
            .list()
            .into_iter()
            .filter(|info| enabled.is_empty() || enabled.contains(&info.id))
            .filter_map(|info| self.sources.provider(&info.id))
            .collect();
        if providers.is_empty() {
            self.status = "No enabled sources to search".into();
            cx.notify();
            return;
        }
        self.bucket_search_seq += 1;
        let seq = self.bucket_search_seq;
        let include_yt_videos = self.bucket_search_yt_videos;
        self.bucket_searching = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let results = cx
                .background_spawn(async move {
                    let handles: Vec<_> = providers
                        .into_iter()
                        .map(|provider| {
                            let q = query.clone();
                            std::thread::spawn(move || {
                                let is_yt = provider.kind() == crate::provider::SourceKind::YouTube;
                                provider
                                    .search(&q)
                                    .map(|r| {
                                        let mut items: Vec<(Track, bool)> = Vec::new();
                                        if is_yt && include_yt_videos {
                                            items.extend(
                                                r.tracks.into_iter().take(6).map(|t| (t, false)),
                                            );
                                            items.extend(
                                                r.videos.into_iter().take(6).map(|v| (v, true)),
                                            );
                                        } else {
                                            items.extend(
                                                r.tracks.into_iter().take(8).map(|t| (t, false)),
                                            );
                                        }
                                        items
                                    })
                                    .unwrap_or_default()
                            })
                        })
                        .collect();
                    let mut merged = Vec::new();
                    for handle in handles {
                        if let Ok(tracks) = handle.join() {
                            merged.extend(tracks);
                        }
                    }
                    merged
                })
                .await;
            this.update(cx, |this, cx| {
                if seq != this.bucket_search_seq {
                    return;
                }
                this.bucket_searching = false;
                this.bucket_search_results = results;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Runs a playlist change off the UI thread, then says `done` and brings the open
    /// playlist and the playlist list up to date.
    fn change_playlists(
        &mut self,
        source: SourceId,
        change: impl FnOnce(&dyn Provider) -> Result<()> + Send + 'static,
        done: String,
        cx: &mut Context<Self>,
    ) {
        if self.sources.active_id() != Some(&source) { return; }
        let Some(provider) = self.sources.provider(&source) else { return };
        if self.playlist_busy {
            self.status = "Wait for the current playlist change to finish.".into();
            cx.notify();
            return;
        }
        self.playlist_busy = true;
        let epoch = self.source_epoch;
        let detail = self.detail_seq;
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { change(&*provider) }).await;
            this.update(cx, |this, cx| {
                this.playlist_busy = false;
                cx.notify();
                if this.source_epoch != epoch || this.sources.active_id() != Some(&source) { return; }
                match result {
                    Ok(()) => {
                        this.status = done.into();
                        if detail == this.detail_seq && let Detail::Playlist(playlist, _, _) = &this.detail {
                            let id = playlist.id.clone();
                            this.open_playlist(id, cx);
                        }
                        if this.view == View::Playlists {
                            this.refresh_playlists_list(cx);
                        }
                    }
                    Err(e) => this.status = format!("{e:#}").into(),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn add_to_playlist(&mut self, playlist: Playlist, songs: Vec<TrackId>, cx: &mut Context<Self>) {
        self.playlist_menu = None;
        if !playlist.editable || songs.iter().any(|s| s.source() != playlist.id.source()) { return; }
        let done = match songs.len() {
            1 => format!("Added to {}", playlist.name),
            n => format!("Added {n} songs to {}", playlist.name),
        };
        self.change_playlists(
            playlist.id.source().clone(),
            move |c| c.update_playlist(&playlist.id, None, &songs),
            done,
            cx,
        );
    }

    fn move_in_playlist(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let Detail::Playlist(playlist, tracks, _) = &self.detail else { return };
        if !playlist.editable || from == to || from >= tracks.len() || to >= tracks.len() {
            return;
        }
        let id = playlist.id.clone();
        if crate::buckets::is_bucket(&id) {
            if let Err(e) = self
                .buckets
                .reorder(id.as_str(), from, to)
                .and_then(|()| self.buckets.save())
            {
                self.status = format!("{e:#}").into();
                cx.notify();
                return;
            }
            self.status = "Reordered bucket".into();
            self.refresh_open_bucket(id.as_str(), cx);
            return;
        }
        self.change_playlists(
            id.source().clone(),
            move |c| c.reorder_playlist(&id, from, to),
            "Reordered playlist".into(),
            cx,
        );
    }

    fn remove_from_playlist(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Detail::Playlist(playlist, tracks, _) = &self.detail else { return };
        if !playlist.editable { return; }
        let id = playlist.id.clone();
        let Some(row) = crate::provider::PlaylistRemoval::new(&id, tracks, ix) else { return };
        if crate::buckets::is_bucket(&id) {
            if let Err(e) = self
                .buckets
                .remove_entry(id.as_str(), row.entry.as_deref(), row.index)
                .and_then(|()| self.buckets.save())
            {
                self.status = format!("{e:#}").into();
                cx.notify();
                return;
            }
            self.status = "Removed from bucket".into();
            self.refresh_open_bucket(id.as_str(), cx);
            self.refresh_playlists_list(cx);
            return;
        }
        self.change_playlists(
            id.source().clone(),
            move |c| c.remove_playlist_entry(&id, &row),
            "Removed from the playlist".into(),
            cx,
        );
    }

    /// Delete takes two presses: the first arms it for a few seconds.
    fn delete_playlist(&mut self, cx: &mut Context<Self>) {
        let Detail::Playlist(playlist, _, _) = &self.detail else {
            return;
        };
        if self
            .delete_armed
            .is_none_or(|at| at.elapsed() > Duration::from_secs(4))
        {
            self.delete_armed = Some(Instant::now());
            cx.notify();
            return;
        }
        self.delete_armed = None;
        let (id, name) = (playlist.id.clone(), playlist.name.clone());
        if crate::buckets::is_bucket(&id) {
            if let Err(e) = self.buckets.delete(id.as_str()).and_then(|_| self.buckets.save()) {
                self.status = format!("{e:#}").into();
                cx.notify();
                return;
            }
            self.unpin(&id, cx);
            self.queue.clear_origin(&id);
            self.detail = Detail::Empty;
            self.album_page = false;
            self.status = format!("Deleted {name}").into();
            self.refresh_playlists_list(cx);
            cx.notify();
            return;
        }
        if self.playlist_busy || self.sources.active_id() != Some(id.source()) { return; }
        self.unpin(&id, cx);
        self.queue.clear_origin(&id);
        self.detail = Detail::Empty;
        self.album_page = false;
        self.change_playlists(
            id.source().clone(),
            move |c| c.delete_playlist(&id),
            format!("Deleted {name}"),
            cx,
        );
    }

    /// Opens the naming box, for a new playlist holding `songs` or to rename one.
    fn start_naming(&mut self, purpose: NamingFor, cx: &mut Context<Self>) {
        self.playlist_menu = None;
        let name = match &purpose {
            NamingFor::Rename(playlist) => playlist.name.clone(),
            NamingFor::New(_) | NamingFor::NewBucket(_) => String::new(),
        };
        let input = cx.new(|cx| {
            let mut input = TextInput::new("Playlist name", false, cx);
            input.set_text(&name, cx);
            input
        });
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Submit) {
                this.finish_naming(cx);
            }
        })
        .detach();
        self.naming = Some(Naming {
            input,
            purpose,
            focused: false,
        });
        cx.notify();
    }

    fn finish_naming(&mut self, cx: &mut Context<Self>) {
        let Some(naming) = self.naming.take() else {
            return;
        };
        let name = naming.input.read(cx).text().trim().to_string();
        if name.is_empty() {
            self.naming = Some(naming);
            return;
        }
        match naming.purpose {
            NamingFor::New(songs) => {
                let done = format!("Made {name}");
                let Some(first) = songs.first() else { return };
                let source = first.id.source().clone();
                if songs.iter().any(|s| s.id.source() != &source) { return; }
                let ids: Vec<TrackId> = songs.into_iter().map(|s| s.id).collect();
                self.change_playlists(source, move |c| c.create_playlist(&name, &ids).map(|_| ()), done, cx);
            }
            NamingFor::NewBucket(songs) => {
                match self.buckets.create(&name, &songs, Vec::new()).map(|b| b.id.clone()).and_then(|id| {
                    self.buckets.save()?;
                    Ok(id)
                }) {
                    Ok(id) => {
                        self.status = format!("Made bucket {name}").into();
                        self.refresh_playlists_list(cx);
                        if self.view == View::Playlists {
                            self.open_playlist(crate::buckets::bucket_playlist_id(id), cx);
                        }
                    }
                    Err(e) => self.status = format!("{e:#}").into(),
                }
            }
            NamingFor::Rename(playlist) => {
                if crate::buckets::is_bucket(&playlist.id) {
                    match self.buckets.rename(playlist.id.as_str(), &name).and_then(|()| self.buckets.save()) {
                        Ok(()) => {
                            if let Some(pin) = self
                                .settings
                                .playlist_pins
                                .iter_mut()
                                .find(|p| p.matches(&playlist.id))
                            {
                                pin.name = name.clone();
                                self.save_settings(cx);
                            }
                            self.queue.rename_origin(&playlist.id, &name);
                            self.status = format!("Renamed to {name}").into();
                            self.refresh_open_bucket(playlist.id.as_str(), cx);
                            self.refresh_playlists_list(cx);
                        }
                        Err(e) => self.status = format!("{e:#}").into(),
                    }
                } else {
                    if let Some(pin) = self
                        .settings
                        .playlist_pins
                        .iter_mut()
                        .find(|p| p.matches(&playlist.id))
                    {
                        pin.name = name.clone();
                        self.save_settings(cx);
                    }
                    self.queue.rename_origin(&playlist.id, &name);
                    let done = format!("Renamed to {name}");
                    self.change_playlists(
                        playlist.id.source().clone(),
                        move |c| c.update_playlist(&playlist.id, Some(&name), &[]),
                        done,
                        cx,
                    );
                }
            }
        }
        cx.notify();
    }

    /// The add-to-playlist menu: multi-source buckets, then native editable playlists.
    fn playlist_menu_view(&self, songs: &[Track], cx: &mut Context<Self>) -> impl IntoElement {
        let row = |id: SharedString| {
            div()
                .id(id)
                .px_3()
                .py(px(6.))
                .rounded_md()
                .cursor_pointer()
                .truncate()
                .hover(|s| s.bg(glass_hover()))
        };
        let new_bucket_songs = songs.to_vec();
        let single_writable = songs
            .first()
            .map(|s| s.id.source())
            .filter(|src| songs.iter().all(|s| s.id.source() == *src))
            .and_then(|src| self.sources.provider(src))
            .filter(|p| p.can_add_to_playlists());
        let native_ids: Vec<TrackId> = songs.iter().map(|s| s.id.clone()).collect();
        let new_native_songs = songs.to_vec();
        div()
            .id("playlist-menu")
            // Clicks on the menu stop at it, not reaching the song row beneath.
            .occlude()
            .w(px(260.))
            .max_h(px(400.))
            .overflow_y_scroll()
            .p_1()
            .rounded_lg()
            .bg(panel())
            .border_1()
            .border_color(glass_hover())
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.playlist_menu = None;
                cx.notify();
            }))
            .child(
                div()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .text_xs()
                    .text_color(dim())
                    .child("Buckets (multi-source)"),
            )
            .child(
                row("pl-menu-new-bucket".into())
                    .text_color(self.accent)
                    .child("New bucket…")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.start_naming(NamingFor::NewBucket(new_bucket_songs.clone()), cx)
                    })),
            )
            .children(self.buckets.buckets.iter().enumerate().map(|(ix, bucket)| {
                let (id, songs) = (bucket.id.clone(), songs.to_vec());
                row(SharedString::from(format!("pl-menu-bucket-{ix}")))
                    .child(bucket.name.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.add_to_bucket(id.clone(), songs.clone(), cx)
                    }))
            }))
            .when_some(single_writable, |d, provider| {
                let heading = format!("{} playlists", provider.kind().name());
                d.child(div().my_1().h(px(1.)).bg(glass()))
                    .child(
                        div()
                            .px_3()
                            .pt_1()
                            .pb_1()
                            .text_xs()
                            .text_color(dim())
                            .child(heading),
                    )
                    .child(
                        row("pl-menu-new".into())
                            .text_color(self.accent)
                            .child("New playlist…")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.start_naming(NamingFor::New(new_native_songs.clone()), cx)
                            })),
                    )
                    .when_some(self.playlist_notice.clone(), |d, notice| {
                        d.child(div().px_3().py_1().text_xs().text_color(dim()).child(notice))
                    })
                    .children(
                        self.playlists
                            .iter()
                            .filter(|p| p.editable)
                            .enumerate()
                            .map(|(ix, playlist)| {
                                let (playlist, ids) = (playlist.clone(), native_ids.clone());
                                row(SharedString::from(format!("pl-menu-{ix}")))
                                    .child(playlist.name.clone())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.add_to_playlist(playlist.clone(), ids.clone(), cx)
                                    }))
                            }),
                    )
            })
    }

    /// The naming box over the window.
    fn naming_view(&self, naming: &Naming, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, action) = match naming.purpose {
            NamingFor::New(_) => ("New playlist", "Create"),
            NamingFor::NewBucket(_) => ("New bucket playlist", "Create"),
            NamingFor::Rename(_) => ("Rename playlist", "Rename"),
        };
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000073))
            .occlude()
            .child(
                div()
                    .w(px(380.))
                    .p_6()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .rounded_lg()
                    .bg(panel())
                    .border_1()
                    .border_color(glass_hover())
                    .shadow_lg()
                    .child(div().text_xl().font_weight(weight(FontWeight::BOLD, true)).child(title))
                    .child(naming.input.clone())
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(button(
                                "naming-cancel",
                                "Cancel",
                                cx.listener(|this, _, _, cx| {
                                    this.naming = None;
                                    cx.notify();
                                }),
                            ))
                            .child(button(
                                "naming-ok",
                                action,
                                cx.listener(|this, _, _, cx| this.finish_naming(cx)),
                            )),
                    ),
            )
    }

    /// Typing searches after a pause; Enter searches at once.
    fn on_search(&mut self, event: &InputEvent, cx: &mut Context<Self>) {
        let query = self.search.read(cx).text().trim().to_string();
        self.search_seq += 1;
        if self.view == View::Search {
            self.list_seq += 1; // invalidate a dispatched search during the debounce interval
            if query.is_empty() {
                self.select(View::Home, cx);
            }
        }
        if query.is_empty() {
            return;
        }
        let seq = self.search_seq;
        let delay = match event {
            InputEvent::Submit => Duration::ZERO,
            InputEvent::Changed => Duration::from_millis(350),
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, cx| {
                if this.search_seq != seq {
                    return;
                }
                this.view = View::Search;
                this.saved_results = None;
                this.search_page = None;
                this.list = List::Shelves(Vec::new());
                this.home_scroll = gpui::ScrollHandle::new();
                this.shelf_scrolls.clear();
                this.show_tracks = false;
                this.track_scroll = gpui::UniformListScrollHandle::new();
                this.detail_seq += 1;
                this.detail = Detail::Empty;
                this.search_videos.clear();
                this.settings_pane = None;
                this.editor = None;
                this.back = None;
                this.album_page = false;
                let Some(provider) = this.sources.active() else {
                    return;
                };
                this.list_seq += 1;
                let list_seq = this.list_seq;
                let epoch = this.source_epoch;
                this.list_title = format!("Results for “{query}”").into();
                this.status = "Loading…".into();
                let songs_title: SharedString = format!("Songs matching “{query}”").into();
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_spawn(async move { provider.search(&query) })
                        .await;
                    this.update(cx, |this, cx| {
                        if this.list_seq != list_seq || !is_current(epoch, this.source_epoch) {
                            return;
                        }
                        match result {
                            Ok(found) => {
                                let shelves = search_shelves(found.artists, found.albums);
                                let cards: usize = shelves.iter().map(|s| s.items.len()).sum();
                                let count = cards + found.tracks.len() + found.videos.len();
                                this.status = format!("{count} items").into();
                                this.list = List::Shelves(shelves);
                                this.detail = Detail::Tracks(songs_title, found.tracks);
                                this.search_videos = found.videos;
                                this.show_tracks = false;
                            }
                            Err(e) => this.status = format!("{e:#}").into(),
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            })
            .ok();
        })
        .detach();
    }

    /// Cached cover, or `None` and a fetch in the background.
    /// The device-pixel edge a cover drawn `side` logical pixels wide is prepared at.
    fn cover_edge(&self, side: f32) -> u32 {
        ((side * self.scale).ceil().max(1.) as u32)
            .next_multiple_of(COVER_STEP)
            .clamp(COVER_STEP, COVER_MAX)
    }

    /// A cover to draw `side` logical pixels wide, as Sonora prepares its artwork: asked of the
    /// source at twice that (a server's shrunk JPEG carries its artifacts at the size it's
    /// asked for), then shrunk to the exact size with a Lanczos filter, so the screen shows
    /// it pixel for pixel rather than the GPU stretching a small picture. While that size
    /// loads, another size already in hand stands in.
    fn clear_covers(&mut self, cx: &mut Context<Self>) {
        let mut keep = Vec::new();
        for song in [self.queue.current(), self.queue.peek_next(true)]
            .into_iter()
            .flatten()
        {
            if let Some(key) = &song.cover
                && self.sources.provider(key.source()).is_some()
                && !keep.contains(key)
            {
                keep.push(key.clone());
            }
        }
        COVERS.with_borrow_mut(Vec::clear);
        self.covers.retain_ready(&keep, cx);
    }

    fn cover(
        &mut self,
        cover: Option<&CoverKey>,
        side: f32,
        cx: &mut Context<Self>,
    ) -> Option<Arc<Image>> {
        let key = cover?.clone();
        let edge = self.cover_edge(side);
        let slot = (key.clone(), edge);
        let retry = match self.covers.touch_state(&slot) {
            Some(CoverState::Ready(cover)) => return Some(cover.image.clone()),
            Some(CoverState::Loading) => None,
            Some(CoverState::Retry(attempt)) => Some(*attempt),
            None => Some(0),
        };
        if let Some(attempt) = retry
            && let Some(provider) = self.sources.provider(key.source())
        {
            let epoch = self.source_epoch;
            let fetch = key.clone();
            let playing = self.queue.current().and_then(|s| s.cover.as_ref()) == Some(&key);
            // Only reuse a larger derivative if it has the same headroom as
            // a fresh provider request. Never upscale a thumbnail.
            let larger = (edge * 2..=COVER_MAX).step_by(COVER_STEP as usize).find_map(|size| {
                let cover = self.covers.peek(&(key.clone(), size))?.ready()?;
                let pixels = COVER_PIXELS.with_borrow_mut(|cache| cache.get(cover.image.id))?;
                (pixels.width().max(pixels.height()) >= edge * 2).then_some((pixels, cover.colors))
            });
            self.covers.insert(slot.clone(), CoverState::Loading, cx);
            cx.spawn(async move |this, cx| {
                let cover = cx.background_spawn(async move {
                    if let Some((pixels, colors)) = larger {
                        return smaller_cover(&pixels, colors, edge);
                    }
                    let bytes = provider.cover(&fetch, (edge * 2).min(COVER_MAX)).ok()?;
                    prepared_cover(bytes, edge)
                }).await;
                let (state, pixels) = match cover {
                    Some((cover, pixels)) => (CoverState::Ready(cover), Some(pixels)),
                    None => {
                        // Keep the slot pending during backoff. Only visible covers retry.
                        let delay = if playing { 1 } else { 4 };
                        let seconds = (delay << attempt.min(6)).min(60);
                        cx.background_executor().timer(Duration::from_secs(seconds)).await;
                        (CoverState::Retry(attempt.saturating_add(1)), None)
                    }
                };
                this.update(cx, |this, cx| {
                    if epoch == this.source_epoch && this.sources.provider(slot.0.source()).is_some() {
                        if let (Some(cover), Some(pixels)) = (state.ready(), pixels)
                            && (this.settings.theme == Theme::Aero || slot.1 >= 384)
                        {
                            COVER_PIXELS.with_borrow_mut(|cache| cache.insert(cover.image.id, pixels));
                        }
                        this.covers.insert(slot, state, cx);
                        cx.notify();
                    }
                }).ok();
            }).detach();
        }
        // The nearest size in hand, the larger first, until this one comes.
        self.covers
            .iter()
            .filter_map(|((k, e), c)| (*k == key).then_some((*e, c.ready()?)))
            .min_by_key(|(e, _)| (*e < edge, e.abs_diff(edge)))
            .map(|(_, c)| c.image.clone())
    }

    /// A cover's two main colours, once any size of it has loaded.
    fn colors(&self, cover: Option<&CoverKey>) -> Option<Hsla> {
        let cover = cover?;
        self.covers
            .iter()
            .find_map(|((k, _), c)| (k == cover).then(|| c.ready()?.colors).flatten())
    }

    /// Play in place, leaving the current page and its scroll position alone.
    fn play_collection(&mut self, target: Collection, cx: &mut Context<Self>) {
        self.load_collection(target, Some(self.source_epoch), cx);
    }

    fn load_collection(&mut self, target: Collection, browsing: Option<u64>, cx: &mut Context<Self>) {
        if let Collection::Playlist(ref id) = target
            && crate::buckets::is_bucket(id)
        {
            let Some(bucket) = self.buckets.get(id.as_str()).cloned() else {
                return;
            };
            let sources = self.sources.clone();
            self.play_seq += 1;
            let seq = self.play_seq;
            cx.spawn(async move |this, cx| {
                let (playlist, songs) = cx
                    .background_spawn(async move { bucket.resolve(&sources) })
                    .await;
                this.update(cx, |this, cx| {
                    if seq != this.play_seq {
                        return;
                    }
                    let playable: Vec<Track> = songs
                        .into_iter()
                        .filter(|t| this.sources.provider(t.id.source()).is_some())
                        .collect();
                    let start = if this.queue.shuffle() == Shuffle::Tracks && !playable.is_empty() {
                        fastrand::usize(..playable.len())
                    } else {
                        0
                    };
                    let first = this.queue.play_playlist(playlist, playable, start);
                    this.play_song(first, cx);
                })
                .ok();
            })
            .detach();
            return;
        }
        let Some(provider) = self.sources.provider(target.source()) else {
            return;
        };
        let owner = provider.clone();
        self.play_seq += 1;
        let seq = self.play_seq;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { target.load(&*provider) })
                .await;
            this.update(cx, |this, cx| {
                if seq != this.play_seq || browsing.is_some_and(|epoch| epoch != this.source_epoch)
                    || this.sources.provider(owner.id()).is_none_or(|p| !Arc::ptr_eq(&p, &owner)) {
                    return;
                }
                match result {
                    Ok((playlist, songs)) => {
                        let start = if this.queue.shuffle() == Shuffle::Tracks && !songs.is_empty() {
                            fastrand::usize(..songs.len())
                        } else {
                            0
                        };
                        let first = match playlist {
                            Some(p) => {
                                this.history.entry(p.id.source().clone()).or_default().opened(&p);
                                this.queue.play_playlist(p, songs, start)
                            }
                            None => this.queue.play(songs, start),
                        };
                        this.play_song(first, cx);
                    }
                    Err(e) => {
                        this.status = format!("{e:#}").into();
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Prefer the open album's artwork, then the playing track's.
    fn backdrop_cover(&self) -> Option<(AlbumId, CoverKey)> {
        let open = match &self.detail {
            _ if self.view == View::NowPlaying => None,
            Detail::Album(album, _)
                if (self.album_page || !self.settings.gallery)
                    && self.opening.as_ref().is_none_or(|o| *o == album.id) =>
            {
                album.cover.clone().map(|cover| (album.id.clone(), cover))
            }
            _ => None,
        };
        open.or_else(|| {
            self.queue
                .current()
                .and_then(|s| s.cover.clone().map(|c| (s.album_id.clone(), c)))
        })
    }

    /// Point the backdrop at the current album. A change starts a blend from whatever is on
    /// screen now, so a mid-blend change carries on smoothly. With no album, or before an
    /// album's cover colours are known, it heads for neutral: never back to an old album.
    fn update_backdrop(&mut self) -> Scene {
        let now = Instant::now();
        if self.settings.theme == Theme::Album {
            let look = self.settings.default_look;
            let override_scene = match look.tone {
                DefaultTone::Dark => Some(palette::neutral(&self.backdrop.to)),
                DefaultTone::Light => Some(palette::neutral_light(&self.backdrop.to)),
                DefaultTone::Adaptive if !look.adaptive_colour => Some(palette::scene(
                    gpui::Hsla {
                        h: look.hue.clamp(0., 1.),
                        s: 0.72,
                        l: 0.52,
                        a: 1.,
                    },
                    7,
                )),
                DefaultTone::Adaptive => None,
            };
            if let Some(target) = override_scene {
                self.backdrop = Backdrop {
                    from: target,
                    to: target,
                    since: now,
                    aim: (None, true),
                };
                return target;
            }
        }
        let chosen = self.backdrop_cover();
        let key = chosen.as_ref().map(backdrop_key);
        // Keep the scene once its colours have loaded.
        if key.is_some() && self.backdrop.aim == (key.clone(), true) {
            return self.backdrop.at(now);
        }
        let target = chosen.as_ref().and_then(|(_, cover)| {
            let colors = self.colors(Some(cover))?;
            let mut hasher = DefaultHasher::new();
            match key.as_ref()? {
                BackdropKey::Album(album) => album.hash(&mut hasher),
                BackdropKey::Cover(cover) => cover.hash(&mut hasher),
            }
            Some(palette::scene(colors, hasher.finish()))
        });
        if key != self.backdrop_asked.0 {
            self.backdrop_asked = (key.clone(), now);
        }
        // Heading for neutral while a new cover loads flashes (the XRB's neutral is bright)
        // just before the album's colours arrive: hold a moment, and only then give up on it.
        let loading = key.is_some() && target.is_none() && now - self.backdrop_asked.1 < COVER_WAIT;
        let aim = (key, target.is_some());
        if aim != self.backdrop.aim && !loading {
            let current = self.backdrop.at(now);
            let to = target.unwrap_or_else(|| palette::neutral(&current));
            // Out of neutral, the new blobs grow in place instead of sliding over.
            let from = if palette::is_neutral(&current) {
                palette::neutral(&to)
            } else {
                current
            };
            self.backdrop = Backdrop {
                from,
                to,
                since: now,
                aim,
            };
        }
        self.backdrop.at(now)
    }

    /// The backdrop's scene now, and whether it's still blending from one album to the
    /// next. The UI's accent follows the blend.
    fn backdrop_state(&mut self, cx: &mut Context<Self>) -> (Scene, bool) {
        let scene = palette::drift(
            &self.update_backdrop(),
            self.started.elapsed().as_secs_f32(),
        );
        // The XRB in a colour of its own highlights in that colour, not the album's.
        let accent = match xrb::own(self.settings.xrb).filter(|_| self.settings.theme == Theme::Xrb)
        {
            Some(own) => palette::accent_of(own),
            None => scene.accent,
        };
        if accent != self.accent || !cx.has_global::<Accent>() {
            self.accent = accent;
            cx.set_global(Accent(self.accent));
            cx.notify();
        }
        (scene, self.backdrop.blending(Instant::now()))
    }

    /// The backdrop's scene for this frame. While it blends from one album to the next
    /// the window redraws every frame, and the UI's accent follows it.
    fn backdrop_scene(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Scene {
        let (scene, blending) = self.backdrop_state(cx);
        if blending {
            window.request_animation_frame();
        }
        scene
    }

    fn show_now_playing(&mut self, cx: &mut Context<Self>) {
        self.search_seq += 1;
        self.editor = None;
        self.settings_pane = None;
        if self.view != View::NowPlaying {
            self.browse_view = self.view;
        }
        self.view = View::NowPlaying;
        cx.notify();
    }

    /// Skip ahead to the k-th song of Up next, as pressing Next k + 1 times would.
    fn skip_to(&mut self, k: usize, cx: &mut Context<Self>) {
        self.play_seq += 1;
        let mut song = None;
        for _ in 0..=k {
            song = self.queue.next(false);
        }
        self.play_song(song, cx);
    }

    /// "Artist — Album", where the album opens that album.
    fn artist_and_album(&self, song: Option<&Track>, cx: &mut Context<Self>) -> Div {
        let Some(song) = song else { return div() };
        let album_id = song.album_id.clone();
        div()
            .flex()
            .min_w(px(0.))
            .text_xs()
            .text_color(dim())
            .child(self.artist_links("bar-artist", &song.credits, &song.artist, cx))
            .child(div().flex_none().child("\u{a0}—\u{a0}"))
            .child(
                div()
                    .id("now-playing-album")
                    .min_w(px(0.))
                    .truncate()
                    .cursor_pointer()
                    .hover(|s| s.text_color(self.accent))
                    .child(song.album.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open(Open::Album(album_id.clone()), cx)
                    })),
            )
    }

    /// Lollypop's fullscreen view and current playback in one page: the playing song big,
    /// and what's coming up.
    fn now_playing_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(song) = self.queue.current().cloned() else {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(dim())
                .child("Nothing playing yet")
                .into_any_element();
        };
        // Seeking and the buttons are in the player bar below, so not here as well.
        let cover = self.cover(song.cover.as_ref(), NP_COVER_MAX, cx);
        let upcoming: Vec<Track> = self.queue.upcoming(100).into_iter().cloned().collect();
        let album_id = song.album_id.clone();
        let lyrics = self.lyrics_for(&song, cx);
        let row = |list: &'static str, k: usize, s: &Track, cx: &mut Context<Self>| {
            div()
                .id((list, k))
                .h(px(UP_NEXT_ROW))
                .flex_none()
                .flex()
                .items_center()
                .gap_3()
                .px_2()
                .rounded_md()
                .cursor_pointer()
                .hover(|st| st.bg(glass()))
                .child(
                    div()
                        .w(px(22.))
                        .text_color(dim())
                        .child((k + 1).to_string()),
                )
                .child(two_lines(
                    s.title.clone(),
                    artist_album(&s.artist, &s.album),
                ))
                .child(div().text_color(dim()).child(mmss(s.duration as u64)))
                .on_click(cx.listener(move |this, _, _, cx| this.skip_to(k, cx)))
        };
        // Only the visible rows are built: the queue can be long, and rebuilding every
        // row whenever the song or the clock moves was a large part of the page's cost.
        let up_next = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .when(upcoming.is_empty(), |d| {
                d.child(div().text_color(dim()).child("Nothing up next"))
            })
            .when(!upcoming.is_empty(), |d| {
                let rows = upcoming.clone();
                let mut save_songs: Vec<Track> = self.queue.current().cloned().into_iter().collect();
                save_songs.extend(upcoming.iter().cloned());
                d.child(
                    div()
                        .pb_2()
                        .flex()
                        .justify_end()
                        .child(
                            button(
                                "save-queue-bucket",
                                "Save as playlist",
                                cx.listener(move |this, _, _, cx| {
                                    this.start_naming(NamingFor::NewBucket(save_songs.clone()), cx)
                                }),
                            ),
                        ),
                )
                .child(
                    uniform_list(
                        "up-next",
                        rows.len(),
                        cx.processor(move |_this, range: Range<usize>, _, cx| {
                            range
                                .filter_map(|k| rows.get(k).map(|s| row("up", k, s, cx)))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .flex_1()
                    .min_h(px(0.)),
                )
            });
        let about = div()
            .flex()
            .flex_col()
            .flex_1()
            .gap_1()
            .min_w(px(0.))
            .child(match self.queue.origin() {
                Some((p, _))
                    if self.sources.provider(p.id.source()).is_some()
                        || (crate::buckets::is_bucket(&p.id)
                            && self.buckets.get(p.id.as_str()).is_some()) =>
                    div()
                        .id("np-playlist")
                        .text_xs()
                        .text_color(dim())
                        .truncate()
                        .cursor_pointer()
                    .hover(|s| s.text_color(self.accent))
                    .child(format!("PLAYING FROM  ·  {}", p.name))
                    .on_click(cx.listener(|this, _, _, cx| this.return_to_playlist(cx)))
                    .into_any_element(),
                _ => div().text_xs().text_color(dim()).child("NOW PLAYING").into_any_element(),
            })
            .child(
                div()
                    .text_2xl()
                    .font_weight(weight(FontWeight::BOLD, true))
                    .line_clamp(2)
                    .child(song.title.clone()),
            )
            .child(self.artist_links("np-artist", &song.credits, &song.artist, cx).text_lg().font_weight(weight(FontWeight::NORMAL, true)))
            .child(
                div()
                    .id("np-album")
                    .text_color(dim())
                    .cursor_pointer()
                    .hover(|s| s.text_color(self.accent))
                    .child(song.album.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open(Open::Album(album_id.clone()), cx)
                    })),
            );
        // The song down the left, its cover sized to the column, and one tab beside it
        // with the rest of the room: Up next or the lyrics.
        // The divider between them sizes the column, and so the cover.
        let split = self.now_playing_split(window);
        let room = f32::from(window.viewport_size().height) - 330.;
        let side = split.min(room).clamp(160., 420.);
        let tab = self.settings.now_playing_tab;
        // Under the song, the next songs, as many as fit, when at least `UP_NEXT_LEAST` do
        // and the Up next tab isn't showing them already; otherwise the song sits in the
        // middle of the column. It glides between the two. Sizes are the last frame's.
        let (column_h, head_h) = self.np_heights.get();
        let list_h = column_h - head_h - UP_NEXT_GAP - UP_NEXT_HEADING;
        let fits = (list_h / UP_NEXT_ROW).floor().max(0.) as usize;
        let listed = tab != NowPlayingTab::UpNext && fits >= UP_NEXT_LEAST && !upcoming.is_empty();
        let target = if listed { 0. } else { 1. };
        let now = Instant::now();
        let lift = match self.np_lift {
            // Nothing measured yet: start where it belongs rather than glide there.
            _ if column_h <= 0. => target,
            None => {
                self.np_lift = Some((target, target, now));
                target
            }
            Some((from, to, since)) => {
                let t = ease_in_out((now.duration_since(since).as_secs_f32() / NP_GLIDE).min(1.));
                let at = from + (to - from) * t;
                if to != target {
                    self.np_lift = Some((at, target, now));
                    window.request_animation_frame();
                } else if t < 1. {
                    window.request_animation_frame();
                }
                at
            }
        };
        let grow = |d: Div, g: f32| {
            let mut d = d.flex_basis(px(0.)).min_h(px(0.));
            d.style().flex_grow = Some(g);
            d
        };
        let heights = self.np_heights.clone();
        let head_heights = self.np_heights.clone();
        let head = div()
            .relative()
            .flex_none()
            .flex()
            .flex_col()
            .gap_5()
            .child(if stereo98() {
                stereo98::jewel_case(cover, side)
            } else {
                cover_box(cover, side)
            })
            // The heart ends the line under the cover, level with the song and artist.
            .child(
                div()
                    .w(px(side.max(240.)))
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(about)
                    .child(
                        self.heart("np-like", song.starred.is_some(), if stereo98() { 24. } else { 30. }, cx)
                            .when(stereo98(), |d| {
                                d.relative()
                                    .w(px(46.))
                                    .h(px(36.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .bg(rgb(stereo98::FACE))
                                    .hover(|s| s.bg(rgb(stereo98::FACE_HOVER)))
                                    .child(stereo98::bevel_overlay(false))
                            })
                            .when(aero(), |d| {
                                let kind = if song.starred.is_some() { Control::Hearted } else { Control::Heart };
                                let picture = kind.picture(Theme::Aero, 60, self.control_tint());
                                d.relative().child(mark(picture, false, true))
                            }),
                    ),
            )
            .child(
                canvas(
                    move |b, _, _| {
                        head_heights.set((head_heights.get().0, f32::from(b.size.height)))
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );
        let shown = upcoming
            .iter()
            .take(fits)
            .enumerate()
            .map(|(k, s)| row("up-mini", k, s, cx))
            .collect::<Vec<_>>();
        let mini = grow(div().overflow_hidden().flex().flex_col(), 1. - lift)
            .opacity(1. - lift)
            .child(div().h(px(UP_NEXT_GAP)).flex_none())
            .child(
                div()
                    .h(px(UP_NEXT_HEADING))
                    .flex_none()
                    .font_weight(weight(FontWeight::SEMIBOLD, false))
                    .text_color(dim())
                    .child("Up next"),
            )
            .children(shown);
        let column = div()
            .relative()
            .w(px(split))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .child(
                canvas(
                    move |b, _, _| heights.set((f32::from(b.size.height), heights.get().1)),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .child(grow(div(), lift))
            .child(head)
            .child(mini)
            .child(grow(div(), lift));
        let divider = div()
            .id("np-divider")
            .w(px(32.))
            .h_full()
            .flex_none()
            .flex()
            .justify_center()
            .cursor(gpui::CursorStyle::ResizeLeftRight)
            .group("np-divider")
            .child(
                div()
                    .w(px(1.))
                    .h_full()
                    .bg(glass())
                    .group_hover("np-divider", |s| s.w(px(2.)).bg(glass_hover())),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, _| {
                    this.split_drag = Some((f32::from(e.position.x), split));
                }),
            );
        let body = match tab {
            NowPlayingTab::UpNext => up_next.into_any_element(),
            NowPlayingTab::Lyrics => match lyrics {
                Some(None) => div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(dim())
                    .child("No lyrics for this song")
                    .into_any_element(),
                found => self
                    .lyrics_pane(found.flatten(), window, cx)
                    .into_any_element(),
            },
            NowPlayingTab::Visualizer => {
                if stereo98() {
                    self.stereo_visualizer().into_any_element()
                } else {
                    self.visualizer_pane(cx).into_any_element()
                }
            }
        };
        let tabbed = if stereo98() {
            let is_vis = tab == NowPlayingTab::Visualizer;
            div()
                .flex_1()
                .min_w(px(0.))
                .h_full()
                .flex()
                .flex_col()
                .child(self.now_playing_tabs(tab, cx))
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h(px(0.))
                        .bg(rgb(stereo98::FACE))
                        .p(px(10.))
                        .flex()
                        .flex_col()
                        .child(stereo98::bevel_overlay(false))
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .min_h(px(0.))
                                .p(px(2.))
                                .bg(rgb(if is_vis { stereo98::LCD_BG } else { 0xffffff }))
                                .flex()
                                .child(stereo98::bevel_overlay(true))
                                .child(body),
                        ),
                )
        } else {
            div()
                .flex_1()
                .min_w(px(0.))
                .h_full()
                .flex()
                .flex_col()
                .gap_4()
                .child(self.now_playing_tabs(tab, cx))
                .child(div().flex_1().min_h(px(0.)).flex().child(body))
        };
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .when(!stereo98(), |d| d.p_8())
            .when(stereo98(), |d| d.p_3())
            .child(column)
            .child(divider)
            .child(tabbed)
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                let Some((from, width)) = this.split_drag else {
                    return;
                };
                if e.pressed_button != Some(MouseButton::Left) {
                    this.split_drag = None;
                    this.save_settings(cx);
                    return;
                }
                this.settings.now_playing_split = width + f32::from(e.position.x) - from;
                this.settings.now_playing_split = this.now_playing_split(window);
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.split_drag.take().is_some() {
                        this.save_settings(cx);
                    }
                }),
            )
            .into_any_element()
    }

    /// The song column's width beside the tab: the user's, between a small cover's and a
    /// little past the largest cover, leaving the tab room of its own.
    fn now_playing_split(&self, window: &Window) -> f32 {
        let room = f32::from(window.viewport_size().width) - self.sidebar_width() - 64. - 32.;
        self.settings
            .now_playing_split
            .min(room - 320.)
            .min(560.)
            .max(240.)
    }

    /// Now Playing's tabs.
    fn now_playing_tabs(&self, on: NowPlayingTab, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = self.accent;
        let tabs: &[(NowPlayingTab, &'static str, &'static str)] = &[
            (NowPlayingTab::UpNext, "np-tab-next", "Up next"),
            (NowPlayingTab::Lyrics, "np-tab-lyrics", "Lyrics"),
            (NowPlayingTab::Visualizer, "np-tab-visualizer", "Visualizer"),
        ];
        if stereo98() {
            return div()
                .flex()
                .items_end()
                .gap(px(2.))
                .pl(px(2.))
                .children(tabs.iter().map(|&(tab, id, label)| {
                    let selected = tab == on;
                    let tab_icon = match tab {
                        NowPlayingTab::UpNext => {
                            navigation::plain_icon(icons::Nav::Playlists, Theme::Stereo98, 16.)
                                .into_any_element()
                        }
                        NowPlayingTab::Lyrics => {
                            stereo_icon(icons::StereoIcon::Lyrics, 16.).into_any_element()
                        }
                        NowPlayingTab::Visualizer => {
                            stereo_icon(icons::StereoIcon::Visualizer, 16.).into_any_element()
                        }
                    };
                    div()
                        .id(id)
                        .relative()
                        .px_3()
                        .h(px(if selected { 30. } else { 26. }))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .bg(rgb(if selected { stereo98::FACE } else { 0xb4b4b4 }))
                        .hover(|s| s.bg(rgb(stereo98::FACE_HOVER)))
                        .cursor_pointer()
                        .text_sm()
                        .text_color(rgb(stereo98::INK))
                        .when(selected, |d| d.font_weight(FontWeight::BOLD))
                        .child(stereo98::bevel_overlay(false))
                        .child(tab_icon)
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.settings.now_playing_tab = tab;
                            this.save_settings(cx);
                            cx.notify();
                        }))
                }));
        }
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex()
                    .gap_5()
                    .children(tabs.iter().map(|&(tab, id, label)| {
                        div()
                            .id(id)
                            .pb_1()
                            .cursor_pointer()
                            .font_weight(weight(FontWeight::SEMIBOLD, false))
                            .border_b_2()
                            .border_color(if tab == on {
                                accent
                            } else {
                                gpui::transparent_black().into()
                            })
                            .text_color(if tab == on { accent } else { dim() })
                            .hover(|s| s.text_color(text()))
                            .child(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.settings.now_playing_tab = tab;
                                this.save_settings(cx);
                                cx.notify();
                            }))
                    })),
            )
            .when(on == NowPlayingTab::Visualizer && !stereo98(), |d| {
                d.child(div().flex().flex_wrap().gap_1().text_xs().children(
                    config::ParticleShape::ALL.map(|shape| {
                        let name = shape.label();
                        button(
                            name,
                            name,
                            cx.listener(move |this, _, _, cx| {
                                this.settings.particles.shape = shape;
                                this.save_settings(cx);
                                cx.notify();
                            }),
                        )
                        .when(self.settings.particles.shape == shape, |d| {
                            d.text_color(accent)
                        })
                    }),
                ))
            })
    }

    fn visualizer_open(&self) -> bool {
        !stereo98() && self.view == View::NowPlaying
            && self.settings.now_playing_tab == NowPlayingTab::Visualizer
            && self.settings_pane.is_none()
            && self.editor.is_none()
            && self.playlist_menu.is_none()
            && self.naming.is_none()
            && self.connecting.is_none()
            && !self.welcome
            && self.login.is_none()
            && self.tidal_login.is_none()
            && self.spotify_login.is_none()
            && self.youtube_login.is_none()
            && self.soloist_setup.is_none()
    }

    fn stereo_visualizer(&self) -> impl IntoElement {
        let pal = self.stereo_palette();
        div().flex_1().size_full().bg(rgb(stereo98::LCD_BG)).child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    stereo98::paint_led_analyzer(bounds, pal, 24, 16, 16.0, false, window);
                },
            )
            .size_full(),
        )
    }

    fn visualizer_pane(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        let bounds_cell = self.visualizer_bounds.clone();
        let ptr_bounds = self.visualizer_bounds.clone();
        let click_bounds = self.visualizer_bounds.clone();
        let particles_move = self.particles.clone();
        let particles_click = self.particles.clone();
        let particles_leave = self.particles.clone();

        div()
            .id("visualizer-stage")
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .relative()
            .child(
                canvas(
                    move |bounds, _, _| {
                        bounds_cell.set(bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .on_hover(move |hovered, _, _| {
                if !*hovered {
                    particles_leave.borrow_mut().pointer_leave();
                }
            })
            .on_mouse_move(move |ev, _, _| {
                let b = ptr_bounds.get();
                let w = f32::from(b.size.width);
                let h = f32::from(b.size.height);
                if w >= 8. && h >= 8. {
                    particles_move.borrow_mut().pointer_move(
                        (
                            f32::from(ev.position.x) - f32::from(b.origin.x),
                            f32::from(ev.position.y) - f32::from(b.origin.y),
                        ),
                        (w, h),
                    );
                }
            })
            .on_mouse_down(MouseButton::Left, move |ev, _, _| {
                let b = click_bounds.get();
                let w = f32::from(b.size.width);
                let h = f32::from(b.size.height);
                if w >= 8. && h >= 8. {
                    particles_click.borrow_mut().burst(
                        (
                            f32::from(ev.position.x) - f32::from(b.origin.x),
                            f32::from(ev.position.y) - f32::from(b.origin.y),
                        ),
                        (w, h),
                    );
                }
            })
    }

    /// A song's lyrics: `None` while they're looked for, `Some(None)` if there are none.
    /// Looked for once a song, off the UI thread: its own source first, then LRCLIB if
    /// that's allowed.
    fn lyrics_for(
        &mut self,
        song: &Track,
        cx: &mut Context<Self>,
    ) -> Option<Option<Arc<crate::lyrics::Lyrics>>> {
        if let Some(found) = self.lyrics.get(&song.id) {
            return found;
        }
        self.lyrics.insert(song.id.clone(), None);
        let provider = self.sources.provider(song.id.source());
        let online = self.settings.lyrics_online;
        let song = song.clone();
        cx.spawn(async move |this, cx| {
            let looked = song.clone();
            let found = cx
                .background_spawn(async move {
                    let own = provider.and_then(|p| p.lyrics(&looked).ok().flatten());
                    own.or_else(|| {
                        online
                            .then(|| crate::lyrics::lrclib(&looked).ok().flatten())
                            .flatten()
                    })
                })
                .await;
            this.update(cx, |this, cx| {
                this.lyrics
                    .insert(song.id.clone(), Some(found.map(Arc::new)));
                cx.notify();
            })
            .ok();
        })
        .detach();
        None
    }

    /// The lyrics beside Now Playing. Synced ones follow the song: the line being sung
    /// bright and the rest dimmed, each fading over a moment as the song moves on, the
    /// sung line eased to a little above the middle unless the reader's scrolled away. A
    /// synced line can be clicked to go there.
    fn lyrics_pane(
        &mut self,
        lyrics: Option<Arc<crate::lyrics::Lyrics>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // A box centred in the space beside the song, not running the page's height: the
        // lines outside it fade away, and scrolling brings them in.
        let pane = div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .flex()
            .items_center()
            .justify_center();
        let frame = || {
            div()
                .w(relative(if stereo98() { 0.96 } else { 0.86 }))
                .max_w(px(960.))
                .h(relative(if stereo98() { 0.96 } else { 0.74 }))
                .relative()
        };
        let Some(lyrics) = lyrics else {
            #[cfg(target_os = "macos")]
            if let Some(overlay) = &self.lyrics_overlay {
                overlay.borrow_mut().hide();
            }
            return pane.child(
                frame()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(dim())
                    .child("Looking for lyrics…"),
            );
        };
        let (position, playing) = self.playback();
        let current = lyrics.current(position);
        let now = Instant::now();
        // A new song starts at the top, with nothing fading from the last one.
        if self.lyrics_motion.song.as_ref() != self.queue.current().map(|s| &s.id) {
            self.lyrics_motion = LyricsMotion {
                song: self.queue.current().map(|s| s.id.clone()),
                ..LyricsMotion::default()
            };
            self.lyrics_scroll.set_offset(point(px(0.), px(0.)));
        }
        let motion = &mut self.lyrics_motion;
        if motion.line != current {
            motion.previous = motion.line;
            motion.line = current;
            motion.since = now;
        }
        // Wake right as the next line starts, rather than at the next tick.
        if playing && let Some(next) = lyrics.next_start(current) {
            if motion.wake != Some(next) {
                motion.wake = Some(next);
                let delay = next.saturating_sub(position);
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(delay).await;
                    this.update(cx, |_, cx| cx.notify()).ok();
                })
                .detach();
            }
        }
        // On macOS the pane is a Core Animation layer over GPUI's view: fades, follow
        // scrolls and wheel scrolling all run there without GPUI redrawing the page. GPUI
        // keeps the box in the layout and reports its bounds here.
        #[cfg(target_os = "macos")]
        if let Some(overlay) = self.lyrics_overlay.clone() {
            use crate::mac_lyrics::LyricsStyle;
            let style = LyricsStyle {
                font: active_font(&self.settings),
                text: text(),
                dim: dim(),
            };
            let lyrics = lyrics.clone();
            return pane.child(
                frame().child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            let scale = window.scale_factor();
                            overlay.borrow_mut().sync(
                                bounds,
                                lyrics.clone(),
                                current,
                                &style,
                                scale,
                            );
                        },
                    )
                    .size_full(),
                ),
            );
        }
        let motion = &self.lyrics_motion;
        let fade =
            (now.duration_since(motion.since).as_secs_f32() / LYRIC_FADE.as_secs_f32()).min(1.);
        let fade = fade * fade * (3. - 2. * fade);
        let previous = motion.previous;
        let mut animating = fade < 1.;
        if lyrics.synced {
            animating |= self.follow_lyric(current, now);
        }
        if animating {
            window.request_animation_frame();
        }
        let synced = lyrics.synced;
        // Lines fade out towards the pane's top and bottom edges rather than being cut off
        // there (GPUI has no gradient masks). From where each sat last frame.
        let (view, scrolled) = (
            self.lyrics_scroll.bounds(),
            f32::from(self.lyrics_scroll.offset().y),
        );
        let edge = |ix: usize| -> f32 {
            let Some(b) = self.lyrics_scroll.bounds_for_item(ix) else {
                return 1.;
            };
            if view.size.height <= px(0.) {
                return 1.;
            }
            let middle = f32::from(b.top()) + scrolled + f32::from(b.size.height) / 2.;
            let (top, bottom) = (f32::from(view.top()), f32::from(view.bottom()));
            let ramp = |d: f32| (d / LYRIC_EDGE).clamp(0., 1.);
            let (a, b) = (ramp(middle - top), ramp(bottom - middle));
            let soft = |t: f32| t * t * (3. - 2. * t);
            soft(a).min(soft(b))
        };
        if stereo98() {
            let pal = self.stereo_palette();
            let s98_lines = lyrics.lines.iter().enumerate().map(|(ix, line)| {
                let at = line.at;
                let active = synced && Some(ix) == current;
                let gap = line.text.trim().is_empty();
                div()
                    .id(("lyric", ix))
                    .w_full()
                    .px_3()
                    .py(px(7.))
                    .flex()
                    .items_center()
                    .gap_4()
                    .when(active, |d| {
                        d.bg(pal.selection)
                            .text_color(rgb(0xffffff))
                            .font_weight(FontWeight::BOLD)
                    })
                    .when(!active, |d| d.text_color(rgb(stereo98::INK)))
                    .when(synced, |d| {
                        d.child(
                            div()
                                .w(px(46.))
                                .flex_none()
                                .text_xs()
                                .text_color(if active { rgb(0xffffff) } else { rgb(0x686868) })
                                .child(mmss(at.as_secs())),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_base()
                            .child(if gap {
                                if synced { "♪".to_string() } else { " ".to_string() }
                            } else {
                                line.text.clone()
                            }),
                    )
                    .when(synced, |d| {
                        d.cursor_pointer()
                            .when(!active, |d| d.hover(|s| s.bg(rgb(0xeeeeee))))
                            .on_click(cx.listener(move |this, _, _, cx| this.seek(at, cx)))
                    })
            });
            return div()
                .relative()
                .size_full()
                .child(
                    div()
                        .id("lyrics")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.lyrics_scroll)
                        .py_2()
                        .children(s98_lines),
                )
                .child(self.scrollbar_overlay("lyrics-sb", self.lyrics_scroll.clone(), cx));
        }
        let lines = lyrics.lines.iter().enumerate().map(|(ix, line)| {
            let at = line.at;
            let gap = line.text.trim().is_empty();
            let lit = if !synced {
                0.8
            } else if Some(ix) == current {
                0.42 + 0.58 * fade
            } else if Some(ix) == previous {
                1. - 0.58 * fade
            } else {
                0.42
            } * edge(ix);
            div()
                .id(("lyric", ix))
                .w_full()
                .text_center()
                .py(px(if synced { 11. } else { 4. }))
                .text_color(text())
                .opacity(lit)
                .map(|d| {
                    if synced {
                        d.text_2xl().font_weight(weight(FontWeight::SEMIBOLD, true))
                    } else {
                        d.text_lg().font_weight(weight(FontWeight::NORMAL, true))
                    }
                })
                .when(gap, |d| d.text_color(dim()))
                .child(if gap {
                    if synced {
                        "♪".to_string()
                    } else {
                        " ".to_string()
                    }
                } else {
                    line.text.clone()
                })
                .when(synced, |d| {
                    d.cursor_pointer()
                        .when(Some(ix) != current, |d| d.hover(|s| s.opacity(0.8)))
                        .on_click(cx.listener(move |this, _, _, cx| this.seek(at, cx)))
                })
        });
        pane.child(
            frame().child(
                div()
                    .relative()
                    .size_full()
                    .child(
                        div()
                            .id("lyrics")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.lyrics_scroll)
                            // Room above the first line and below the last, so either can sit at the
                            // reading line, and a plain sheet can scroll its ends clear of the fade.
                            .pt(px(if synced { 160. } else { LYRIC_EDGE }))
                            .pb(px(if synced { 320. } else { LYRIC_EDGE }))
                            .children(lines),
                    )
                    .child(self.scrollbar_overlay("lyrics-sb", self.lyrics_scroll.clone(), cx)),
            ),
        )
    }

    /// Eases the lyrics so line `current` sits a little above the middle; holds off for a
    /// few seconds after the reader scrolls. True while it's still moving.
    fn follow_lyric(&mut self, current: Option<usize>, now: Instant) -> bool {
        let handle = &self.lyrics_scroll;
        let motion = &mut self.lyrics_motion;
        let dt = now.duration_since(motion.stepped).as_secs_f32().min(0.1);
        motion.stepped = now;
        let offset = handle.offset();
        if motion
            .set
            .is_some_and(|set| (f32::from(offset.y) - set).abs() > 1.)
        {
            motion.held_until = Some(now + Duration::from_secs(4)); // the reader scrolled
        }
        if motion.held_until.is_some_and(|until| now < until) {
            motion.set = Some(f32::from(offset.y));
            return false;
        }
        let (Some(ix), view) = (current.or(Some(0)), handle.bounds()) else {
            return false;
        };
        let Some(item) = handle.bounds_for_item(ix) else {
            return false;
        };
        // The item's bounds are where it's laid out before scrolling.
        let reading = f32::from(view.top()) + f32::from(view.size.height) * 0.38;
        let centre = f32::from(item.top()) + f32::from(item.size.height) / 2.;
        let max = f32::from(handle.max_offset().y);
        let target = (reading - centre).clamp(-max, 0.);
        let y = f32::from(offset.y);
        let step = 1. - (-dt * 9.).exp();
        let next = if (target - y).abs() < 0.5 {
            target
        } else {
            y + (target - y) * step
        };
        handle.set_offset(point(offset.x, px(next)));
        motion.set = Some(next);
        next != target
    }

    // ---- Tag editor ----

    fn open_editor(&mut self, cx: &mut Context<Self>) {
        let Detail::Album(album, songs) = &self.detail else {
            return;
        };
        let (album, songs) = (album.clone(), songs.clone());
        let source = album.id.source();
        let local_root = self.sources.local_root(source);
        let local = local_root.is_some();
        let saved = self.settings.tag_folders.get(source.as_str());
        let confirmed = local || saved.is_some();
        let (folder, prefix) = if let Some(root) = local_root {
            (root.to_owned(), String::new())
        } else {
            // A legacy global folder is a suggestion only until confirmed for this server.
            saved.cloned().unwrap_or_else(|| (self.settings.music_folder.clone(), String::new()))
        };
        let editor = Editor::new(album, songs, local, folder, prefix, cx);
        if !local {
            for field in [&editor.folder, &editor.prefix] {
                cx.subscribe(field, |this, field, event: &InputEvent, cx| {
                    let Some(editor) = &mut this.editor else { return };
                    if field != editor.folder && field != editor.prefix {
                        return;
                    }
                    match event {
                        InputEvent::Changed => {
                            if editor.mapping.as_ref() != Some(&editor.folders(cx)) {
                                editor.invalidate_files();
                                editor.message = "Press Enter to check the music folders.".into();
                                cx.notify();
                            }
                        }
                        InputEvent::Submit => this.locate_files(cx),
                    }
                }).detach();
            }
        }
        self.editor = Some(editor);
        if confirmed {
            self.locate_files(cx);
        } else {
            cx.notify();
        }
    }

    fn locate_files(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else { return };
        editor.invalidate_files();
        let (folder, prefix) = editor.folders(cx);
        cx.notify();
        if folder.is_empty() {
            editor.message = "Enter the music folder on this PC.".into();
            return;
        }
        let source = editor.album.id.source();
        let kind = self.sources.provider(source).map(|p| p.kind());
        let expected = if editor.local {
            crate::provider::SourceKind::Local
        } else {
            crate::provider::SourceKind::Subsonic
        };
        if kind != Some(expected) || editor.songs.iter().any(|s| s.id.source() != source) {
            editor.message = "The source for these files is unavailable.".into();
            return;
        }
        let paths: Vec<String> = editor.songs.iter().map(|s| {
            if editor.local {
                // The local provider uses the indexed relative path as its track ID.
                s.id.as_str().to_owned()
            } else {
                s.location.clone().unwrap_or_default()
            }
        }).collect();
        let session = editor.folder.entity_id();
        let lookup = editor.lookup;
        editor.mapping = Some((folder.clone(), prefix.clone()));
        editor.message = "Looking for the files...".into();
        if !editor.local && self.settings.tag_folders.get(source.as_str()) != editor.mapping.as_ref() {
            self.settings.tag_folders.insert(source.as_str().to_owned(), (folder.clone(), prefix.clone()));
            self.save_settings(cx);
        }
        let prefix = (expected == crate::provider::SourceKind::Subsonic).then_some(prefix);
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    tags::resolve_files(Path::new(&folder), prefix.as_deref(), &paths)
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(editor) = &mut this.editor else { return };
                editor.finish_lookup(session, lookup, found, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn find_on_musicbrainz(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        let album = editor.album_inputs[0].read(cx).text().to_string();
        let artist = editor.album_inputs[1].read(cx).text().to_string();
        if editor.busy { return; }
        let session = editor.folder.entity_id();
        editor.busy = true;
        editor.message = "Searching MusicBrainz…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { musicbrainz::search(&album, &artist) }).await;
            this.update(cx, |this, cx| {
                let Some(editor) = &mut this.editor else { return };
                if editor.folder.entity_id() != session { return; }
                editor.busy = false;
                editor.message = match found {
                    Ok(found) if found.is_empty() => {
                        "MusicBrainz has nothing under that album and artist. Change them and search again, or edit by hand."
                            .into()
                    }
                    Ok(found) => {
                        editor.candidates = found;
                        "Pick the edition that matches your files.".into()
                    }
                    Err(e) => format!("MusicBrainz: {e:#}").into(),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn use_release(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        if editor.busy { return; }
        let session = editor.folder.entity_id();
        editor.busy = true;
        editor.message = "Getting the release from MusicBrainz…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let release = cx
                .background_spawn(async move { musicbrainz::release(&id) })
                .await;
            this.update(cx, |this, cx| {
                if this.editor.as_ref().is_some_and(|ed| ed.folder.entity_id() == session) {
                    this.apply_release(release, cx);
                }
            })
                .ok();
        })
        .detach();
    }

    /// Fill the editor from a release, matching songs to its tracks by title. Nothing is
    /// written until Save, so the user can check and correct it first.
    fn apply_release(&mut self, release: Result<musicbrainz::Release>, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        editor.busy = false;
        let release = match release {
            Ok(release) => release,
            Err(e) => {
                editor.message = format!("MusicBrainz: {e:#}").into();
                cx.notify();
                return;
            }
        };
        let titles: Vec<String> = editor
            .rows
            .iter()
            .map(|row| row[2].read(cx).text().to_string())
            .collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let assigned = musicbrainz::assign(&titles, &release);
        let set = |input: &Entity<TextInput>, text: String, cx: &mut Context<Self>| {
            input.update(cx, |i, cx| i.set_text(&text, cx))
        };
        set(&editor.album_inputs[0], release.title.clone(), cx);
        set(&editor.album_inputs[1], release.artist.clone(), cx);
        if let Some(year) = release.year {
            set(&editor.album_inputs[2], year.to_string(), cx);
        }
        for (row, slot) in editor.rows.iter().zip(&assigned) {
            if let Some((disc, number, track)) = slot {
                set(&row[0], disc.to_string(), cx);
                set(&row[1], number.to_string(), cx);
                set(&row[2], track.title.clone(), cx);
                set(&row[3], track.artist.clone(), cx);
            }
        }
        let matched = assigned.iter().filter(|a| a.is_some()).count();
        editor.recordings = assigned
            .iter()
            .map(|a| a.map(|(_, _, t)| t.recording.clone()))
            .collect();
        editor.release = Some(release.id);
        editor.candidates.clear();
        editor.message = format!(
            "Filled in from MusicBrainz: {matched} of {} songs matched. Check them, then Save.",
            editor.rows.len()
        )
        .into();
        cx.notify();
    }

    /// Write what changed into the files, then have Navidrome rescan and show the result.
    fn save_tags(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.editor else { return };
        if !editor.can_save(cx) {
            return;
        }
        let forms: Vec<tags::Form> = (0..editor.songs.len())
            .map(|i| editor.form(i, cx))
            .collect();
        // When any numbering changed, disc and track totals follow the table.
        let renumbered = forms
            .iter()
            .zip(&editor.before)
            .any(|(a, b)| a.disc != b.disc || a.track != b.track);
        let discs: Vec<u32> = forms
            .iter()
            .map(|f| f.disc.trim().parse().unwrap_or(1))
            .collect();
        let mut jobs = Vec::new();
        let mut missing = 0;
        for (i, form) in forms.iter().enumerate() {
            let mut fields = tags::changes(&editor.before[i], form);
            if renumbered {
                fields.disc_total = discs.iter().max().copied();
                fields.track_total = Some(discs.iter().filter(|d| **d == discs[i]).count() as u32);
            }
            if let Some(release) = &editor.release {
                fields.musicbrainz_release = Some(release.clone());
                fields.musicbrainz_recording = editor.recordings[i].clone();
            }
            if fields == tags::Fields::default() {
                continue;
            }
            match editor.files.get(i).cloned().flatten() {
                Some(path) => jobs.push((path, fields)),
                None => missing += 1,
            }
        }
        let album_id = editor.album.id.clone();
        let session = editor.folder.entity_id();
        let Some(provider) = self.sources.provider(album_id.source()) else { return };
        let next_album_id = if provider.kind() == crate::provider::SourceKind::Local
            && let Some(first) = forms.first()
        {
            AlbumId::new(
                album_id.source().clone(),
                crate::local::album_id_for_tags(
                    &first.album_artist,
                    &first.artist,
                    &first.album,
                    editor.files.first().and_then(|p| p.as_deref()),
                ),
            )
        } else {
            album_id.clone()
        };
        let Some(editor) = &mut self.editor else {
            return;
        };
        if jobs.is_empty() {
            editor.message = if missing > 0 {
                "Those files weren't found, so nothing was saved."
            } else {
                "Nothing has changed."
            }
            .into();
            cx.notify();
            return;
        }
        editor.busy = true;
        editor.message = format!("Saving {} files…", jobs.len()).into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (saved, errors, rescanned) = cx
                .background_spawn(async move {
                    let mut errors = Vec::new();
                    for (path, fields) in &jobs {
                        if let Err(e) = tags::write(path, fields) {
                            errors.push(format!("{e:#}"));
                        }
                    }
                    // Have Navidrome pick the changes up, and give it a while to finish.
                    let rescanned = provider.start_scan().is_ok();
                    if rescanned {
                        for _ in 0..120 {
                            std::thread::sleep(Duration::from_secs(1));
                            if !provider.scanning().unwrap_or(false) {
                                break;
                            }
                        }
                    }
                    (jobs.len() - errors.len(), errors, rescanned)
                })
                .await;
            this.update(cx, |this, cx| {
                if !this.editor.as_ref().is_some_and(|ed| ed.folder.entity_id() == session) {
                    return;
                }
                if let Some(first) = errors.first() {
                    if let Some(editor) = &mut this.editor {
                        editor.busy = false;
                        editor.message = format!("Saved {saved}; {} failed: {first}", errors.len()).into();
                    }
                    cx.notify();
                    return;
                }
                let skipped = if missing > 0 { format!(", {missing} not found") } else { String::new() };
                this.status = if rescanned {
                    format!("Saved {saved} files{skipped}; the library has rescanned.")
                } else {
                    format!("Saved {saved} files{skipped}. They'll show after Navidrome's next scan (starting one needs an admin account).")
                }
                .into();
                let view = this.view;
                this.select(view, cx);
                this.open(Open::Album(next_album_id), cx);
            })
            .ok();
        })
        .detach();
    }

    fn editor_view(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = &self.editor else {
            return div().into_any_element();
        };
        let can_save = editor.can_save(cx);
        let found = |i: usize| editor.files.get(i).is_some_and(Option::is_some);
        let labeled = |label: &'static str, input: Entity<TextInput>| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().text_color(dim()).child(label))
                .child(input)
        };
        let [album, album_artist, year, genre] = editor.album_inputs.clone();
        let candidates = editor.candidates.iter().enumerate().map(|(k, c)| {
            let id = c.id.clone();
            let discs = c
                .discs
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(" + ");
            let about = [c.date.as_str(), c.country.as_str(), c.label.as_str()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            div()
                .id(("release", k))
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .hover(|s| s.bg(glass()))
                .child(two_lines(
                    format!("{} — {}", c.title, c.artist),
                    format!("{about} · {discs} tracks"),
                ))
                .on_click(cx.listener(move |this, _, _, cx| this.use_release(id.clone(), cx)))
        });
        let rows = editor
            .rows
            .iter()
            .enumerate()
            .map(|(i, [disc, track, title, artist])| {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(52.)).flex_none().child(disc.clone()))
                    .child(div().w(px(52.)).flex_none().child(track.clone()))
                    .child(div().flex_1().min_w(px(0.)).child(title.clone()))
                    .child(div().w(relative(0.3)).flex_none().child(artist.clone()))
                    .child(
                        div()
                            .w(px(16.))
                            .flex_none()
                            .text_color(rgb(if found(i) { TEXT } else { DIM }))
                            .child(if found(i) { "✓" } else { "·" }),
                    )
            });
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(weight(FontWeight::BOLD, true))
                                    .child("Edit tags"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(dim())
                                    .truncate()
                                    .child(editor.album.name.clone()),
                            ),
                    )
                    .child(button(
                        "musicbrainz",
                        "Find on MusicBrainz",
                        cx.listener(|this, _, _, cx| this.find_on_musicbrainz(cx)),
                    ))
                    .when(can_save, |d| d.child(button(
                        "save-tags",
                        "Save",
                        cx.listener(|this, _, _, cx| this.save_tags(cx)),
                    )))
                    .when(!can_save, |d| d.child(
                        div().px_3().py_1().opacity(0.5).child(if editor.busy { "Working..." } else { "Save" })
                    ))
                    .child(button(
                        "cancel-tags",
                        "Cancel",
                        cx.listener(|this, _, _, cx| {
                            this.editor = None;
                            cx.notify();
                        }),
                    )),
            )
            .child(div().text_color(self.accent).child(editor.message.clone()))
            .when(!editor.local, |d| d.child(
                div()
                    .flex()
                    .items_end()
                    .gap_2()
                    .child(div().w(px(360.)).child(labeled(
                        "Music folder on this PC (Enter to check)",
                        editor.folder.clone(),
                    )))
                    .child(div().w(px(300.)).child(labeled(
                        "Server folder for absolute paths (optional)",
                        editor.prefix.clone(),
                    ))),
            ))
            .when(!editor.candidates.is_empty(), |d| {
                d.child(
                    div()
                        .id("releases")
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .children(candidates),
                )
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(div().flex_1().child(labeled("Album", album)))
                    .child(div().flex_1().child(labeled("Album artist", album_artist)))
                    .child(div().w(px(80.)).child(labeled("Year", year)))
                    .child(div().w(px(160.)).child(labeled("Genre", genre))),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .text_xs()
                    .text_color(dim())
                    .child(div().w(px(52.)).child("Disc"))
                    .child(div().w(px(52.)).child("Track"))
                    .child(div().flex_1().child("Title"))
                    .child(div().w(relative(0.3)).child("Artist"))
                    .child(div().w(px(16.))),
            )
            .child(
                div()
                    .id("tag-rows")
                    .flex_1()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(rows),
            )
            .into_any_element()
    }

    fn toggle_gallery(&mut self, cx: &mut Context<Self>) {
        self.settings.gallery = !self.settings.gallery;
        self.leave_album_page();
        self.save_settings(cx);
    }

    fn star_song(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(song) = self.detail.songs().get(ix).cloned() else { return };
        let was_starred = song.starred.is_some();
        self.toggle_field(LibraryField::Song(song.id.clone()), was_starred as u8, 1, cx);
        scrobble::love(
            &self.settings.scrobble,
            song.id.source(),
            &song.artist,
            &song.title,
            !was_starred,
        );
    }

    fn star_current(&mut self, cx: &mut Context<Self>) {
        let Some(song) = self.queue.current().cloned() else { return };
        let was_starred = song.starred.is_some();
        self.toggle_field(LibraryField::Song(song.id.clone()), was_starred as u8, 1, cx);
        scrobble::love(
            &self.settings.scrobble,
            song.id.source(),
            &song.artist,
            &song.title,
            !was_starred,
        );
    }

    /// The artists by name, each opening their page; plain text when the source can't say who
    /// they are.
    fn artist_links(&self, place: &'static str, credits: &[Credit], plain: &str, cx: &mut Context<Self>) -> Div {
        let row = div().flex().min_w(px(0.)).overflow_hidden().whitespace_nowrap();
        if credits.is_empty() {
            return row.child(div().truncate().child(plain.to_owned()));
        }
        row.children(credits.iter().enumerate().map(|(ix, credit)| {
            let (id, name) = (credit.id.clone(), credit.name.clone());
            let link = div()
                .id((place, ix))
                .cursor_pointer()
                .hover(|s| s.text_color(self.accent))
                .child(credit.name.clone())
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.open(Open::Artist(id.clone(), name.clone()), cx);
                }));
            div().flex().flex_none().child(link).when(ix + 1 < credits.len(), |d| d.child(",\u{a0}"))
        }))
    }

    fn star_album(&mut self, cx: &mut Context<Self>) {
        let Detail::Album(album, _) = &self.detail else { return };
        self.toggle_field(LibraryField::Album(album.id.clone()), album.starred.is_some() as u8, 1, cx);
    }

    fn rate_album(&mut self, star: u8, cx: &mut Context<Self>) {
        let Detail::Album(album, _) = &self.detail else { return };
        self.toggle_field(LibraryField::Rating(album.id.clone()), album.user_rating, star, cx);
    }

    fn toggle_field(&mut self, field: LibraryField, current: u8, selected: u8, cx: &mut Context<Self>) {
        let desired = self.pending_edits.get(&field).copied().unwrap_or(current);
        self.save_field(field, if desired == selected { 0 } else { selected }, cx);
    }

    // Serialize writes per field. Keep the visible model at the last confirmed
    // value and coalesce clicks during a write into the latest requested value.
    fn save_field(&mut self, field: LibraryField, value: u8, cx: &mut Context<Self>) {
        self.failed_edit = None;
        cx.notify();
        let Some(provider) = self.sources.provider(field.source()) else {
            self.failed_edit = Some((field, value));
            return;
        };
        if self.pending_edits.insert(field.clone(), value).is_some() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let key = field.clone();
            let writer = provider.clone();
            let result = cx.background_spawn(async move { key.write(&*writer, value) }).await;
            this.update(cx, |this, cx| {
                let Some(latest) = this.pending_edits.remove(&field) else { return };
                cx.notify();
                if !this.sources.provider(field.source()).is_some_and(|p| Arc::ptr_eq(&p, &provider)) {
                    return;
                }
                if result.is_ok() {
                    field.update_detail(&mut this.detail, value);
                    if let LibraryField::Song(id) = &field {
                        this.queue.set_starred(id, value != 0);
                    }
                    if let Some((detail, ..)) = &mut this.saved_results {
                        field.update_detail(detail, value);
                    }
                    if let List::Albums(albums) = &mut this.list {
                        for album in albums {
                            field.update_album(album, value);
                        }
                    }
                } else if latest == value
                    && (field.matches(&this.detail)
                        || matches!(&field, LibraryField::Song(id) if this.queue.current().is_some_and(|s| s.id == *id)))
                {
                    this.failed_edit = Some((field.clone(), value));
                }
                if latest != value {
                    this.save_field(field, latest, cx);
                }
            }).ok();
        }).detach();
    }

    // ---- Playback ----

    fn play_detail(&mut self, start: usize, cx: &mut Context<Self>) {
        if self.detail.songs().is_empty() {
            self.status = "No playable songs in this collection".into();
            cx.notify();
            return;
        }
        self.play_seq += 1;
        let song = match &self.detail {
            Detail::Playlist(p, tracks, _) => self.queue.play_playlist(p.clone(), tracks.clone(), start),
            detail => self.queue.play(detail.songs().to_vec(), start),
        };
        self.play_song(song, cx);
    }

    fn enqueue(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(song) = self.detail.songs().get(ix).cloned() else {
            return;
        };
        self.queue.enqueue(song);
        if self.queue.current().is_none() {
            self.play_seq += 1;
            let next = self.queue.next(false);
            self.play_song(next, cx);
        }
        cx.notify();
    }

    /// `None` stops, like Lollypop when there's no next track.
    fn play_song(&mut self, song: Option<Track>, cx: &mut Context<Self>) {
        if let Some(audio) = &mut self.audio {
            let was_live = audio.live.take().is_some();
            audio.player.clear();
            // A queued seek belongs exclusively to the old decoder.
            if audio.seeking || was_live {
                audio.player = Arc::new(rodio::Player::connect_new(audio._device.mixer()));
                audio.player.set_volume(self.settings.volume.powi(3));
                // Paused until `start`, like a cleared one: otherwise a song that can't be
                // opened would count as finished, and its error would go with it.
                audio.player.pause();
                audio.seeking = false;
                audio.queued_seek = None;
            }
        }
        self.appended = None;
        self.loading = None;
        self.play_error = None;
        self.soloist_offer = None;
        self.remote = false;
        cx.notify();
        if let Some(song) = &song
            && let Some(player) = self.soloist_for(song.id.source())
        {
            player.play(song.id.as_str(), soloist::length(song));
            self.loading = Some(song.id.clone());
            self.remote = true;
            return;
        }
        if let Some(soloist) = &self.soloist {
            soloist.player().stop();
        }
        let Some(song) = song else { return };
        match std::mem::take(&mut self.prefetch) {
            Prefetch::Ready(id, track) if id == song.id => return self.start(song, track, cx),
            // Already opening: `opened` starts it when it's ready.
            Prefetch::Opening(id) if id == song.id => {
                self.loading = Some(id.clone());
                self.prefetch = Prefetch::Opening(id);
                return;
            }
            other => self.prefetch = other,
        }
        self.loading = Some(song.id.clone());
        self.open_track(song, cx);
    }

    /// Open `song` in the background, then play it if it's still wanted, or keep it for later.
    fn open_track(&mut self, song: Track, cx: &mut Context<Self>) {
        let Some(provider) = self.sources.provider(song.id.source()) else {
            self.loading = None;
            self.status = format!("{} is not playable from this source", song.title).into();
            cx.notify();
            return;
        };
        let owner = provider.clone();
        cx.spawn(async move |this, cx| {
            let s = song.clone();
            let decoded = cx
                .background_spawn(async move { stream::open_for_playback(&*provider, &s) })
                .await;
            this.update(cx, |this, cx| {
                if this.sources.provider(owner.id()).is_some_and(|p| Arc::ptr_eq(&p, &owner)) {
                    this.opened(song, decoded, cx);
                }
            }).ok();
        })
        .detach();
    }

    fn opened(&mut self, song: Track, decoded: Result<Decoded>, cx: &mut Context<Self>) {
        let wanted_now = self.loading.as_ref() == Some(&song.id);
        let prefetching = matches!(&self.prefetch, Prefetch::Opening(id) if *id == song.id);
        if prefetching {
            self.prefetch = Prefetch::None;
        }
        match decoded {
            Ok(decoded) if wanted_now => {
                self.loading = None;
                self.start(song, decoded, cx);
            }
            Ok(decoded) if prefetching => self.prefetch = Prefetch::Ready(song.id, decoded),
            Ok(_) => {} // superseded
            Err(e) if wanted_now => {
                self.loading = None;
                self.status = format!("Can't play {}: {e:#}", song.title).into();
                self.play_error = Some(format!("Can't play: {e:#}").into());
                if crate::spotify::refused(&e) && crate::soloist::supported() {
                    self.play_error = Some(e.to_string().into());
                    self.soloist_offer = Some(song.id.source().clone());
                }
                cx.notify();
            }
            Err(_) => {} // a failed prefetch just means opening it again later
        }
    }

    fn start(&mut self, song: Track, decoded: Decoded, cx: &mut Context<Self>) {
        let Some(audio) = &mut self.audio else { return };
        audio.live = decoded.live;
        audio.player.append(crate::audio_tap::TapSource::new(
            decoded.decoder,
            audio.tap.clone(),
        ));
        audio.player.play();
        self.track_started(song, cx);
    }

    /// Reset play counting and announce "now playing".
    /// Plays a radio station of tracks like `seed`: the service's own, which goes on as long
    /// as there's music like it (`top_up_radio`).
    fn start_radio(&mut self, seed: crate::provider::RadioSeed, cx: &mut Context<Self>) {
        let source = match &seed {
            crate::provider::RadioSeed::Track(id) => id.source().clone(),
            crate::provider::RadioSeed::Album(id) => id.source().clone(),
            crate::provider::RadioSeed::Playlist(id) => id.source().clone(),
        };
        if !self.use_source(&source, cx) {
            return;
        }
        let Some(provider) = self.sources.provider(&source).filter(|p| p.has_radio()) else {
            return;
        };
        self.status = "Starting radio…".into();
        self.play_seq += 1;
        let seq = self.play_seq;
        cx.notify();
        let epoch = self.source_epoch;
        let ask = seed.clone();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { provider.radio(&ask, None) }).await;
            this.update(cx, |this, cx| {
                if !is_current(epoch, this.source_epoch) || seq != this.play_seq {
                    return;
                }
                match result {
                    Ok((tracks, _)) if tracks.is_empty() => this.status = "No radio for that".into(),
                    Ok((tracks, from)) => {
                        this.status = SharedString::default();
                        let first = this.queue.play(tracks, 0);
                        this.station_seq += 1;
                        this.queue.radio = Some(queue::RadioState { seed, from, fetching: false });
                        this.play_song(first, cx);
                    }
                    Err(e) => this.status = format!("Radio: {e:#}").into(),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Keeps a radio station going: when a few songs are left, the service's next stretch is
    /// added; when the service ends the station, a new one starts from the last song, so it
    /// keeps playing similar music.
    fn top_up_radio(&mut self, cx: &mut Context<Self>) {
        const LOW: usize = 3;
        let Some(radio) = self.queue.radio.as_ref() else {
            return;
        };
        if radio.fetching || self.queue.remaining() > LOW {
            return;
        }
        let (seed, from) = match (&radio.from, self.queue.last()) {
            (Some(from), _) => (radio.seed.clone(), Some(from.clone())),
            (None, Some(last)) => (crate::provider::RadioSeed::Track(last.id.clone()), None),
            (None, None) => return,
        };
        let source = match &seed {
            crate::provider::RadioSeed::Track(id) => id.source().clone(),
            crate::provider::RadioSeed::Album(id) => id.source().clone(),
            crate::provider::RadioSeed::Playlist(id) => id.source().clone(),
        };
        let Some(provider) = self.sources.provider(&source) else {
            return;
        };
        if let Some(radio) = self.queue.radio.as_mut() {
            radio.fetching = true;
        }
        let station = self.station_seq;
        let ask = seed.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { provider.radio(&ask, from.as_deref()) })
                .await;
            this.update(cx, |this, cx| {
                if this.station_seq != station { return; }
                let Some(radio) = this.queue.radio.as_mut() else {
                    return;
                };
                radio.fetching = false;
                match result {
                    Ok((tracks, from)) => {
                        radio.seed = seed;
                        radio.from = from;
                        this.queue.extend(tracks);
                        this.prefetch_next(cx);
                    }
                    Err(e) => eprintln!("radio: {e:#}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn track_started(&mut self, song: Track, cx: &mut Context<Self>) {
        self.history.entry(song.id.source().clone()).or_default().played(&song);
        self.top_up_radio(cx);
        self.listening = ListeningTime::default();
        self.scrobbled = false;
        self.track_started_at = scrobble::now_unix();
        self.prefetch = Prefetch::None;
        if queue::should_scrobble(song.duration) {
            scrobble::now_playing(&self.settings.scrobble, &song);
            if let Some(provider) = self.sources.provider(song.id.source()) {
                let id = song.id.clone();
                cx.background_spawn(async move { provider.scrobble(&id, false) })
                    .detach();
            }
        }
        cx.notify();
    }

    /// What the player bar and Now Playing page show of playback: the song, the whole
    /// second the bar and clock are on, whether it's playing, whether a new song is loading
    /// and what that's waiting for. Ticking only notifies when one of these changes, so
    /// playback doesn't rebuild the whole page four times a second with the same picture.
    fn playback_shown(&self) -> (Option<TrackId>, u64, bool, bool, Option<&'static str>) {
        let (position, playing) = self.playback();
        (
            self.queue.current().map(|s| s.id.clone()),
            position.as_secs(),
            playing,
            self.loading.is_some(),
            self.soloist_note(),
        )
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        self.poll_youtube_login(cx);
        self.poll_apple_login(cx);
        self.drain_login_poll(cx);
        self.tick_soloist_setup(cx);
        self.tick_playback(cx);
        let now = self.playback_shown();
        if now != self.playback_last {
            self.playback_last = now;
            cx.notify();
        }
    }

    fn tick_playback(&mut self, cx: &mut Context<Self>) {
        if self.remote {
            return self.tick_soloist(cx);
        }
        let Some(audio) = &self.audio else { return };
        let (paused, queued, pos) = (
            audio.player.is_paused(),
            audio.player.len(),
            audio.player.get_pos(),
        );
        if self.loading.is_some() || paused || audio.seeking {
            self.listening.last = None;
            return;
        }
        let Some(song) = self.queue.current().cloned() else {
            return;
        };
        // The track queued for a gapless join has started playing.
        if self.appended.is_some() && queued <= 1 {
            let appended = self.appended.take();
            match self.queue.next(true) {
                Some(next) if Some(&next.id) == appended.as_ref() => self.track_started(next, cx),
                other => self.play_song(other, cx), // the queue changed after the join was set up
            }
            return;
        }
        if queued == 0 {
            if audio.live.is_some() {
                self.play_song(None, cx);
                self.play_error = Some("The live broadcast stopped delivering audio.".into());
                return;
            }
            let next = self.queue.next(true);
            self.play_or_next_album(next, Some(song.album_id.clone()), cx);
            return;
        }
        if audio.live.is_some() {
            return;
        }
        self.record_progress(&song, pos, cx);
        if song.duration > 0 {
            let remaining = (song.duration as u64 * 1000).saturating_sub(pos.as_millis() as u64);
            if remaining < PREFETCH_MS {
                self.prefetch_next(cx);
            }
            if remaining < APPEND_MS && self.appended.is_none() {
                self.append_next();
            }
        } else if pos.as_millis() >= 5_000 {
            self.prefetch_next(cx);
        }
    }

    fn record_progress(&mut self, song: &Track, pos: Duration, cx: &mut Context<Self>) {
        self.listening.observe(pos, Instant::now());
        if !self.scrobbled
            && queue::counts_as_played(song.duration, self.listening.heard.as_secs() as u32)
            && queue::should_scrobble(song.duration)
        {
            self.scrobbled = true;
            scrobble::submit(&self.settings.scrobble, song, self.track_started_at);
            if let Some(provider) = self.sources.provider(song.id.source()) {
                let id = song.id.clone();
                cx.background_spawn(async move { provider.scrobble(&id, true) }).detach();
            }
        }
    }

    fn prefetch_next(&mut self, cx: &mut Context<Self>) {
        let Some(next) = self.queue.peek_next(true).cloned() else {
            return;
        };
        let have = match &self.prefetch {
            Prefetch::Opening(id) | Prefetch::Ready(id, _) => *id == next.id,
            Prefetch::None => false,
        };
        if have || self.appended.is_some() {
            return;
        }
        if crate::soloist::ready(next.id.source()) {
            // Spotify's player opens its own songs, but takes a few seconds to start. One that
            // has failed is only started again for a song that's wanted now.
            if self.soloist.is_none() {
                self.soloist_for(next.id.source());
            }
            return;
        }
        self.prefetch = Prefetch::Opening(next.id.clone());
        self.open_track(next, cx);
    }

    fn append_next(&mut self) {
        // Rodio cannot retract a single appended decoder on account removal.
        // Keep cross-account transitions in prefetch until the current song ends.
        if self.queue.current().zip(self.queue.peek_next(true))
            .is_some_and(|(now, next)| now.id.source() != next.id.source()) {
            return;
        }
        let Some(next) = self.queue.peek_next(true) else {
            return;
        };
        let Some(audio) = &self.audio else { return };
        match std::mem::take(&mut self.prefetch) {
            Prefetch::Ready(id, track) if id == next.id && track.live.is_none() => {
                audio.player.append(crate::audio_tap::TapSource::new(
                    track.decoder,
                    audio.tap.clone(),
                ));
                self.appended = Some(id);
            }
            other => self.prefetch = other,
        }
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        self.listening.last = None;
        self.play_seq += 1;
        if self.remote {
            if let Some(soloist) = &self.soloist
                && self.loading.is_none()
            {
                match soloist.player().position() {
                    (_, true) => soloist.player().pause(),
                    (_, false) => soloist.player().resume(),
                }
            }
            return cx.notify();
        }
        let Some(audio) = &self.audio else { return };
        if audio.player.empty() {
            if self.loading.is_none() {
                let current = self.queue.current().cloned();
                self.play_song(current, cx);
            }
        } else if audio.player.is_paused() {
            audio.player.play();
        } else {
            audio.player.pause();
        }
        cx.notify();
    }

    fn next(&mut self, cx: &mut Context<Self>) {
        self.play_seq += 1;
        let after = self.queue.current().map(|song| song.album_id.clone());
        let next = self.queue.next(false);
        self.play_or_next_album(next, after, cx);
    }

    fn prev(&mut self, cx: &mut Context<Self>) {
        self.play_seq += 1;
        if self.position() > Duration::from_millis(queue::PREVIOUS_THRESHOLD_MS) {
            self.seek(Duration::ZERO, cx);
            return;
        }
        let prev = self.queue.prev();
        self.play_song(prev, cx);
    }

    /// A slider's let go: a seek bar dragged seeks to where it was left.
    fn end_drag(&mut self, cx: &mut Context<Self>) {
        if self.settings_save.is_some() {
            self.save_settings(cx);
        }
        if self.drag.take().is_some() && self.sidebar_dragged {
            self.sidebar_dragged = false;
            self.save_settings(cx);
        }
        if let Some(share) = self.scrub.take() {
            let length = self.queue.current().map_or(0, |s| s.duration);
            self.seek(Duration::from_secs_f32(share * length as f32), cx);
        }
    }

    /// Where on the seek bar `x` is, as a share of the song.
    fn seek_share(&self, x: Pixels) -> f32 {
        let b = self.seek_bounds.get();
        if b.size.width > px(0.) {
            (f32::from(x - b.left()) / f32::from(b.size.width)).clamp(0., 1.)
        } else {
            0.
        }
    }

    fn seek(&mut self, to: Duration, cx: &mut Context<Self>) {
        if self.audio.as_ref().is_some_and(|audio| audio.live.is_some()) {
            return;
        }
        self.listening.last = None;
        let Some(song) = self.queue.current() else { return };
        let end = Duration::from_secs(song.duration as u64).saturating_sub(Duration::from_secs(1));
        let to = to.min(end);
        if self.remote {
            if let Some(soloist) = &self.soloist {
                soloist.player().seek(to);
            }
            return cx.notify();
        }
        let Some(audio) = &mut self.audio else { return };
        if audio.player.empty() { return; }
        if audio.seeking {
            audio.queued_seek = Some(to);
            return;
        }
        audio.seeking = true;
        let player = audio.player.clone();
        let id = song.id.clone();
        cx.spawn(async move |this, cx| {
            let target = player.clone();
            let result = cx.background_spawn(async move {
                target.try_seek(to).map_err(|error| error.to_string())
            }).await;
            this.update(cx, |this, cx| {
                let Some(audio) = &mut this.audio else { return };
                if !Arc::ptr_eq(&audio.player, &player) { return; }
                audio.seeking = false;
                let queued = audio.queued_seek.take();
                if this.queue.current().is_none_or(|song| song.id != id) { return; }
                if let Some(next) = queued {
                    this.seek(next, cx);
                } else if let Err(error) = result {
                    this.status = format!("Could not seek: {error}").into();
                }
                cx.notify();
            }).ok();
        }).detach();
        cx.notify();
    }

    /// `level` is the slider position; the audio gets its cube, like Lollypop's CUBIC volume.
    fn set_volume(&mut self, level: f32, cx: &mut Context<Self>) {
        let level = level.clamp(0., 1.);
        if self.settings.volume == level { return; }
        self.settings.volume = level;
        self.apply_volume();
        self.schedule_settings_save(cx);
    }

    fn apply_volume(&mut self) {
        self.settings.volume = self.settings.volume.clamp(0., 1.);
        if let Some(audio) = &self.audio {
            audio.player.set_volume(self.settings.volume.powi(3));
        }
        if let Some(soloist) = &self.soloist {
            soloist.player().set_volume(self.settings.volume);
        }
    }

    fn set_volume_at(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let bounds = self.volume_bounds.get();
        if bounds.size.width > px(0.) {
            self.set_volume(
                f32::from(x - bounds.left()) / f32::from(bounds.size.width),
                cx,
            );
        }
    }

    fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        if self.settings.volume > 0. {
            self.unmuted = self.settings.volume;
            self.set_volume(0., cx);
        } else {
            self.set_volume(self.unmuted.max(0.05), cx);
        }
    }

    fn set_shuffle(&mut self, mode: Shuffle, cx: &mut Context<Self>) {
        if self.queue.shuffle() == Shuffle::Albums && mode != Shuffle::Albums {
            self.play_seq += 1;
        }
        self.queue.set_shuffle(mode);
        self.prefetch = Prefetch::None;
        self.settings.shuffle = mode;
        self.save_settings(cx);
    }

    /// Plays `song`; with nothing left and album shuffle on, starts a random album other
    /// than `after` from the same source instead.
    fn play_or_next_album(
        &mut self,
        song: Option<Track>,
        after: Option<AlbumId>,
        cx: &mut Context<Self>,
    ) {
        let after = after.filter(|_| song.is_none() && self.queue.shuffle() == Shuffle::Albums);
        let Some(after) = after else {
            return self.play_song(song, cx);
        };
        let Some(provider) = self.sources.provider(after.source()) else {
            return self.play_song(None, cx);
        };
        self.play_song(None, cx);
        let seq = self.play_seq;
        let owner = provider.clone();
        // ponytail: lists every album at each album change; cache per source if a big
        // Navidrome makes the gap noticeable.
        cx.spawn(async move |this, cx| {
            let albums = cx
                .background_spawn(async move { provider.albums(AlbumList::All) })
                .await;
            this.update(cx, |this, cx| {
                // Turned off, or something else started, while the list loaded.
                if this.sources.provider(owner.id()).is_none_or(|p| !Arc::ptr_eq(&p, &owner)) { return; }
                if seq != this.play_seq || this.queue.shuffle() != Shuffle::Albums || this.queue.current().is_some() {
                    return;
                }
                let next = albums.ok().and_then(|albums| {
                    queue::pick_album(&albums, &after, &mut fastrand::Rng::new())
                        .map(|a| a.id.clone())
                });
                if let Some(id) = next {
                    this.load_collection(Collection::Album(id), None, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn cycle_repeat(&mut self, cx: &mut Context<Self>) {
        self.queue.repeat = self.queue.repeat.cycle();
        self.settings.repeat = self.queue.repeat;
        self.save_settings(cx);
    }

    fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.editor = None;
        let filter = cx.new(|cx| TextInput::new("Filter fonts", false, cx));
        cx.subscribe(&filter, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let names = cx
            .text_system()
            .all_font_names()
            .into_iter()
            .map(Into::into)
            .collect();
        let saved_app = self.settings.discord_app_id.clone();
        let discord_app = cx.new(|cx| {
            let mut input = TextInput::new(discord::DEFAULT_APP_ID, false, cx);
            input.set_text(&saved_app, cx);
            input
        });
        cx.subscribe(&discord_app, |this, input, _: &InputEvent, cx| {
            let id = input.read(cx).text().trim().to_owned();
            if id != this.settings.discord_app_id {
                this.settings.discord_app_id = id;
                this.save_settings(cx);
            }
        })
        .detach();
        let saved_lb_url = self.settings.scrobble.listenbrainz.url.clone();
        let lb_url = cx.new(|cx| {
            let mut input = TextInput::new(scrobble::LISTENBRAINZ_DEFAULT_URL, false, cx);
            input.set_text(&saved_lb_url, cx);
            input
        });
        cx.subscribe(&lb_url, |this, input, _: &InputEvent, cx| {
            let url = input.read(cx).text().trim().to_owned();
            if url != this.settings.scrobble.listenbrainz.url {
                this.settings.scrobble.listenbrainz.url = url;
                this.save_settings(cx);
            }
        })
        .detach();
        let saved_lb_token = scrobble::listenbrainz_token().unwrap_or_default();
        let lb_token = cx.new(|cx| {
            let mut input = TextInput::new("User token from listenbrainz.org/settings", true, cx);
            input.set_text(&saved_lb_token, cx);
            input
        });
        let saved_lfm_key = self.settings.scrobble.lastfm.api_key.clone();
        let lfm_key = cx.new(|cx| {
            let mut input = TextInput::new("Last.fm API key", false, cx);
            input.set_text(&saved_lfm_key, cx);
            input
        });
        cx.subscribe(&lfm_key, |this, input, _: &InputEvent, cx| {
            let key = input.read(cx).text().trim().to_owned();
            if key != this.settings.scrobble.lastfm.api_key {
                this.settings.scrobble.lastfm.api_key = key;
                this.save_settings(cx);
            }
        })
        .detach();
        let saved_lfm_secret = scrobble::lastfm_secret().unwrap_or_default();
        let lfm_secret = cx.new(|cx| {
            let mut input = TextInput::new("Last.fm shared secret", true, cx);
            input.set_text(&saved_lfm_secret, cx);
            input
        });
        self.settings_pane = Some(SettingsPane {
            tab: SettingsTab::Appearance,
            filter,
            discord_app,
            lb_url,
            lb_token,
            lb_status: SharedString::default(),
            lfm_key,
            lfm_secret,
            lfm_pending_token: None,
            lfm_status: SharedString::default(),
            names,
            font_menu: false,
            on_font_button: false,
            message: SharedString::default(),
            default_slider: Default::default(),
            xrb_sliders: Default::default(),
            aero_sliders: Default::default(),
        });
        cx.notify();
    }

    fn connect_listenbrainz(&mut self, cx: &mut Context<Self>) {
        let Some(pane) = &mut self.settings_pane else { return };
        let url = pane.lb_url.read(cx).text().trim().to_owned();
        let token = pane.lb_token.read(cx).text().trim().to_owned();
        pane.lb_status = "Validating token…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    let user = scrobble::validate_listenbrainz(&url, &token)?;
                    scrobble::save_listenbrainz_token(&token)?;
                    Ok::<_, anyhow::Error>((url, user))
                })
                .await;
            this.update(cx, |this, cx| {
                match res {
                    Ok((url, user)) => {
                        this.settings.scrobble.listenbrainz.url = if url.is_empty() {
                            scrobble::LISTENBRAINZ_DEFAULT_URL.into()
                        } else {
                            url
                        };
                        this.settings.scrobble.listenbrainz.username = user.clone();
                        this.settings.scrobble.listenbrainz.enabled = true;
                        this.save_settings(cx);
                        scrobble::flush(&this.settings.scrobble);
                        if let Some(pane) = &mut this.settings_pane {
                            pane.lb_status = format!("Connected as {user}").into();
                        }
                    }
                    Err(e) => {
                        if let Some(pane) = &mut this.settings_pane {
                            pane.lb_status = format!("{e:#}").into();
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn disconnect_listenbrainz(&mut self, cx: &mut Context<Self>) {
        scrobble::clear_listenbrainz_token();
        self.settings.scrobble.listenbrainz.enabled = false;
        self.settings.scrobble.listenbrainz.username.clear();
        self.save_settings(cx);
        if let Some(pane) = &mut self.settings_pane {
            pane.lb_token.update(cx, |i, cx| i.set_text("", cx));
            pane.lb_status = "Disconnected".into();
        }
        cx.notify();
    }

    fn start_lastfm_auth(&mut self, cx: &mut Context<Self>) {
        let Some(pane) = &mut self.settings_pane else { return };
        let api_key = pane.lfm_key.read(cx).text().trim().to_owned();
        let secret = pane.lfm_secret.read(cx).text().trim().to_owned();
        pane.lfm_status = "Requesting Last.fm auth token…".into();
        pane.lfm_pending_token = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    let token = scrobble::lastfm_get_token(&api_key, &secret)?;
                    scrobble::save_lastfm_secret(&secret)?;
                    let url = scrobble::lastfm_auth_url(&api_key, &token);
                    Ok::<_, anyhow::Error>((api_key, token, url))
                })
                .await;
            this.update(cx, |this, cx| {
                match res {
                    Ok((api_key, token, url)) => {
                        this.settings.scrobble.lastfm.api_key = api_key;
                        this.save_settings(cx);
                        cx.open_url(&url);
                        if let Some(pane) = &mut this.settings_pane {
                            pane.lfm_pending_token = Some(token);
                            pane.lfm_status =
                                "Approve LARPlayer in your browser, then click Complete sign-in.".into();
                        }
                    }
                    Err(e) => {
                        if let Some(pane) = &mut this.settings_pane {
                            pane.lfm_status = format!("{e:#}").into();
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn finish_lastfm_auth(&mut self, cx: &mut Context<Self>) {
        let Some(pane) = &mut self.settings_pane else { return };
        let Some(token) = pane.lfm_pending_token.clone() else { return };
        let api_key = pane.lfm_key.read(cx).text().trim().to_owned();
        let secret = pane.lfm_secret.read(cx).text().trim().to_owned();
        pane.lfm_status = "Completing Last.fm sign-in…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    let (sk, user) = scrobble::lastfm_get_session(&api_key, &secret, &token)?;
                    scrobble::save_lastfm_secret(&secret)?;
                    scrobble::save_lastfm_session(&sk)?;
                    Ok::<_, anyhow::Error>(user)
                })
                .await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(user) => {
                        this.settings.scrobble.lastfm.username = user.clone();
                        this.settings.scrobble.lastfm.enabled = true;
                        this.save_settings(cx);
                        scrobble::flush(&this.settings.scrobble);
                        if let Some(pane) = &mut this.settings_pane {
                            pane.lfm_pending_token = None;
                            pane.lfm_status = format!("Connected as {user}").into();
                        }
                    }
                    Err(e) => {
                        if let Some(pane) = &mut this.settings_pane {
                            pane.lfm_status = format!("{e:#}").into();
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn disconnect_lastfm(&mut self, cx: &mut Context<Self>) {
        scrobble::clear_lastfm_secrets();
        self.settings.scrobble.lastfm.enabled = false;
        self.settings.scrobble.lastfm.username.clear();
        self.save_settings(cx);
        if let Some(pane) = &mut self.settings_pane {
            pane.lfm_pending_token = None;
            pane.lfm_secret.update(cx, |i, cx| i.set_text("", cx));
            pane.lfm_status = "Disconnected".into();
        }
        cx.notify();
    }

    fn set_font_menu(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = &mut self.settings_pane else {
            return;
        };
        pane.font_menu = open;
        let filter = pane.filter.clone();
        if open {
            filter.update(cx, |input, cx| input.set_text("", cx));
            window.focus(&filter.focus_handle(cx), cx);
        } else {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    /// `DEFAULT_FONT` is the built-in default and empty `family` the system's UI font; neither
    /// needs a font file.
    fn set_font(&mut self, family: String, cx: &mut Context<Self>) {
        if family.is_empty() || family == DEFAULT_FONT {
            self.settings.font_file.clear();
        }
        self.settings.font = family;
        self.save_settings(cx);
        cx.notify();
    }

    /// Ask for a font file, register it, and switch to the family it brings.
    fn pick_font_file(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use font".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update(cx, |this, cx| {
                let message = match add_font_file(&path, cx) {
                    Ok(families) => match families.into_iter().next() {
                        Some(family) => {
                            this.settings.font_file = path.display().to_string();
                            this.set_font(family.clone(), cx);
                            format!("Using {family} from {}", path.display())
                        }
                        None => "That font is already installed: pick it from the list.".into(),
                    },
                    Err(e) => format!("Couldn't load {}: {e:#}", path.display()),
                };
                let names = cx
                    .text_system()
                    .all_font_names()
                    .into_iter()
                    .map(Into::into)
                    .collect();
                if let Some(pane) = &mut this.settings_pane {
                    pane.names = names;
                    pane.message = message.into();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn font_names(&self, cx: &App) -> Vec<SharedString> {
        let Some(pane) = &self.settings_pane else {
            return Vec::new();
        };
        let filter = pane.filter.read(cx).text().trim().to_lowercase();
        pane.names
            .iter()
            .filter(|n| n.as_ref() != DEFAULT_FONT && n.to_lowercase().contains(&filter))
            .cloned()
            .collect()
    }

    fn settings_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(pane) = &self.settings_pane else {
            return div().into_any_element();
        };
        // Row 0 is the built-in default font, row 1 the system's; each family shows in itself.
        let rows = cx.processor(|this, range: Range<usize>, _, cx| {
            let names = this.font_names(cx);
            range
                .map(|ix| {
                    let (label, pick, preview): (SharedString, String, Option<SharedString>) =
                        match ix {
                            0 => (
                                "Default".into(),
                                DEFAULT_FONT.into(),
                                Some(active_font(&this.settings).into()),
                            ),
                            1 => ("System".into(), String::new(), None),
                            _ => {
                                let name = names[ix - 2].clone();
                                (name.clone(), name.to_string(), Some(name))
                            }
                        };
                    let current = pick == this.settings.font;
                    div()
                        .id(("font", ix))
                        .h(px(30.))
                        .flex_none()
                        .px_2()
                        .flex()
                        .items_center()
                        .when(!stereo98(), |d| d.rounded_md())
                        .cursor_pointer()
                        .hover(|s| s.bg(glass()))
                        .when(current, |d| {
                            if stereo98() {
                                d.relative()
                                    .bg(rgb(stereo98::LIGHT))
                                    .text_color(rgb(stereo98::INK))
                                    .child(stereo98::focus_rect_inset(1.))
                            } else {
                                d.bg(glass()).text_color(this.accent)
                            }
                        })
                        .when_some(preview, |d, f| d.font_family(f))
                        .child(label)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.set_font(pick.clone(), cx);
                            this.set_font_menu(false, window, cx);
                        }))
                })
                .collect::<Vec<_>>()
        });
        let current = match self.settings.font.as_str() {
            DEFAULT_FONT => "Default".to_string(),
            "" => "System".to_string(),
            font => font.to_string(),
        };
        let menu = div()
            .w(px(320.))
            .h(px(360.))
            .p_2()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_md()
            .bg(panel())
            .border_1()
            .border_color(glass_hover())
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                if !this
                    .settings_pane
                    .as_ref()
                    .is_some_and(|p| p.on_font_button)
                {
                    this.set_font_menu(false, window, cx);
                }
            }))
            .child(pane.filter.clone())
            .child(uniform_list("fonts", self.font_names(cx).len() + 2, rows).flex_1());
        let dropdown = div()
            .relative()
            .w(px(320.))
            .child(
                div()
                    .id("font-dropdown")
                    .px_3()
                    .py_1()
                    .flex()
                    .items_center()
                    .rounded_md()
                    .bg(glass())
                    .cursor_pointer()
                    .hover(|s| s.bg(glass_hover()))
                    .when(!self.settings.font.is_empty(), |d| {
                        d.font_family(active_font(&self.settings))
                    })
                    .child(div().flex_1().truncate().child(current))
                    .child(div().text_color(dim()).child("▾"))
                    .on_hover(cx.listener(|this, hovered: &bool, _, _| {
                        if let Some(pane) = &mut this.settings_pane {
                            pane.on_font_button = *hovered;
                        }
                    }))
                    .on_click(cx.listener(|this, _, window, cx| {
                        let open = this.settings_pane.as_ref().is_some_and(|p| !p.font_menu);
                        this.set_font_menu(open, window, cx);
                    })),
            )
            .when(pane.font_menu, |d| {
                d.child(
                    deferred(
                        anchored()
                            .offset(point(px(0.), px(32.)))
                            .snap_to_window_with_margin(px(8.))
                            .child(menu),
                    )
                    .with_priority(1),
                )
            });
        let theme = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_xs().text_color(dim()).child("Theme"))
            .child(
                div().flex().gap_2().children(
                    [
                        (Theme::Album, "Default"),
                        (Theme::Xrb, "Ribbon"),
                        (Theme::Aero, "Aero"),
                        (Theme::Stereo98, "Stereo 98"),
                    ]
                    .map(|(theme, label)| {
                        button(
                            label,
                            label,
                            cx.listener(move |this, _, _, cx| {
                                this.settings.theme = theme;
                                this.save_settings(cx);
                                cx.notify();
                            }),
                        )
                        .when(self.settings.theme == theme, |d| {
                            selected_button(d, self.accent)
                        })
                    }),
                ),
            );
        #[cfg(windows)]
        let theme = theme.child(self.tick_box(
            "themed-window-controls",
            "Match window controls to theme",
            self.settings.themed_window_controls,
            |s| &mut s.themed_window_controls,
            cx,
        ));
        let theme = theme
            .child(self.tick_box(
                "pause-unfocused",
                "Pause animations when the window isn't focused",
                self.settings.pause_unfocused,
                |s| &mut s.pause_unfocused,
                cx,
            ))
            .child(self.tick_box(
                "full-rate-unfocused",
                "Keep the full frame rate when the window isn't focused (from the next launch)",
                self.settings.full_rate_unfocused,
                |s| &mut s.full_rate_unfocused,
                cx,
            ))
            .when(self.settings.theme == Theme::Stereo98, |d| {
                d.child(self.tick_box(
                    "stereo98-adaptive",
                    "Adapt title bar and VFD colours to album cover",
                    self.settings.stereo98.adaptive_colour,
                    |s| &mut s.stereo98.adaptive_colour,
                    cx,
                ))
            })
            .when(self.settings.theme == Theme::Album, |d| {
                let look = self.settings.default_look;
                d.child(div().mt_2().text_xs().text_color(dim()).child("Backdrop"))
                    .child(div().flex().gap_2().children(
                        [
                            (DefaultTone::Adaptive, "Adaptive"),
                            (DefaultTone::Dark, "Dark"),
                            (DefaultTone::Light, "Light"),
                        ]
                        .map(|(tone, label)| {
                            button(
                                label,
                                label,
                                cx.listener(move |this, _, _, cx| {
                                    this.settings.default_look.tone = tone;
                                    this.save_settings(cx);
                                    cx.notify();
                                }),
                            )
                            .when(look.tone == tone, |d| {
                                d.bg(glass_hover()).text_color(self.accent)
                            })
                        }),
                    ))
                    .when(look.tone == DefaultTone::Adaptive, |d| {
                        d.child(self.tick_box(
                            "default-adaptive-colour",
                            "Colours from the album",
                            look.adaptive_colour,
                            |s| &mut s.default_look.adaptive_colour,
                            cx,
                        ))
                        .child(self.look_slider(
                            "default-hue",
                            "Colour",
                            look.hue,
                            pane.default_slider.clone(),
                            |s| &mut s.default_look.hue,
                            DefaultLook::default().hue,
                            !look.adaptive_colour,
                            cx,
                        ))
                    })
            })
            .when(self.settings.theme == Theme::Xrb, |d| {
                let bounds = &pane.xrb_sliders;
                #[cfg(not(target_os = "macos"))]
                let d = d.child(div().flex().gap_2().children(
                    [
                        (config::XrbStyle::Ribbon, "Modern"),
                        (config::XrbStyle::Classic, "Classic"),
                    ]
                    .map(|(style, label)| {
                        button(
                            label,
                            label,
                            cx.listener(move |this, _, _, cx| {
                                this.settings.xrb.style = style;
                                this.save_settings(cx);
                                cx.notify();
                            }),
                        )
                        .when(self.settings.xrb.style == style, |d| {
                            d.bg(glass_hover()).text_color(self.accent)
                        })
                    }),
                ));
                d.child(self.look_slider(
                    "xrb-glow",
                    "Fold glow",
                    self.settings.xrb.glow,
                    bounds[0].clone(),
                    |s| &mut s.xrb.glow,
                    XrbLook::default().glow,
                    true,
                    cx,
                ))
                .child(self.look_slider(
                    "xrb-height",
                    "Sheet height",
                    self.settings.xrb.height,
                    bounds[1].clone(),
                    |s| &mut s.xrb.height,
                    XrbLook::default().height,
                    true,
                    cx,
                ))
                .child(self.look_slider(
                    "xrb-intensity",
                    "Intensity",
                    self.settings.xrb.intensity,
                    bounds[2].clone(),
                    |s| &mut s.xrb.intensity,
                    XrbLook::default().intensity,
                    true,
                    cx,
                ))
                .child(self.look_slider(
                    "xrb-ripple",
                    "Ripple",
                    self.settings.xrb.ripple,
                    bounds[3].clone(),
                    |s| &mut s.xrb.ripple,
                    XrbLook::default().ripple,
                    true,
                    cx,
                ))
                .child(self.look_slider(
                    "xrb-position",
                    "Position",
                    self.settings.xrb.position,
                    bounds[4].clone(),
                    |s| &mut s.xrb.position,
                    XrbLook::default().position,
                    true,
                    cx,
                ))
                .child(self.look_slider(
                    "xrb-speed",
                    "Speed",
                    self.settings.xrb.speed,
                    bounds[5].clone(),
                    |s| &mut s.xrb.speed,
                    XrbLook::default().speed,
                    true,
                    cx,
                ))
                .child(self.look_slider(
                    "xrb-sparkles",
                    "Sparkles",
                    self.settings.xrb.sparkles,
                    bounds[6].clone(),
                    |s| &mut s.xrb.sparkles,
                    XrbLook::default().sparkles,
                    true,
                    cx,
                ))
                .child(div().mt_2().text_xs().text_color(dim()).child("Colour"))
                .child(
                    div().flex().gap_2().children(
                        [
                            (XrbColour::Album, "From the album"),
                            (XrbColour::Hue, "My own"),
                            (XrbColour::Monthly, "Monthly"),
                        ]
                        .map(|(colour, label)| {
                            button(
                                label,
                                label,
                                cx.listener(move |this, _, _, cx| {
                                    this.settings.xrb.colour = colour;
                                    this.save_settings(cx);
                                    cx.notify();
                                }),
                            )
                            .when(self.settings.xrb.colour == colour, |d| {
                                d.bg(glass_hover()).text_color(self.accent)
                            })
                        }),
                    ),
                )
                .when(self.settings.xrb.colour == XrbColour::Hue, |d| {
                    d.child(self.look_slider(
                        "xrb-hue",
                        "Hue",
                        self.settings.xrb.hue,
                        bounds[7].clone(),
                        |s| &mut s.xrb.hue,
                        XrbLook::default().hue,
                        true,
                        cx,
                    ))
                })
                .child(self.tick_box(
                    "xrb-harmony",
                    "Analogous colours",
                    self.settings.xrb.harmony,
                    |s| &mut s.xrb.harmony,
                    cx,
                ))
                .child(self.tick_box(
                    "xrb-flat-icons",
                    "Flat white icons",
                    self.settings.xrb.flat_icons,
                    |s| &mut s.xrb.flat_icons,
                    cx,
                ))
                .child(self.tick_box(
                    "xrb-full-rate",
                    "Match display refresh rate",
                    self.settings.xrb.full_rate,
                    |s| &mut s.xrb.full_rate,
                    cx,
                ))
                .child(div().mt_2().child(button(
                    "xrb-reset",
                    "Reset all to defaults",
                    cx.listener(|this, _, _, cx| {
                        // The look, not how often it's drawn.
                        let full_rate = this.settings.xrb.full_rate;
                        this.settings.xrb = XrbLook {
                            full_rate,
                            ..XrbLook::default()
                        };
                        this.save_settings(cx);
                        cx.notify();
                    }),
                )))
            })
            .when(self.settings.theme == Theme::Aero, |d| {
                let bounds = &pane.aero_sliders;
                let look = self.settings.aero;
                d.child(div().flex().gap_2().children(
                    [(AeroStyle::Aurora, "Aurora"), (AeroStyle::Skyline, "Skyline")].map(|(style, label)| {
                        button(
                            label,
                            label,
                            cx.listener(move |this, _, _, cx| {
                                let aero = &mut this.settings.aero;
                                aero.style = style;
                                (aero.back_hue, aero.streak_hue) = style.hues();
                                this.save_settings(cx);
                            }),
                        )
                        .when(look.style == style, |d| {
                            d.bg(glass_hover()).text_color(self.accent)
                        })
                    }),
                ))
                .child(self.tick_box(
                    "aero-album",
                    "Colours from the album (streaks in its complement)",
                    look.album,
                    |s| &mut s.aero.album,
                    cx,
                ))
                .child(self.look_slider(
                    "aero-back",
                    "Backdrop colour",
                    look.back_hue,
                    bounds[0].clone(),
                    |s| &mut s.aero.back_hue,
                    look.style.hues().0,
                    !look.album,
                    cx,
                ))
                .child(self.look_slider(
                    "aero-streak",
                    "Streak colour",
                    look.streak_hue,
                    bounds[1].clone(),
                    |s| &mut s.aero.streak_hue,
                    look.style.hues().1,
                    !look.album,
                    cx,
                ))
                .child(self.tick_box(
                    "aero-swap",
                    "Swap backdrop and streak colours",
                    look.swap,
                    |s| &mut s.aero.swap,
                    cx,
                ))
                .child(self.look_slider(
                    "aero-rays",
                    if look.style == AeroStyle::Aurora {
                        "Light curtains"
                    } else {
                        "Sun rays"
                    },
                    look.rays,
                    bounds[2].clone(),
                    |s| &mut s.aero.rays,
                    config::AeroLook::default().rays,
                    true,
                    cx,
                ))
                .child(self.tick_box(
                    "aero-bubbles",
                    "Bubbles",
                    look.bubbles,
                    |s| &mut s.aero.bubbles,
                    cx,
                ))
                .when(look.bubbles, |d| {
                    d.child(self.tick_box(
                        "aero-full-rate",
                        "Match display refresh rate",
                        look.full_rate,
                        |s| &mut s.aero.full_rate,
                        cx,
                    ))
                    .child(self.tick_box(
                        "aero-glass",
                        "Liquid glass bubbles",
                        look.glass,
                        |s| &mut s.aero.glass,
                        cx,
                    ))
                    .child(self.tick_box(
                        "aero-bend-covers",
                        "Bubbles bend album covers",
                        look.bend_covers,
                        |s| &mut s.aero.bend_covers,
                        cx,
                    ))
                })
            });
        let font = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_xs().text_color(dim()).child("Font"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(dropdown)
                    .child(button(
                        "font-file",
                        "Load font file…",
                        cx.listener(|this, _, _, cx| this.pick_font_file(cx)),
                    )),
            )
            .when(!pane.message.is_empty(), |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(self.accent)
                        .child(pane.message.clone()),
                )
            });
        let lyrics = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_xs().text_color(dim()).child("Lyrics"))
            .child(self.tick_box(
                "lyrics-online",
                "Look up lyrics on LRCLIB when the song's source has none",
                self.settings.lyrics_online,
                |s| &mut s.lyrics_online,
                cx,
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(dim())
                    .child("Sends the song's artist, title, album and length to lrclib.net."),
            );
        let visualizer = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_xs().text_color(dim()).child("Visualizer"))
            .child(div().flex().flex_wrap().gap_2().children(
                config::ParticleShape::ALL.map(|shape| {
                    let label = shape.label();
                    button(
                        label,
                        label,
                        cx.listener(move |this, _, _, cx| {
                            this.settings.particles.shape = shape;
                            this.save_settings(cx);
                            cx.notify();
                        }),
                    )
                    .when(self.settings.particles.shape == shape, |d| {
                        selected_button(d, self.accent)
                    })
                }),
            ))
            .child(self.tick_box(
                "viz-adaptive",
                "Match visualizer colour to the theme and album",
                self.settings.particles.album_hue,
                |s| &mut s.particles.album_hue,
                cx,
            ))
            .child(self.tick_box(
                "viz-high-count",
                "Full particle density (uncheck for half)",
                self.settings.particles.high_count,
                |s| &mut s.particles.high_count,
                cx,
            ))
            .child(self.tick_box(
                "viz-full-rate",
                "Match the display's refresh rate",
                self.settings.particles.full_rate,
                |s| &mut s.particles.full_rate,
                cx,
            ))
            .child(self.tick_box(
                "viz-pause-unfocused",
                "Pause visualizer when the window isn't focused",
                self.settings.particles.pause_unfocused,
                |s| &mut s.particles.pause_unfocused,
                cx,
            ))
            .child(self.tick_box(
                "viz-full-rate-unfocused",
                "Keep the full frame rate when the window isn't focused",
                self.settings.particles.full_rate_unfocused,
                |s| &mut s.particles.full_rate_unfocused,
                cx,
            ));
        let discord = div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().text_color(dim()).child("Discord"))
                .child(self.tick_box(
                    "discord",
                    "Show what's playing on Discord",
                    self.settings.discord,
                    |s| &mut s.discord,
                    cx,
                ))
                .when(self.settings.discord, |d| {
                    d.child(self.tick_box(
                        "discord-show-source",
                        "Show music source on Discord",
                        self.settings.discord_show_source,
                        |s| &mut s.discord_show_source,
                        cx,
                    ))
                    .child(self.tick_box(
                        "discord-show-album",
                        "Show album above the artist",
                        self.settings.discord_show_album,
                        |s| &mut s.discord_show_album,
                        cx,
                    ))
                    .child(self.tick_box(
                        "discord-source-covers",
                        "Show covers from your Subsonic server",
                        self.settings.discord_source_covers,
                        |s| &mut s.discord_source_covers,
                        cx,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(dim())
                            .child("Navidrome's public cover links: Discord loads them straight from your server, so it must be reachable from the internet, and its address is in the link."),
                    )
                    .child(self.tick_box(
                        "discord-covers",
                        "Otherwise, find the cover on iTunes",
                        self.settings.discord_covers,
                        |s| &mut s.discord_covers,
                        cx,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(dim())
                            .child("Sends the song's artist and album to itunes.apple.com. Without it, Discord shows the theme's icon."),
                    )
                    .child(div().mt_2().w(px(320.)).child(field(
                        "Discord application ID (empty: LARPlayer's own)",
                        pane.discord_app.clone(),
                    )))
                });
        let tabs = div()
            .flex_none()
            .w(px(160.))
            .flex()
            .flex_col()
            .gap_1()
            .children(
                [
                    (SettingsTab::Appearance, "Appearance"),
                    (SettingsTab::Interface, "Interface"),
                    (SettingsTab::Playback, "Playback"),
                    (SettingsTab::Integrations, "Integrations"),
                    (SettingsTab::Shortcuts, "Shortcuts"),
                ]
                .map(|(tab, label)| {
                    button(
                        label,
                        label,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(pane) = &mut this.settings_pane {
                                pane.tab = tab;
                                pane.font_menu = false;
                            }
                            cx.notify();
                        }),
                    )
                    .when(pane.tab == tab, |d| {
                        selected_button(d, self.accent)
                    })
                }),
            );
        // The category's settings, scrolling when the window is shorter than they are.
        let body = div()
            .id("settings-body")
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_y_scroll()
            .track_scroll(&self.settings_scroll)
            .flex()
            .flex_col()
            .gap_4()
            .pr_2();
        let scrobbling = {
            let lb = &self.settings.scrobble.listenbrainz;
            let lfm = &self.settings.scrobble.lastfm;
            let lb_connected = !lb.username.is_empty();
            let lfm_connected = !lfm.username.is_empty();
            let source_rows: Vec<_> = self
                .sources
                .list()
                .into_iter()
                .enumerate()
                .map(|(ix, info)| {
                    let id = info.id.clone();
                    let allowed = self.settings.scrobble.allows_source(&id);
                    let label = format!("{} ({})", info.name, info.kind.name());
                    div()
                        .id(("scrobble-src", ix))
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .text_sm()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let list = &mut this.settings.scrobble.excluded_sources;
                            if let Some(pos) = list.iter().position(|s| s == &id) {
                                list.remove(pos);
                            } else {
                                list.push(id.clone());
                            }
                            this.save_settings(cx);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .size(px(16.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(!stereo98(), |d| d.rounded(px(3.)).bg(glass()))
                                .when(stereo98(), |d| {
                                    d.relative()
                                        .bg(rgb(0xffffff))
                                        .child(stereo98::bevel_overlay(true))
                                })
                                .text_xs()
                                .child(if allowed { "✓" } else { "" }),
                        )
                        .child(label)
                })
                .collect();

            div()
                .flex()
                .flex_col()
                .gap_4()
                // ListenBrainz
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(div().text_xs().text_color(dim()).child("ListenBrainz"))
                        .child(self.tick_box(
                            "scrobble-lb-enabled",
                            "Scrobble to ListenBrainz (or compatible server)",
                            lb.enabled,
                            |s| &mut s.scrobble.listenbrainz.enabled,
                            cx,
                        ))
                        .when(lb_connected, |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(dim())
                                    .child(format!("Connected as {}", lb.username)),
                            )
                        })
                        .child(
                            div()
                                .w(px(360.))
                                .child(field("Server URL (default: api.listenbrainz.org)", pane.lb_url.clone())),
                        )
                        .child(
                            div()
                                .w(px(360.))
                                .child(field("User token", pane.lb_token.clone())),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(button(
                                    "lb-connect",
                                    if lb_connected { "Re-validate & save" } else { "Connect ListenBrainz" },
                                    cx.listener(|this, _, _, cx| this.connect_listenbrainz(cx)),
                                ))
                                .when(lb_connected, |d| {
                                    d.child(button(
                                        "lb-disconnect",
                                        "Disconnect",
                                        cx.listener(|this, _, _, cx| this.disconnect_listenbrainz(cx)),
                                    ))
                                }),
                        )
                        .when(!pane.lb_status.is_empty(), |d| {
                            d.child(div().text_xs().text_color(dim()).child(pane.lb_status.clone()))
                        }),
                )
                // Last.fm (BYOK)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(dim())
                                .child("Last.fm (Bring Your Own API Key)"),
                        )
                        .child(self.tick_box(
                            "scrobble-lfm-enabled",
                            "Scrobble to Last.fm",
                            lfm.enabled,
                            |s| &mut s.scrobble.lastfm.enabled,
                            cx,
                        ))
                        .child(self.tick_box(
                            "scrobble-lfm-love",
                            "Sync loved tracks to Last.fm when starring songs",
                            lfm.love_sync,
                            |s| &mut s.scrobble.lastfm.love_sync,
                            cx,
                        ))
                        .when(lfm_connected, |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(dim())
                                    .child(format!("Connected as {}", lfm.username)),
                            )
                        })
                        .child(
                            div()
                                .w(px(360.))
                                .child(field("API key", pane.lfm_key.clone())),
                        )
                        .child(
                            div()
                                .w(px(360.))
                                .child(field("Shared secret", pane.lfm_secret.clone())),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .when(pane.lfm_pending_token.is_none(), |d| {
                                    d.child(button(
                                        "lfm-connect",
                                        if lfm_connected { "Reconnect Last.fm" } else { "Connect Last.fm" },
                                        cx.listener(|this, _, _, cx| this.start_lastfm_auth(cx)),
                                    ))
                                })
                                .when(pane.lfm_pending_token.is_some(), |d| {
                                    d.child(button(
                                        "lfm-finish",
                                        "Complete sign-in",
                                        cx.listener(|this, _, _, cx| this.finish_lastfm_auth(cx)),
                                    ))
                                    .child(button(
                                        "lfm-cancel",
                                        "Cancel",
                                        cx.listener(|this, _, _, cx| {
                                            if let Some(pane) = &mut this.settings_pane {
                                                pane.lfm_pending_token = None;
                                                pane.lfm_status = SharedString::default();
                                            }
                                            cx.notify();
                                        }),
                                    ))
                                })
                                .when(lfm_connected, |d| {
                                    d.child(button(
                                        "lfm-disconnect",
                                        "Disconnect",
                                        cx.listener(|this, _, _, cx| this.disconnect_lastfm(cx)),
                                    ))
                                }),
                        )
                        .when(!pane.lfm_status.is_empty(), |d| {
                            d.child(div().text_xs().text_color(dim()).child(pane.lfm_status.clone()))
                        }),
                )
                // Per-source scrobble filter
                .when(!source_rows.is_empty(), |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(dim()).child("Sources to scrobble"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(dim())
                                    .child("Uncheck any source that already scrobbles on its own (such as Navidrome or Spotify)."),
                            )
                            .children(source_rows),
                    )
                })
        };
        let body = match pane.tab {
            SettingsTab::Appearance => body.child(theme).child(font),
            SettingsTab::Playback => body.child(lyrics).child(visualizer),
            SettingsTab::Integrations => body.child(discord).child(scrobbling),
            SettingsTab::Shortcuts => body.child(self.shortcuts_view(cx)),
            SettingsTab::Interface => body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(dim()).child("Sidebar"))
                    .child(self.tick_box(
                        "show-recently-added",
                        "Show Recently added",
                        self.settings.show_recently_added,
                        |s| &mut s.show_recently_added,
                        cx,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(dim())
                            .child("For Navidrome and the local library, which know when albums were added."),
                    )
                    .when(self.sources.any_ambiguous(), |d| {
                        d.child(self.tick_box(
                            "show-source-name",
                            "Show the server or account name",
                            self.settings.show_source_name,
                            |s| &mut s.show_source_name,
                            cx,
                        ))
                        .child(
                            div()
                                .text_xs()
                                .text_color(dim())
                                .child("At the bottom of the sidebar, for Subsonic or a service you've added more than once."),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(dim()).child("Search"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(dim())
                            .child("YouTube Music videos layout (A/B test)"),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .children(
                                [
                                    (true, "Beside songs"),
                                    (false, "Below songs"),
                                ]
                                .map(|(beside, label)| {
                                    let active = self.settings.search_videos_beside == beside;
                                    button(
                                        label,
                                        label,
                                        cx.listener(move |this, _, _, cx| {
                                            this.settings.search_videos_beside = beside;
                                            this.save_settings(cx);
                                            cx.notify();
                                        }),
                                    )
                                    .when(active, |d| selected_button(d, self.accent))
                                }),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(dim())
                            .child("Beside songs places videos in a second column when wide enough, and stacks below when narrow."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_1()
                    .child(div().text_xs().text_color(dim()).child("Updates"))
                    .child(self.tick_box(
                        "check-updates",
                        "Check for updates when LARPlayer starts",
                        self.settings.check_updates,
                        |s| &mut s.check_updates,
                        cx,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(dim())
                            .child(format!("This is version {}.", env!("CARGO_PKG_VERSION"))),
                    )
                    .child(button(
                        "check-now",
                        "Check now",
                        cx.listener(|this, _, _, cx| this.check_for_update(true, cx)),
                    ))
                    .when(!self.update_note.is_empty(), |d| {
                        d.child(div().text_xs().text_color(dim()).child(self.update_note.clone()))
                    }),
            ),
        };
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap_4()
            .p_4()
            // Under Aero, a pane of smoky glass behind the settings, so the small labels read.
            .when(aero(), |d| {
                d.m_2()
                    .relative()
                    .rounded_lg()
                    .bg(gpui::linear_gradient(
                        180.,
                        stop(0x1e2c3873, 0.),
                        stop(0x0a10168c, 1.),
                    ))
                    .border_1()
                    .border_color(rgba(AERO_EDGE))
                    .child(mark_bubble_pane())
            })
            .child(
                div()
                    .text_xl()
                    .font_weight(weight(FontWeight::BOLD, true))
                    .child("Settings"),
            )
            .min_h(px(0.))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .gap_4()
                    .child(tabs)
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w(px(0.))
                            .min_h(px(0.))
                            .flex()
                            .flex_col()
                            .child(body)
                            .child(self.scrollbar_overlay(
                                "settings-sb",
                                self.settings_scroll.clone(),
                                cx,
                            )),
                    ),
            )
            .into_any_element()
    }

    /// A tick box for a look setting; `field` picks the setting.
    /// The Shortcuts tab: each shortcut and its key, which a click lets you press anew.
    fn shortcuts_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = self.accent;
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_xs().text_color(dim()).child("Click a key and press the new one. Backspace leaves it with none, Esc keeps it as it was."))
            .when(!self.shortcut_note.is_empty(), |d| d.child(div().text_xs().text_color(accent).child(self.shortcut_note.clone())))
            .children(SHORTCUTS.iter().map(|s| {
                let id = s.id;
                let waiting = self.capturing == Some(id);
                let key = shortcut_key(&self.settings, s);
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .w(px(480.))
                    .child(div().flex_1().child(s.label))
                    .child(
                        button(id, "", cx.listener(move |this, _, window, cx| {
                            this.capturing = Some(id);
                            this.shortcut_note = SharedString::default();
                            // No shortcut fires while the new key is pressed: it's the key itself.
                            cx.clear_key_bindings();
                            window.focus(&this.focus, cx);
                            cx.notify();
                        }))
                        .w(px(150.))
                        .flex()
                        .justify_center()
                        .when(waiting, |d| d.text_color(accent))
                        .child(if waiting { "Press a key\u{2026}".to_string() } else { key_label(key) }),
                    )
                    // Room for Reset on every row, so the keys line up whether it shows or not.
                    .child(div().w(px(40.)).flex_none().when(self.settings.shortcuts.contains_key(id), |d| {
                        d.child(
                            div()
                                .id((id, 1usize))
                                .text_xs()
                                .text_color(dim())
                                .cursor_pointer()
                                .hover(|s| s.text_color(accent))
                                .child("Reset")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.settings.shortcuts.remove(id);
                                    this.shortcuts_changed(cx);
                                })),
                        )
                    }))
            }))
            .child(div().mt_2().child(button("shortcuts-reset", "Reset all to defaults", cx.listener(|this, _, _, cx| {
                this.settings.shortcuts.clear();
                this.shortcut_note = SharedString::default();
                this.shortcuts_changed(cx);
            }))))
    }

    /// A key pressed while a shortcut waits for its new one.
    fn capture_key(&mut self, keystroke: &gpui::Keystroke, cx: &mut Context<Self>) {
        let Some(id) = self.capturing.take() else {
            return;
        };
        cx.stop_propagation();
        let m = &keystroke.modifiers;
        let plain = !(m.control || m.alt || m.platform || m.function || m.shift);
        let key = match keystroke.key.as_str() {
            "escape" if plain => {
                self.shortcuts_changed(cx);
                return;
            }
            "backspace" | "delete" if plain => String::new(),
            _ => spell_keystroke(keystroke),
        };
        // A key another shortcut was on moves here; that one is left with none.
        self.shortcut_note = SharedString::default();
        if !key.is_empty()
            && let Some(other) = SHORTCUTS
                .iter()
                .find(|s| s.id != id && shortcut_key(&self.settings, s) == key)
        {
            self.settings
                .shortcuts
                .insert(other.id.to_string(), String::new());
            self.shortcut_note = format!(
                "{} was on {}; it has no key now.",
                other.label,
                key_label(&key)
            )
            .into();
        }
        let default = SHORTCUTS
            .iter()
            .find(|s| s.id == id)
            .map_or("", |s| s.default);
        if key == default {
            self.settings.shortcuts.remove(id);
        } else {
            self.settings.shortcuts.insert(id.to_string(), key);
        }
        self.shortcuts_changed(cx);
    }

    /// Saves the shortcuts and binds them as they now are.
    fn shortcuts_changed(&mut self, cx: &mut Context<Self>) {
        self.capturing = None;
        self.save_settings(cx);
        apply_shortcuts(&self.settings, cx);
        cx.notify();
    }

    fn cancel_capture(&mut self, cx: &mut Context<Self>) {
        if self.capturing.take().is_some() {
            apply_shortcuts(&self.settings, cx);
            cx.notify();
        }
    }

    fn tick_box(
        &self,
        id: &'static str,
        label: &'static str,
        on: bool,
        field: fn(&mut Settings) -> &mut bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .child(
                div()
                    .size(px(16.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .border_1()
                    .border_color(if on { self.accent } else { glass_hover() })
                    .when(on, |d| {
                        d.bg(self.accent).text_color(rgb(BG)).text_xs().child("✓")
                    }),
            )
            .child(div().text_xs().text_color(dim()).child(label))
            .on_click(cx.listener(move |this, _, _, cx| {
                let value = field(&mut this.settings);
                *value = !*value;
                this.save_settings(cx);
            }))
    }

    /// A 0..1 slider for a look setting: click or drag to set. `field` picks the setting.
    fn look_slider(
        &self,
        id: &'static str,
        label: &'static str,
        value: f32,
        bounds: Rc<Cell<Bounds<Pixels>>>,
        field: fn(&mut Settings) -> &mut f32,
        default: f32,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let track = bounds.clone();
        let set_at = move |this: &mut Self, x: Pixels, cx: &mut Context<Self>| {
            let b = track.get();
            if enabled && b.size.width > px(0.) {
                *field(&mut this.settings) =
                    (f32::from(x - b.left()) / f32::from(b.size.width)).clamp(0., 1.);
                this.schedule_settings_save(cx);
            }
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .when(!enabled, |d| d.opacity(0.4))
            .child(div().w(px(90.)).text_xs().text_color(dim()).child(label))
            .child(
                div()
                    .id(id)
                    .relative()
                    .w(px(200.))
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .when(enabled, |d| d.cursor_pointer())
                    .child(
                        canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .child(self.bar(value, 4.))
                    .when(aero(), |d| d.child(self.aero_knob(value, 12., 3.)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            if enabled {
                                let f = set_at.clone();
                                this.drag = Some(Rc::new(move |this, pos, cx| f(this, pos.x, cx)));
                            }
                            set_at(this, e.position.x, cx)
                        }),
                    ),
            )
            .child(
                div()
                    .w(px(36.))
                    .text_xs()
                    .text_color(dim())
                    .child(format!("{:.0}%", value * 100.)),
            )
            // Back to its default, offered once it's moved from it.
            .child(
                div()
                    .id(SharedString::from(format!("{id}-reset")))
                    .w(px(16.))
                    .text_xs()
                    .text_color(dim())
                    .when(enabled && (value - default).abs() > 0.005, |d| {
                        d.cursor_pointer()
                            .hover(|s| s.text_color(text()))
                            .child("↺")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                *field(&mut this.settings) = default;
                                this.save_settings(cx);
                            }))
                    }),
            )
    }

    fn schedule_settings_save(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        self.settings_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(200)).await;
            this.update(cx, |this, cx| this.save_settings(cx)).ok();
        }));
    }

    fn save_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_save.take();
        if let Err(e) = self.settings.save() {
            self.status = format!("Couldn't save settings: {e:#}").into();
        }
        cx.notify();
    }

    fn position(&self) -> Duration {
        self.playback().0
    }

    /// The position and whether it's playing, for lyrics and the bar.
    fn playback(&self) -> (Duration, bool) {
        #[cfg(all(windows, test))]
        if let Some(&position) = screenshots::POSITION.get() {
            return (position, true);
        }
        if let Some(soloist) = self.soloist.as_ref().filter(|_| self.remote) {
            return soloist.player().position();
        }
        self.audio.as_ref().map_or((Duration::ZERO, false), |a| {
            (
                a.player.get_pos(),
                !a.player.is_paused() && !a.player.empty(),
            )
        })
    }

    #[cfg(any(target_os = "macos", windows))]
    fn sync_media(&mut self) {
        if self.loading.is_some() {
            return;
        }
        let (position, playing) = self.playback();
        let loaded = self.remote || self.audio.as_ref().is_some_and(|a| !a.player.empty());
        self.media
            .update(self.queue.current().filter(|_| loaded), position, playing);
    }

    #[cfg(any(target_os = "macos", windows))]
    fn media_command(
        &mut self,
        #[cfg(target_os = "macos")] command: crate::mac_media::Command,
        #[cfg(windows)] command: crate::win_media::Command,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "macos")]
        use crate::mac_media::Command;
        #[cfg(windows)]
        use crate::win_media::Command;
        match command {
            Command::Toggle => self.toggle_play(cx),
            Command::Play if !self.playback().1 => self.toggle_play(cx),
            Command::Pause if self.playback().1 => self.toggle_play(cx),
            Command::Play | Command::Pause => return,
            Command::Next => self.next(cx),
            Command::Previous => self.prev(cx),
            Command::Stop => self.stop(cx),
            Command::Seek(to) => self.seek(to, cx),
        }
        self.sync_media();
    }

    // ---- Actions (keyboard) ----

    fn on_play_pause(&mut self, _: &PlayPause, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_play(cx);
    }

    fn on_play(&mut self, _: &Play, _: &mut Window, cx: &mut Context<Self>) {
        self.play_seq += 1;
        if self.remote && self.playback().1 {
            return;
        }
        if self.audio.as_ref().is_some_and(|a| !a.player.empty()) {
            self.audio.as_ref().unwrap().player.play();
            cx.notify();
        } else {
            self.toggle_play(cx);
        }
    }

    fn on_stop(&mut self, _: &Stop, _: &mut Window, cx: &mut Context<Self>) {
        self.stop(cx);
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.play_seq += 1;
        self.prefetch = Prefetch::None;
        self.station_seq += 1;
        if let Some(radio) = &mut self.queue.radio {
            radio.fetching = false;
        }
        self.play_song(None, cx);
    }

    fn on_next(&mut self, _: &Next, _: &mut Window, cx: &mut Context<Self>) {
        self.next(cx);
    }

    fn on_previous(&mut self, _: &Previous, _: &mut Window, cx: &mut Context<Self>) {
        self.prev(cx);
    }

    fn on_seek_forward(&mut self, _: &SeekForward, _: &mut Window, cx: &mut Context<Self>) {
        self.seek(self.position() + SEEK_STEP, cx);
    }

    fn on_seek_back(&mut self, _: &SeekBack, _: &mut Window, cx: &mut Context<Self>) {
        self.seek(self.position().saturating_sub(SEEK_STEP), cx);
    }

    fn on_focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        // The search box is in the full sidebar: open it to type there.
        if self.settings.sidebar != SidebarMode::Full {
            self.settings.sidebar = SidebarMode::Full;
            self.save_settings(cx);
            cx.notify();
        }
        if self.login.is_none() {
            window.focus(&self.search.focus_handle(cx), cx);
        }
    }

    fn on_unfocus(&mut self, _: &Unfocus, window: &mut Window, cx: &mut Context<Self>) {
        if !self.bucket_search_results.is_empty() || self.bucket_searching {
            self.bucket_search_results.clear();
            self.bucket_searching = false;
            cx.notify();
        }
        window.focus(&self.focus, cx);
    }

    fn on_quit(&mut self, _: &Quit, _: &mut Window, cx: &mut Context<Self>) {
        cx.quit();
    }

    fn on_minimize(&mut self, _: &Minimize, window: &mut Window, _: &mut Context<Self>) {
        window.minimize_window();
    }

    fn on_hide(&mut self, _: &Hide, _: &mut Window, cx: &mut Context<Self>) {
        cx.hide();
    }

    fn on_hide_others(&mut self, _: &HideOthers, _: &mut Window, cx: &mut Context<Self>) {
        cx.hide_other_apps();
    }

    // ---- Views ----

    /// "Where's your music?": one row per kind of source, each opening its own sign-in.
    fn welcome_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::provider::SourceKind;
        let adding = self.sources.active().is_some();
        let choice = |id: &'static str,
                      label: &'static str,
                      note: Option<&'static str>,
                      kind: SourceKind| {
            div()
                .id(id)
                .px_3()
                .py_2()
                .rounded_md()
                .bg(glass())
                .cursor_pointer()
                .hover(|s| s.bg(glass_hover()))
                .child(label)
                .when_some(note.or(kind.playback_notice()), |d, notice| {
                    d.child(div().text_xs().text_color(dim()).child(notice))
                })
                .on_click(cx.listener(move |this, _, _, cx| match kind {
                    SourceKind::Subsonic => this.show_login(None, cx),
                    SourceKind::Spotify => this.start_spotify_login(cx),
                    SourceKind::Tidal => this.start_tidal_login(cx),
                    SourceKind::YouTube => this.start_youtube_login(cx),
                    SourceKind::AppleMusic => this.start_apple_login(cx),
                    SourceKind::Local => this.pick_local_folder(cx),
                }))
        };
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(400.))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_6()
                    .rounded_lg()
                    .bg(panel())
                    .child(
                        div().flex().justify_center().child(
                            div()
                                .text_size(px(52.))
                                .font_weight(weight(FontWeight::BOLD, true))
                                .child("LARPlayer"),
                        ),
                    )
                    .child(div().text_color(dim()).child(if adding {
                        "Which source do you want to add?"
                    } else {
                        "Where's your music?"
                    }))
                    .child(choice(
                        "welcome-local",
                        "Local library",
                        Some("A folder of music on this PC"),
                        SourceKind::Local,
                    ))
                    .child(choice(
                        "welcome-subsonic",
                        "Navidrome / Subsonic",
                        None,
                        SourceKind::Subsonic,
                    ))
                    .child(choice(
                        "welcome-spotify",
                        "Spotify",
                        None,
                        SourceKind::Spotify,
                    ))
                    .child(choice("welcome-tidal", "Tidal", None, SourceKind::Tidal))
                    .child(choice(
                        "welcome-youtube",
                        "YouTube Music",
                        None,
                        SourceKind::YouTube,
                    ))
                    .child(choice(
                        "welcome-apple",
                        "Apple Music",
                        None,
                        SourceKind::AppleMusic,
                    ))
                    .when(!self.status.is_empty(), |d| {
                        d.child(div().text_color(self.accent).child(self.status.clone()))
                    })
                    .when(adding, |d| {
                        d.child(
                            div()
                                .id("welcome-back")
                                .text_xs()
                                .text_color(dim())
                                .cursor_pointer()
                                .hover(|s| s.text_color(text()))
                                .child("← Back")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.welcome = false;
                                    this.status = SharedString::default();
                                    cx.notify();
                                })),
                        )
                    }),
            )
    }

    fn login_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let login = self.login.as_ref().unwrap();
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(400.))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_6()
                    .rounded_lg()
                    .bg(panel())
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(weight(FontWeight::BOLD, true))
                            .child("LARPlayer"),
                    )
                    .child(
                        div()
                            .text_color(dim())
                            .child("Connect to a Navidrome or Subsonic server."),
                    )
                    .child(field("Server", login.server.clone()))
                    .when(!login.api_key, |d| {
                        d.child(field("Username", login.user.clone()))
                    })
                    .child(field(
                        if login.api_key { "API key" } else { "Password" },
                        login.secret.clone(),
                    ))
                    .child(
                        div()
                            .id("api-key")
                            .text_xs()
                            .text_color(dim())
                            .cursor_pointer()
                            .hover(|s| s.text_color(text()))
                            .child(if login.api_key {
                                "Use a username and password instead"
                            } else {
                                "Use an API key instead (Navidrome 0.65+)"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(login) = &mut this.login {
                                    login.api_key = !login.api_key;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(button(
                        "connect",
                        if login.busy {
                            "Connecting…"
                        } else {
                            "Connect"
                        },
                        cx.listener(|this, _, _, cx| this.connect(cx)),
                    ))
                    .when_some(login.error.clone(), |d, e| {
                        d.child(div().text_color(self.accent).child(e))
                    })
                    .child(
                        div().text_xs().text_color(dim()).child(
                            "Just looking? Try demo.navidrome.org, user demo, password demo.",
                        ),
                    )
                    .child(
                        div()
                            .id("login-back")
                            .text_xs()
                            .text_color(dim())
                            .cursor_pointer()
                            .hover(|s| s.text_color(text()))
                            .child("← Back")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.sources.active().is_some() {
                                    this.login = None;
                                    this.select(this.view, cx);
                                } else {
                                    this.show_welcome(cx);
                                }
                            })),
                    ),
            )
    }

    /// Whether the active source browses genres and years. A saved-library source does not.
    fn offers_catalog_views(&self) -> bool {
        self.sources
            .active()
            .is_none_or(|provider| provider.shape() == crate::provider::LibraryShape::Catalog)
    }

    fn can_add_to_playlists(&self) -> bool {
        self.sources.active().is_some()
    }

    fn edits_files(&self) -> bool {
        self.sources
            .active()
            .is_none_or(|provider| provider.edits_files())
    }

    fn rates_albums(&self) -> bool {
        self.sources
            .active()
            .is_none_or(|provider| provider.rates_albums())
    }

    /// How wide the sidebar stands now.
    fn sidebar_width(&self) -> f32 {
        match self.settings.sidebar {
            SidebarMode::Full => self.settings.sidebar_width.clamp(SIDEBAR_MIN, SIDEBAR_MAX),
            SidebarMode::Rail => RAIL_W,
        }
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.settings.sidebar = match self.settings.sidebar {
            SidebarMode::Full => SidebarMode::Rail,
            SidebarMode::Rail => SidebarMode::Full,
        };
        self.save_settings(cx);
        cx.notify();
    }

    /// Dragging below the minimum width folds the sidebar to the icon rail.
    fn sidebar_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        const RAIL_SNAP: f32 = 110.;
        /// How long a slide takes, in seconds.
        const SLIDE: f32 = 0.2;
        let mode = self.settings.sidebar;
        let width = self.sidebar_width();
        let now = Instant::now();
        let at = |slide: Option<(f32, f32, Instant)>| {
            slide.map(|(from, to, since)| {
                let t = (now.duration_since(since).as_secs_f32() / SLIDE).min(1.);
                (from + (to - from) * (1. - (1. - t).powi(3)), t >= 1.)
            })
        };
        if self.sidebar_last.is_some_and(|last| last != mode) {
            let from = at(self.sidebar_slide).map_or(self.sidebar_drawn, |(w, _)| w);
            self.sidebar_slide = Some((from, width, now));
        } else if self.sidebar_slide.is_some_and(|(_, to, _)| to != width) {
            // The width dragged within a state: follow it.
            self.sidebar_slide = None;
        }
        self.sidebar_last = Some(mode);
        let drawn = match at(self.sidebar_slide) {
            Some((w, false)) => {
                window.request_animation_frame();
                w
            }
            _ => {
                self.sidebar_slide = None;
                width
            }
        };
        self.sidebar_drawn = drawn;
        let body = self.sidebar(cx);
        let grip = div()
            .id("sidebar-grip")
            .absolute()
            .top_0()
            .bottom_0()
            .right(px(-3.))
            .w(px(6.))
            .cursor(gpui::CursorStyle::ResizeLeftRight)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    let from = f32::from(e.position.x);
                    this.sidebar_dragged = true;
                    this.drag = Some(Rc::new(
                        move |this: &mut Main, pos, cx: &mut Context<Main>| {
                            let w = width + f32::from(pos.x) - from;
                            let (mode, full) = if w < RAIL_SNAP {
                                (SidebarMode::Rail, this.settings.sidebar_width)
                            } else {
                                (SidebarMode::Full, w.clamp(SIDEBAR_MIN, SIDEBAR_MAX))
                            };
                            this.settings.sidebar = mode;
                            this.settings.sidebar_width = full;
                            cx.notify();
                        },
                    ));
                    cx.stop_propagation();
                    cx.notify();
                }),
            );
        div()
            .relative()
            .h_full()
            .flex_none()
            .w(px(drawn))
            .flex()
            .child(body)
            .when(self.sidebar_slide.is_none(), |d| d.child(grip))
            .when(self.sidebar_slide.is_some(), |d| d.overflow_hidden())
            .into_any_element()
    }


    /// The list of sources, with add, sign-out and unavailable cleanup.
    fn source_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let card = div()
            .occlude()
            .w(px(260.))
            .p_1()
            .rounded_md()
            .bg(panel())
            .border_1()
            .border_color(glass_hover())
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                if !this.on_source_button {
                    this.close_source_menu();
                    cx.notify();
                }
            }))
            .flex()
            .flex_col()
            .gap_1();
        if let Some(info) = self
            .confirm_remove_source
            .as_ref()
            .and_then(|id| self.sources.list().into_iter().find(|s| &s.id == id))
        {
            let remove_id = info.id.clone();
            return card
                .p_2()
                .gap_2()
                .child(
                    div()
                        .font_weight(weight(FontWeight::SEMIBOLD, true))
                        .truncate()
                        .child(format!("Remove {}?", info.name)),
                )
                .child(div().text_xs().text_color(dim()).child(format!(
                    "{} — you'll need to add or sign in again.",
                    info.kind.name()
                )))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            button(
                                "source-remove-cancel",
                                "Cancel",
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.confirm_remove_source = None;
                                    cx.notify();
                                }),
                            )
                            .flex_1()
                            .flex()
                            .justify_center(),
                        )
                        .child(
                            button(
                                "source-remove-confirm",
                                "Remove",
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.remove_source(&remove_id, cx);
                                }),
                            )
                            .flex_1()
                            .flex()
                            .justify_center()
                            .text_color(self.accent)
                            .font_weight(weight(FontWeight::SEMIBOLD, true)),
                        ),
                )
                .into_any_element();
        }
        let rows = self
            .sources
            .list()
            .into_iter()
            .enumerate()
            .map(|(ix, info)| {
                let id = info.id.clone();
                let remove_id = id.clone();
                let kind = info.kind;
                let usable = info.problem.is_none();
                div()
                    .id(("source-row", ix))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .when(!stereo98(), |d| d.rounded_md())
                    .cursor_pointer()
                    .hover(|s| s.bg(glass()))
                    .when(info.active, |d| {
                        if stereo98() {
                            d.relative()
                                .bg(rgb(stereo98::LIGHT))
                                .text_color(rgb(stereo98::INK))
                                .child(stereo98::focus_rect_inset(1.))
                        } else {
                            d.bg(glass()).text_color(self.accent)
                        }
                    })
                    .child(div().flex_1().min_w(px(0.)).truncate().child(info.name))
                    .child(div().text_xs().text_color(dim()).child(info.kind.name()))
                    .when(info.problem.is_some(), |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(self.accent)
                                .child("sign in again"),
                        )
                    })
                    .child(
                        div()
                            .id(("source-remove", ix))
                            .px_1()
                            .rounded_sm()
                            .text_color(dim())
                            .hover(|s| s.text_color(self.accent))
                            .child("×")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.confirm_remove_source = Some(remove_id.clone());
                                cx.notify();
                            })),
                    )
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        cx.stop_propagation();
                        this.close_source_menu();
                        if usable {
                            this.switch_source(&id, cx);
                        } else if kind == crate::provider::SourceKind::Tidal {
                            this.start_tidal_login(cx);
                        } else if kind == crate::provider::SourceKind::Spotify {
                            this.start_spotify_login(cx);
                        } else if kind == crate::provider::SourceKind::YouTube {
                            this.start_youtube_login(cx);
                        } else if kind == crate::provider::SourceKind::AppleMusic {
                            this.start_apple_login(cx);
                        } else if kind == crate::provider::SourceKind::Local {
                            this.pick_local_folder(cx);
                        } else {
                            this.show_login_for(&id, cx);
                        }
                        cx.notify();
                    }))
            });
        let rescannable = self.sources.active().is_some_and(|p| {
            matches!(
                p.kind(),
                crate::provider::SourceKind::Local | crate::provider::SourceKind::Subsonic
            )
        });
        let spotify = self.sources.active().filter(|p| {
            p.kind() == crate::provider::SourceKind::Spotify && crate::soloist::supported()
        });
        let youtube = self
            .sources
            .active()
            .filter(|p| p.kind() == crate::provider::SourceKind::YouTube)
            .map(|p| p.id().clone());
        let refresh_label = if self.sources.active().is_some_and(|p| p.kind() == crate::provider::SourceKind::Subsonic) {
            "Refresh library"
        } else {
            "Rescan library"
        };
        let has_problems = self
            .sources
            .list()
            .iter()
            .any(|info| info.problem.is_some());
        // The deferred panel overlaps both sidebar links and interactive Home cards.
        card
            .children(rows)
            .child(div().h_px().bg(glass()))
            .child(
                div()
                    .id("source-add")
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(glass()))
                    .child("Add source…")
                    .on_click(cx.listener(|this, _, _window, cx| {
                        cx.stop_propagation();
                        this.show_welcome(cx);
                    })),
            )
            .when(rescannable, |d| {
                d.child(
                    div()
                        .id("source-rescan")
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(glass()))
                        .child(refresh_label)
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.close_source_menu();
                            this.rescan(cx);
                        })),
                )
            })
            .when_some(spotify, |d, spotify| {
                d.child(
                    div()
                        .id("source-soloist")
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(glass()))
                        .child("Spotify's own player…")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.close_source_menu();
                            this.show_soloist_setup(spotify.id().clone(), window, cx);
                        })),
                )
            })
            .when_some(youtube, |d, youtube| {
                d.child(
                    div()
                        .id("source-youtube-channel")
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(glass()))
                        .child("Switch channel…")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.start_youtube_channel_switch(youtube.clone(), cx);
                        })),
                )
            })
            .child(
                div()
                    .id("source-sign-out")
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(glass()))
                    .child("Sign out of this source")
                    .on_click(cx.listener(|this, _, _window, cx| {
                        cx.stop_propagation();
                        if let Some(id) = this.sources.active_id().cloned() {
                            this.confirm_remove_source = Some(id);
                            cx.notify();
                        }
                    })),
            )
            .when(has_problems, |d| {
                d.child(
                    div()
                        .id("source-remove-unavailable")
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(glass()))
                        .child("Remove unavailable sources")
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.close_source_menu();
                            if let Err(e) = this.sources.remove_unavailable() {
                                this.status = format!("Couldn't remove sources: {e:#}").into();
                            }
                            if this.sources.active().is_none() {
                                this.show_welcome(cx);
                            } else {
                                this.select(this.view, cx);
                            }
                        })),
                )
            })
            .into_any_element()
    }

    /// Back link, title and status, the gallery's Albums/Tracks tabs, and the layout switch.
    fn browse_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.settings.gallery
            && matches!(self.detail, Detail::Tracks(..))
            && !matches!(self.list, List::Shelves(_));
        let tab = |id: &'static str, label: String, on: bool| {
            div()
                .id(id)
                .px_2()
                .py_px()
                .when(!stereo98(), |d| d.rounded_md())
                .cursor_pointer()
                .hover(|s| s.bg(glass()))
                .when(on, |d| {
                    if stereo98() {
                        d.relative()
                            .bg(rgb(stereo98::LIGHT))
                            .text_color(rgb(stereo98::INK))
                            .child(stereo98::focus_rect_inset(1.))
                    } else {
                        d.bg(glass()).text_color(self.accent)
                    }
                })
                .child(label)
        };
        div()
            .px_3()
            .pt_3()
            .pb_2()
            .flex()
            .items_end()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .when_some(self.back, |d, back| {
                        d.child(
                            div()
                                .id("back")
                                .text_xs()
                                .text_color(dim())
                                .cursor_pointer()
                                .hover(|s| s.text_color(self.accent))
                                .child(match back {
                                    View::Artists => "← Artists",
                                    View::Genres => "← Genres",
                                    View::Home => "← Home",
                                    View::Moods => "← Moods & genres",
                                    View::Search => "← Search results",
                                    _ => "← Years",
                                })
                                .on_click(cx.listener(move |this, _, _, cx| this.go_back(back, cx))),
                        )
                    })
                    .child(
                        div()
                            .font_weight(weight(FontWeight::BOLD, false))
                            .truncate()
                            .child(self.list_title.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(dim())
                            .truncate()
                            .child(self.status.clone()),
                    ),
            )
            .when(self.view == View::Playlists, |d| {
                d.child(button(
                    "new-bucket-btn",
                    "+ New bucket",
                    cx.listener(|this, _, _, cx| {
                        this.start_naming(NamingFor::NewBucket(Vec::new()), cx)
                    }),
                ))
            })
            .when(tabs, |d| {
                d.child(
                    div()
                        .flex()
                        .gap_1()
                        .text_xs()
                        .child(
                            tab(
                                "albums-tab",
                                format!("Albums {}", self.list.len()),
                                !self.show_tracks,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_tracks = false;
                                cx.notify();
                            })),
                        )
                        .child(
                            tab(
                                "tracks-tab",
                                format!("Tracks {}", self.detail.songs().len()),
                                self.show_tracks,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_tracks = true;
                                cx.notify();
                            })),
                        ),
                )
            })
            .when(!matches!(self.list, List::Home(_) | List::Shelves(_)) && self.view != View::Moods, |d| d.child(
                div()
                    .id("layout")
                    .flex_none()
                    .text_xs()
                    .text_color(dim())
                    .cursor_pointer()
                    .hover(|s| s.text_color(self.accent))
                    .child(if self.settings.gallery {
                        "List view"
                    } else {
                        "Gallery view"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_gallery(cx))),
            ))
    }

    fn list_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(320.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(surface(PANEL))
            .when(aero(), |d| d.border_x_1().border_color(rgba(AERO_EDGE)))
            .child(self.browse_header(cx))
            .child(self.list(cx))
    }

    /// Loads the active service's home page. The last feed shows at once; the fresh one
    /// replaces it as its shelves arrive.
    fn load_home(&mut self, cx: &mut Context<Self>) {
        let Some(provider) = self.sources.active() else {
            return;
        };
        let source = provider.id().clone();
        self.list_seq += 1;
        let seq = self.list_seq;
        let epoch = self.source_epoch;
        self.list_title = "Home".into();
        self.home_scroll = gpui::ScrollHandle::new();
        self.shelf_scrolls.clear();
        let show_new = self.settings.show_recently_added;
        match self.home_cache.get(&source) {
            Some(feed) => {
                self.list = List::Home(feed.clone());
                self.status = SharedString::default();
            }
            None => {
                self.list = List::Home(crate::provider::HomeFeed::default());
                self.status = "Loading…".into();
            }
        }
        cx.notify();
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let job = cx.background_spawn(async move {
            let mut send = |feed| {
                tx.unbounded_send(feed).ok();
            };
            if provider.has_home() {
                provider.home(&mut send)
            } else {
                navigation::catalog_home(&*provider, &mut send, show_new)
            }
        });
        cx.spawn(async move |this, cx| {
            use futures::StreamExt as _;
            let current = |this: &Self| this.list_seq == seq && is_current(epoch, this.source_epoch);
            while let Some(feed) = rx.next().await {
                let landed = this
                    .update(cx, |this, cx| {
                        if !current(this) {
                            return false;
                        }
                        this.home_cache.insert(source.clone(), feed.clone());
                        this.list = List::Home(feed);
                        this.status = SharedString::default();
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !landed {
                    return;
                }
            }
            let result = job.await;
            let picks_wanted = this
                .update(cx, |this, cx| {
                    if !current(this) {
                        return None;
                    }
                    match result {
                        Err(e) => this.status = format!("{e:#}").into(),
                        Ok(()) if this.list.len() == 0 => this.status = "Nothing here yet".into(),
                        Ok(()) => {}
                    }
                    cx.notify();
                    let feed = this.home_cache.peek(&source)?;
                    feed.quick_picks.is_empty().then(|| this.sources.provider(&source)).flatten()
                })
                .ok()
                .flatten();
            // A service that gave no Quick picks gets them mixed from the listener's own liked
            // songs, as Sonora mixes them from the library.
            let Some(provider) = picks_wanted else {
                return;
            };
            let liked = cx
                .background_spawn(async move {
                    let mut tracks = provider.starred().map(|found| found.tracks).unwrap_or_default();
                    fastrand::shuffle(&mut tracks);
                    tracks.truncate(crate::provider::DECK_LIMIT);
                    tracks
                })
                .await;
            this.update(cx, |this, cx| {
                if !current(this) || liked.is_empty() {
                    return;
                }
                if let Some(feed) = this.home_cache.get_mut(&source) {
                    feed.quick_picks = liked;
                    this.list = List::Home(feed.clone());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// A genre's name as the list showing it gives it.
    fn genre_name(&self, id: &GenreId) -> String {
        match &self.list {
            List::Genres(genres) => genres
                .iter()
                .find(|genre| genre.id == *id)
                .map(|genre| genre.name.clone()),
            _ => None,
        }
        .unwrap_or_else(|| id.as_str().to_owned())
    }

    /// Opens a shelf card, or plays it when it's a track: from there through the tracks of
    /// the row it's in.
    fn open_item(
        &mut self,
        item: crate::provider::ShelfItem,
        row: &[Track],
        cx: &mut Context<Self>,
    ) {
        use crate::provider::ShelfItem;
        match item {
            ShelfItem::Track(track)
                if self.view != View::History && self
                    .sources
                    .provider(track.id.source())
                    .is_some_and(|p| p.has_radio()) =>
            {
                // A song on a service's own page plays as it does there: as its radio.
                self.start_radio(crate::provider::RadioSeed::Track(track.id), cx);
            }
            ShelfItem::Track(track) => {
                if !self.use_source(track.id.source(), cx) {
                    return;
                }
                self.play_seq += 1;
                let at = row.iter().position(|t| t.id == track.id);
                let (songs, at) = match at {
                    Some(at) => (row.to_vec(), at),
                    None => (vec![track], 0),
                };
                let first = self.queue.play(songs, at);
                self.play_song(first, cx);
            }
            ShelfItem::Album(album) => self.open(Open::Album(album.id), cx),
            ShelfItem::Playlist(playlist) => self.open(Open::Playlist(playlist.id), cx),
            ShelfItem::Artist(artist) => self.open(Open::Artist(artist.id, artist.name), cx),
        }
    }

    fn home_shelves(&self) -> &[crate::provider::Shelf] {
        match &self.list {
            List::Home(feed) => &feed.shelves,
            List::Shelves(shelves) => shelves,
            _ => &[],
        }
    }

    /// Leave a slot for every shelf so the vertical scroll extent is independent
    /// of which cards GPUI constructs. Empty shelves do not occupy a slot.
    fn home_page(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let viewport = window.viewport_size();
        let width = (f32::from(viewport.width) - self.sidebar_width() - 2. * GALLERY_PAD)
            .max(DECK_COLUMN);
        let rem = f32::from(window.rem_size());
        // Heading and gap, then the artwork, padding and two single-line labels.
        let heading = (1.875 * rem).max(28.) + 0.5 * rem;
        let height = heading + CARD_W - 16. + 4.5 * rem;
        let stride = height + 1.5 * rem; // gap_6
        let top = -f32::from(self.home_scroll.offset().y);
        let indices: Vec<_> = self.home_shelves().iter().enumerate()
            .filter_map(|(i, shelf)| (!shelf.items.is_empty()).then_some(i))
            .collect();
        self.shelf_scrolls.resize_with(self.home_shelves().len() + 1, ShelfScroll::default);
        let now = Instant::now();
        let mut moving = false;
        let mut deck_space = 0.;
        let mut rows = Vec::with_capacity(indices.len() + 1);
        if let List::Home(feed) = &self.list {
            let deck_rows = feed.deck_len().min(DECK_ROWS);
            if deck_rows > 0 {
                let deck_height = heading + deck_rows as f32 * 56.;
                deck_space = deck_height + 1.5 * rem;
                let mut slot = div().flex_none().h(px(deck_height));
                let max_top = (deck_space + stride * indices.len() as f32
                    - f32::from(viewport.height)).max(0.);
                if top.min(max_top) <= deck_space + stride || indices.is_empty() {
                    moving |= self.shelf_scrolls[0].animate(now);
                    slot = slot.child(self.deck_view(feed.deck(), width, cx));
                }
                rows.push(slot);
            }
        }
        let visible = shelves::buffered_range(
            top - deck_space, f32::from(viewport.height), stride, indices.len(),
        );
        for (position, ix) in indices.into_iter().enumerate() {
            let mut slot = div().flex_none().h(px(height));
            if visible.contains(&position) {
                moving |= self.shelf_scrolls[ix + 1].animate(now);
                slot = slot.child(self.shelf_view(ix, width, rem * 0.75, cx));
            }
            rows.push(slot);
        }
        if moving {
            window.request_animation_frame();
        }
        // A search lists its songs (and YouTube videos, if any) under its artists and albums.
        if self.view == View::Search && matches!(self.detail, Detail::Tracks(..)) {
            let total = self.detail.songs().len();
            let videos_total = self.search_videos.len();
            let songs_col = (total > 0).then(|| {
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .pb_2()
                            .text_lg()
                            .font_weight(weight(FontWeight::SEMIBOLD, true))
                            .child("Songs"),
                    )
                    .children(self.track_rows(0..total.min(SEARCH_SONGS), cx))
                    .when(total > SEARCH_SONGS, |d| {
                        d.child(
                            div()
                                .id("all-songs")
                                .px_2()
                                .pt_2()
                                .text_xs()
                                .text_color(dim())
                                .cursor_pointer()
                                .hover(|s| s.text_color(self.accent))
                                .child(format!("Show all {total} songs"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_tracks = true;
                                    cx.notify();
                                })),
                        )
                    })
            });
            let videos_col = (videos_total > 0).then(|| {
                let can_add = self.can_add_to_playlists();
                let playing = self.queue.current().map(|s| s.id.clone());
                let video_rows: Vec<Div> = self
                    .search_videos
                    .iter()
                    .take(SEARCH_SONGS)
                    .enumerate()
                    .map(|(ix, video)| {
                        let v_play = video.clone();
                        let v_queue = video.clone();
                        let v_pl = video.clone();
                        let is_playing = playing.as_ref() == Some(&video.id);
                        let is_s98 = stereo98();
                        let video_title = if is_playing && is_s98 {
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .child(stereo98::focused_song_name(video.title.clone()))
                                .child(
                                    div()
                                        .truncate()
                                        .text_xs()
                                        .text_color(dim())
                                        .child(artist_album(&video.artist, &video.album)),
                                )
                        } else {
                            two_lines(
                                video.title.clone(),
                                artist_album(&video.artist, &video.album),
                            )
                        };
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .px_2()
                            .when(!is_s98, |d| d.rounded_md())
                            .hover(|s| s.bg(glass()))
                            .when(is_playing && !is_s98, |d| {
                                d.text_color(self.accent)
                            })
                            .child(
                                div()
                                    .id(("search-video", ix))
                                    .flex_1()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .py_1()
                                    .px_1()
                                    .min_w(px(0.))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.play_seq += 1;
                                        let list = this.search_videos.clone();
                                        let start = list
                                            .iter()
                                            .position(|t| t.id == v_play.id)
                                            .unwrap_or(0);
                                        let first = this.queue.play(list, start);
                                        this.play_song(first, cx);
                                    }))
                                    .child(video_title)
                                    .child(div().text_color(dim()).child(mmss(video.duration as u64))),
                            )
                            .child(
                                div()
                                    .id(("search-video-queue", ix))
                                    .px_2()
                                    .text_xs()
                                    .text_color(dim())
                                    .cursor_pointer()
                                    .hover(|s| s.text_color(self.accent))
                                    .child("+ queue")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.queue.enqueue(v_queue.clone());
                                        if this.queue.current().is_none() {
                                            this.play_seq += 1;
                                            let next = this.queue.next(false);
                                            this.play_song(next, cx);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .when(can_add, |d| {
                                d.child(
                                    div()
                                        .id(("search-video-pl", ix))
                                        .px_2()
                                        .text_xs()
                                        .text_color(dim())
                                        .cursor_pointer()
                                        .hover(|s| s.text_color(self.accent))
                                        .child("+ playlist")
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                                this.open_playlist_menu(
                                                    vec![v_pl.clone()],
                                                    e.position,
                                                    cx,
                                                )
                                            }),
                                        ),
                                )
                            })
                    })
                    .collect();
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .pb_2()
                            .text_lg()
                            .font_weight(weight(FontWeight::SEMIBOLD, true))
                            .child("Videos"),
                    )
                    .children(video_rows)
            });
            let content_w =
                f32::from(window.viewport_size().width) - self.sidebar_width() - 2. * GALLERY_PAD;
            let beside = self.settings.search_videos_beside && content_w >= 860.;
            match (songs_col, videos_col) {
                (Some(songs), Some(videos)) if beside => {
                    rows.push(
                        div()
                            .flex_none()
                            .flex()
                            .items_start()
                            .gap_6()
                            .child(songs)
                            .child(videos),
                    );
                }
                (songs, videos) => {
                    if let Some(songs) = songs {
                        rows.push(songs.flex_none());
                    }
                    if let Some(videos) = videos {
                        rows.push(videos.flex_none());
                    }
                }
            }
        }
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .child(self.browse_header(cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("home-page")
                            .restrict_scroll_to_axis()
                            .flex_1()
                            .min_h(px(0.))
                            .overflow_y_scroll()
                            .track_scroll(&self.home_scroll)
                            .px(px(GALLERY_PAD))
                            .pb_6()
                            .flex()
                            .flex_col()
                            .gap_6()
                            .children(rows),
                    )
                    .child(self.scrollbar_overlay("home-sb", self.home_scroll.clone(), cx)),
            )
            .into_any_element()
    }

    /// Every song a search found, with the way back to the rest of what it found.
    fn all_songs(&mut self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .child(
                div()
                    .id("results-back")
                    .px_4()
                    .pt_3()
                    .text_xs()
                    .text_color(dim())
                    .cursor_pointer()
                    .hover(|s| s.text_color(self.accent))
                    .child("← Search results")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_tracks = false;
                        cx.notify();
                    })),
            )
            .child(self.detail_view(cx))
            .into_any_element()
    }

    /// A service's moods and genres as coloured tiles, as its own app shows them.
    fn moods_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let List::Genres(moods) = &self.list else {
            return div().into_any_element();
        };
        let tiles: Vec<_> = moods
            .iter()
            .enumerate()
            .map(|(ix, mood)| {
                // A steady colour per name, so a tile keeps its colour between visits.
                let hue = mood.name.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) % 360;
                let id = mood.id.clone();
                div()
                    .id(("mood", ix))
                    .w(px(MOOD_W))
                    .h(px(56.))
                    .px_3()
                    .flex()
                    .items_center()
                    .rounded_md()
                    .border_l_4()
                    .border_color(gpui::hsla(hue as f32 / 360., 0.65, 0.55, 1.))
                    .bg(gpui::hsla(hue as f32 / 360., 0.35, 0.22, 0.85))
                    .cursor_pointer()
                    .hover(|s| s.bg(gpui::hsla(hue as f32 / 360., 0.4, 0.3, 0.95)))
                    .child(div().truncate().text_color(rgb(0xffffff)).child(mood.name.clone()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.open(Open::Genre(id.clone()), cx)
                    }))
            })
            .collect();
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .child(self.browse_header(cx))
            .child(
                div()
                    .id("moods-page")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .px(px(GALLERY_PAD))
                    .pb_6()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .content_start()
                    .children(tiles),
            )
            .into_any_element()
    }

    /// Quick picks: what was played lately, then the service's picks, as rows in up to three
    /// columns of five, a page at a time.
    fn deck_view(
        &mut self,
        deck: Vec<crate::provider::ShelfItem>,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        use crate::provider::ShelfItem;
        let columns = ((width / DECK_COLUMN).floor() as usize).clamp(1, DECK_COLUMNS);
        let row: Rc<Vec<Track>> = Rc::new(
            deck.iter()
                .filter_map(|item| match item {
                    ShelfItem::Track(track) => Some(track.clone()),
                    _ => None,
                })
                .collect(),
        );
        let visible = self.shelf_scrolls[0].columns(
            width, width / columns as f32, deck.len().div_ceil(DECK_ROWS),
        );
        let columns = deck.chunks(DECK_ROWS).enumerate().map(|(column, items)| {
            let slot = div().flex_none().w(relative(1. / columns as f32)).pr_4().flex().flex_col();
            if !visible.contains(&column) {
                return slot;
            }
            let rows = items.iter().enumerate().map(|(r, item)| {
                self.deck_row(column * DECK_ROWS + r, item.clone(), row.clone(), cx)
            });
            slot.children(rows)
        });
        let content = div().flex().children(columns);
        self.shelf_scrolls[0].row(0, "Quick picks".into(), self.shelf_arrows(), content, cx)
    }

    fn deck_row(
        &mut self,
        ix: usize,
        item: crate::provider::ShelfItem,
        row: Rc<Vec<Track>>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (cover, top, bottom, round) = shelf_item_lines(&item);
        let cover = self.cover(cover.as_ref(), 44., cx);
        let card = div()
            .id(("deck-item", ix))
            .h(px(56.))
            .flex()
            .items_center()
            .gap_3()
            .px_2()
            .rounded_md()
            .cursor_pointer()
            .hover(|s| s.bg(glass()))
            .child(shelf_cover(cover, 44., round))
            .child(two_lines(top, bottom));
        middle_play(card, Collection::from_card(&item), cx)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.open_item(item.clone(), &row, cx)
            }))
    }

    fn stereo_palette(&self) -> stereo98::StereoPalette {
        stereo98::StereoPalette::from_accent(
            self.backdrop.to.accent,
            self.settings.stereo98.adaptive_colour,
        )
    }

    /// The theme's colour for its drawn controls.
    fn control_tint(&self) -> Hsla {
        match self.settings.theme {
            Theme::Aero => gpui::hsla(self.aero_hue(), 1., 0.5, 1.),
            // Where the accent is heading, not each step of its blend: every colour is drawn anew.
            _ => self.backdrop.to.accent.into(),
        }
    }

    /// One of the theme's drawn controls, in its colour.
    fn control(&self, kind: Control, side: f32) -> impl IntoElement + use<> {
        self.control_in(kind, side, self.control_tint())
    }

    fn control_in(&self, kind: Control, side: f32, tint: Hsla) -> impl IntoElement + use<> {
        let theme = self.settings.theme;
        canvas(
            |_, _, _| {},
            move |b, _, window, _| {
                let pixels = (side * window.scale_factor()).round().max(1.) as u32;
                icons::paint(b, kind.image(theme, pixels, tint), window);
            },
        )
        .size(px(side))
        .flex_none()
    }

    /// The faces of a shelf's back and on arrows: glass buttons, Ribbon's plain triangles, or in
    /// album colours a chevron like the sidebar's icons on the transport's plain disc.
    fn shelf_arrows(&self) -> [AnyElement; 2] {
        if self.settings.theme == Theme::Stereo98 {
            return [Control::Back, Control::On].map(|kind| {
                div()
                    .relative()
                    .size(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(stereo98::FACE))
                    .hover(|s| s.bg(rgb(stereo98::FACE_HOVER)))
                    .child(stereo98::bevel_overlay(false))
                    .child(self.control(kind, 18.))
                    .into_any_element()
            });
        }
        let plain = self.settings.theme == Theme::Album;
        [Control::Back, Control::On].map(|kind| {
            let face = div().size(px(28.)).flex().items_center().justify_center().rounded_full();
            if plain {
                face.bg(glass()).hover(|s| s.bg(glass_hover())).child(self.control(kind, 18.))
            } else {
                face.opacity(0.88).hover(|s| s.opacity(1.)).child(self.control(kind, 28.))
            }
            .into_any_element()
        })
    }

    /// Shuffle or repeat in album colours: the accent when it's on, faint when it's off.
    fn mode_button(&self, id: &'static str, kind: Control, on: bool, tip: &'static str) -> Stateful<Div> {
        div()
            .id(id)
            .flex_none()
            .size(px(30.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .cursor_pointer()
            .hover(|s| s.bg(glass()))
            .active(|s| s.bg(glass_hover()))
            .child(
                div()
                    .when(!on, |d| d.opacity(0.55))
                    .child(self.control_in(kind, 20., if on { self.control_tint() } else { text().into() })),
            )
            .tooltip(navigation::tip(tip))
    }

    /// The playing song's heart, `side` across: likes it, or takes the like back.
    fn heart(&self, id: &'static str, liked: bool, side: f32, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id(id)
            .flex_none()
            .cursor_pointer()
            .opacity(0.92)
            .hover(|s| s.opacity(1.))
            .active(|s| s.opacity(0.7))
            .child(self.control(if liked { Control::Hearted } else { Control::Heart }, side))
            .tooltip(navigation::tip(if liked { "Remove from Liked songs" } else { "Save to Liked songs" }))
            .on_click(cx.listener(|this, _, _, cx| this.star_current(cx)))
    }

    /// A titled shelf whose cards scroll sideways, paged by its arrows.
    fn shelf_view(&mut self, ix: usize, width: f32, gap: f32, cx: &mut Context<Self>) -> Div {
        let shelf = &self.home_shelves()[ix];
        let count = shelf.items.len();
        let stride = CARD_W + gap;
        let visible = self.shelf_scrolls[ix + 1].columns(width, stride, count);
        let title = shelf.title.clone();
        // Each spacer is itself a flex child, so the row supplies its last gap.
        let spacer = |n: usize| div().flex_none().w(px(n as f32 * stride - gap));
        let mut content = div().flex().gap_3();
        if visible.start > 0 {
            content = content.child(spacer(visible.start));
        }
        for card in visible.clone() {
            let item = self.home_shelves()[ix].items[card].clone();
            content = content.child(self.shelf_card(ix, card, item, cx));
        }
        if visible.end < count {
            content = content.child(spacer(count - visible.end));
        }
        self.shelf_scrolls[ix + 1].row(ix + 1, title, self.shelf_arrows(), content, cx)
    }

    fn shelf_card(
        &mut self,
        shelf: usize,
        card: usize,
        item: crate::provider::ShelfItem,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (cover, top, bottom, round) = shelf_item_lines(&item);
        let cover = self.cover(cover.as_ref(), CARD_W - 16., cx);
        let card = div()
            .id(("card", shelf * 1000 + card))
            .w(px(CARD_W))
            .flex_none()
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .rounded_md()
            .cursor_pointer()
            .hover(|s| s.bg(glass()))
            .child(shelf_cover(cover, CARD_W - 16., round))
            .child(div().pt_1().truncate().child(top))
            .child(div().truncate().text_xs().text_color(dim()).child(bottom));
        middle_play(card, Collection::from_card(&item), cx)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                // A song starts the complete shelf, including cards outside the window.
                use crate::provider::ShelfItem;
                let mut row = Vec::new();
                if matches!(item, ShelfItem::Track(_))
                    && let Some(source) = this.home_shelves().get(shelf)
                {
                    row.extend(source.items.iter().filter_map(|entry| match entry {
                        ShelfItem::Track(song) => Some(song.clone()),
                        _ => None,
                    }));
                }
                this.open_item(item.clone(), &row, cx)
            }))
    }

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = match self.list {
            List::Home(_) | List::Shelves(_) => 0,
            _ => self.list.len(),
        };
        uniform_list(
            "list",
            rows,
            cx.processor(|this, range: Range<usize>, _, cx| this.list_rows(range, cx)),
        )
        .track_scroll(&self.list_scroll)
        .flex_1()
    }

    /// Lollypop's album gallery: a grid of covers that fills the window. Click opens the
    /// album as a page, middle click plays it.
    fn gallery_view(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.album_page && matches!(self.detail, Detail::Album(..) | Detail::Playlist(..)) {
            let back = format!("← {}", self.list_title);
            return div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("album-back")
                        .px_4()
                        .pt_3()
                        .text_xs()
                        .text_color(dim())
                        .cursor_pointer()
                        .hover(|s| s.text_color(self.accent))
                        .child(back)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.leave_album_page();
                            cx.notify();
                        })),
                )
                .child(self.detail_view(cx))
                .into_any_element();
        }
        let body = if self.show_tracks && matches!(self.detail, Detail::Tracks(..)) {
            self.detail_view(cx).into_any_element()
        } else if matches!(self.list, List::Albums(_) | List::Playlists(_)) {
            let width =
                f32::from(window.viewport_size().width) - self.sidebar_width() - 2. * GALLERY_PAD;
            let cols = ((width + GALLERY_GAP) / (TILE_W + GALLERY_GAP))
                .floor()
                .max(1.) as usize;
            let rows = self.list.len().div_ceil(cols);
            div()
                .relative()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .child(
                    uniform_list(
                        "gallery",
                        rows,
                        cx.processor(move |this, rows: Range<usize>, _, cx| {
                            this.gallery_rows(rows, cols, cx)
                        }),
                    )
                    .track_scroll(&self.gallery_scroll)
                    .flex_1(),
                )
                .child(self.scrollbar_overlay(
                    "gallery-sb",
                    self.gallery_scroll.0.borrow().base_handle.clone(),
                    cx,
                ))
                .into_any_element()
        } else {
            div()
                .relative()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .child(self.list(cx))
                .child(self.scrollbar_overlay(
                    "list-sb",
                    self.list_scroll.0.borrow().base_handle.clone(),
                    cx,
                ))
                .into_any_element()
        };
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .child(self.browse_header(cx))
            .child(body)
            .into_any_element()
    }

    fn gallery_rows(
        &mut self,
        rows: Range<usize>,
        cols: usize,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        let len = self.list.len();
        rows.map(|row| {
            let tiles: Vec<_> = (row * cols..((row + 1) * cols).min(len))
                .map(|ix| self.tile(ix, cx))
                .collect();
            div()
                .flex()
                .w_full()
                .justify_center()
                .gap(px(GALLERY_GAP))
                .px(px(GALLERY_PAD))
                .children(tiles)
        })
        .collect()
    }

    fn tile(&mut self, ix: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let (cover, name, under, open) = match &self.list {
            List::Albums(a) => {
                let a = &a[ix];
                (
                    a.cover.clone(),
                    a.name.clone(),
                    a.artist.clone(),
                    Open::Album(a.id.clone()),
                )
            }
            List::Playlists(p) => {
                let p = &p[ix];
                let about = if crate::buckets::is_bucket(&p.id) {
                    format!("Bucket · {}", navigation::playlist_info(p))
                } else {
                    navigation::playlist_info(p)
                };
                (
                    p.cover.clone(),
                    p.name.clone(),
                    about,
                    Open::Playlist(p.id.clone()),
                )
            }
            _ => unreachable!("tiles are albums or playlists"),
        };
        let cover_el = match &open {
            Open::Playlist(id) if crate::buckets::is_bucket(id) => {
                self.bucket_cover_box(id.as_str(), TILE_W - 16., cx)
            }
            _ => {
                let cover = self.cover(cover.as_ref(), TILE_W - 16., cx);
                cover_box(cover, TILE_W - 16.)
            }
        };
        let tile = div()
            .id(("tile", ix))
            .w(px(TILE_W))
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .rounded_md()
            .cursor_pointer()
            .hover(|s| s.bg(glass()))
            .child(cover_el)
            .child(div().pt_1().truncate().child(name))
            .child(div().truncate().text_xs().text_color(dim()).child(under));
        self.library_clicks(tile, open, cx)
    }

    fn library_clicks(&self, row: Stateful<Div>, open: Open, cx: &mut Context<Self>) -> Stateful<Div> {
        let collection = match &open {
            Open::Album(id) => Some(Collection::Album(id.clone())),
            Open::Playlist(id) => Some(Collection::Playlist(id.clone())),
            _ => None,
        };
        middle_play(row, collection, cx)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.open(open.clone(), cx)))
    }

    fn list_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<Stateful<Div>> {
        range
            .map(|ix| {
                let (cover_id, top, bottom, open) = match &self.list {
                    List::Albums(a) => {
                        let a = &a[ix];
                        (
                            a.cover.clone(),
                            a.name.clone(),
                            a.artist.clone(),
                            Open::Album(a.id.clone()),
                        )
                    }
                    List::Playlists(p) => {
                        let p = &p[ix];
                        let about = if crate::buckets::is_bucket(&p.id) {
                            format!("Bucket · {}", navigation::playlist_info(p))
                        } else {
                            navigation::playlist_info(p)
                        };
                        (
                            p.cover.clone(),
                            p.name.clone(),
                            about,
                            Open::Playlist(p.id.clone()),
                        )
                    }
                    List::Artists(a) => {
                        let a = &a[ix];
                        let albums = format!("{} albums", a.album_count);
                        (
                            a.cover.clone(),
                            a.name.clone(),
                            albums,
                            Open::Artist(a.id.clone(), a.name.clone()),
                        )
                    }
                    List::Genres(g) => {
                        let g = &g[ix];
                        let counts = format!("{} albums · {} tracks", g.album_count, g.song_count);
                        (None, g.name.clone(), counts, Open::Genre(g.id.clone()))
                    }
                    List::Decades(d) => (
                        None,
                        format!("{}s", d[ix]),
                        String::new(),
                        Open::Decade(d[ix]),
                    ),
                    // Drawn by `home_page`; the list column never asks for these rows.
                    List::Home(_) | List::Shelves(_) => (None, String::new(), String::new(), Open::Decade(0)),
                };
                let cover_el = match &open {
                    Open::Playlist(id) if crate::buckets::is_bucket(id) => {
                        self.bucket_cover_box(id.as_str(), 40., cx)
                    }
                    _ => {
                        let cover = self.cover(cover_id.as_ref(), 40., cx);
                        cover_box(cover, 40.)
                    }
                };
                let selected = match (&open, &self.detail) {
                    (Open::Album(id), Detail::Album(a, _)) => *id == a.id,
                    (Open::Playlist(id), Detail::Playlist(p, _, _)) => *id == p.id,
                    _ => false,
                };
                let row = div()
                    .id(ix)
                    .w_full()
                    .flex()
                    .gap_2()
                    .items_center()
                    .px_3()
                    .py_1()
                    .cursor_pointer()
                    .when(selected, |d| d.bg(glass()))
                    .hover(|s| s.bg(glass()))
                    .child(cover_el)
                    .child(two_lines(top, bottom));
                self.library_clicks(row, open, cx)
            })
            .collect()
    }

    /// 2×2 collage of four unique-album covers for a bucket playlist, or a theme-matched
    /// generic playlist icon when fewer than four unique album names have artwork.
    fn bucket_cover_box(&mut self, bucket_id: &str, side: f32, cx: &mut Context<Self>) -> Div {
        let keys = self
            .buckets
            .get(bucket_id)
            .and_then(|b| b.collage_covers());
        if let Some([c0, c1, c2, c3]) = keys {
            let half = (side / 2.).max(1.);
            let imgs = [
                self.cover(Some(&c0), half, cx),
                self.cover(Some(&c1), half, cx),
                self.cover(Some(&c2), half, cx),
                self.cover(Some(&c3), half, cx),
            ];
            let tile = |image: Option<Arc<Image>>| {
                let cell = div()
                    .size(px(half))
                    .overflow_hidden()
                    .bg(glass())
                    .when_some(image.clone().filter(|_| aero()), |d, image| {
                        d.relative().child(mark_cover(image, false))
                    });
                match image {
                    Some(image) => cell.child(img(image).size_full().object_fit(ObjectFit::Cover)),
                    None => cell,
                }
            };
            return div()
                .size(px(side))
                .flex_none()
                .rounded(px(4.))
                .overflow_hidden()
                .bg(glass())
                .when(aero(), |d| d.border_1().border_color(rgba(AERO_EDGE)))
                .flex()
                .flex_col()
                .child(div().flex().child(tile(imgs[0].clone())).child(tile(imgs[1].clone())))
                .child(div().flex().child(tile(imgs[2].clone())).child(tile(imgs[3].clone())));
        }
        let icon_side = (side * 0.42).clamp(18., 64.);
        div()
            .size(px(side))
            .flex_none()
            .rounded(px(4.))
            .overflow_hidden()
            .bg(if aero() { rgba(0x14202cb3) } else { glass() })
            .when(aero(), |d| {
                d.relative()
                    .border_1()
                    .border_color(rgba(AERO_EDGE))
                    .child(mark_bubble_pane())
            })
            .flex()
            .items_center()
            .justify_center()
            .child(navigation::icon(
                crate::icons::Nav::Playlists,
                self.settings.theme,
                icon_side,
            ))
    }

    fn detail_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let header = match &self.detail {
            Detail::Empty => {
                return div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(dim())
                    .child(if self.view == View::Playlists { "Pick a playlist" } else { "Pick an album" })
                    .into_any_element();
            }
            Detail::Album(album, _) => {
                let album = album.clone();
                let cover = self.cover(album.cover.as_ref(), 160., cx);
                let year = album.year.map(|y| format!(" · {y}")).unwrap_or_default();
                let loved = album.starred.is_some();
                div()
                    .flex()
                    .gap_4()
                    .p_4()
                    .items_end()
                    .child(cover_box(cover, 160.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .min_w(px(0.))
                            .child(
                                div()
                                    .text_2xl()
                                    .font_weight(weight(FontWeight::BOLD, true))
                                    .truncate()
                                    .child(album.name.clone()),
                            )
                            .child(
                                div()
                                    .text_color(dim())
                                    .flex()
                                    .child(self.artist_links("album-artist", &album.credits, &album.artist, cx))
                                    .child(div().flex_none().child(year.clone())),
                            )
                            .child(
                                self.play_buttons(cx)
                                    .items_center()
                                    .when(self.edits_files(), |d| {
                                        d.child(button(
                                            "edit-tags",
                                            "Edit tags",
                                            cx.listener(|this, _, _, cx| this.open_editor(cx)),
                                        ))
                                    })
                                    .child(button(
                                        "love-album",
                                        if loved { "♥ Loved" } else { "♡ Love" },
                                        cx.listener(|this, _, _, cx| this.star_album(cx)),
                                    ))
                                    .when(self.can_add_to_playlists(), |d| {
                                        d.child(
                                            button("album-to-playlist", "+ Playlist", |_, _, _| {})
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(
                                                        |this, e: &MouseDownEvent, _, cx| {
                                                            let songs = this.detail.songs().to_vec();
                                                            this.open_playlist_menu(
                                                                songs, e.position, cx,
                                                            );
                                                        },
                                                    ),
                                                ),
                                        )
                                    })
                                    .when(self.rates_albums(), |d| {
                                        d.child(div().flex().gap_1().pl_2().children(
                                            (1..=5u8).map(|star| {
                                                let lit = star <= album.user_rating;
                                                div()
                                                    .id(("rate", star as usize))
                                                    .cursor_pointer()
                                                    .text_color(if lit {
                                                        self.accent
                                                    } else {
                                                        dim()
                                                    })
                                                    .hover(|s| s.text_color(text()))
                                                    .child(if lit { "★" } else { "☆" })
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.rate_album(star, cx)
                                                    }))
                                            }),
                                        ))
                                    }),
                            ),
                    )
            }
            Detail::Playlist(playlist, songs, seconds) => {
                let playlist = playlist.clone();
                let is_bucket = crate::buckets::is_bucket(&playlist.id);
                let bucket_meta = is_bucket
                    .then(|| self.buckets.get(playlist.id.as_str()).cloned())
                    .flatten();
                let about = format!(
                    "{}{} · {}",
                    if is_bucket { "Multi-source bucket · " } else { "" },
                    self::songs(songs.len()),
                    length(*seconds)
                );
                let editable = playlist.editable;
                let cover_el = if is_bucket {
                    self.bucket_cover_box(playlist.id.as_str(), 160., cx)
                } else {
                    let cover = self.cover(playlist.cover.as_ref(), 160., cx);
                    cover_box(cover, 160.)
                };
                let armed = self
                    .delete_armed
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(4));
                let all_sources = self.sources.list();
                let bucket_id_for_search = playlist.id.id.clone();
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .gap_4()
                            .p_4()
                            .items_end()
                            .child(cover_el)
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .min_w(px(0.))
                                    .child(self.pin_button(&playlist, cx))
                                    .child(
                                        div()
                                            .text_2xl()
                                            .font_weight(weight(FontWeight::BOLD, true))
                                            .truncate()
                                            .child(playlist.name.clone()),
                                    )
                                    .child(div().text_color(dim()).child(about))
                                    .child(
                                        self.play_buttons(cx)
                                            .flex_wrap()
                                            .items_center()
                                            .when_some(bucket_meta.clone(), |d, bucket| {
                                                let bid = bucket.id.clone();
                                                let label = match bucket.mix {
                                                    crate::buckets::MixMode::Manual => "Mix: Order",
                                                    crate::buckets::MixMode::Interleaved => "Mix: Interleave",
                                                    crate::buckets::MixMode::Shuffled => "Mix: Shuffle",
                                                };
                                                d.child(button(
                                                    "bucket-mix",
                                                    label,
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.cycle_bucket_mix(bid.clone(), cx)
                                                    }),
                                                ))
                                            })
                                            .when(editable, |d| {
                                                d.child(button(
                                                    "rename-playlist",
                                                    "Rename",
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.start_naming(
                                                            NamingFor::Rename(playlist.clone()),
                                                            cx,
                                                        )
                                                    }),
                                                ))
                                                .child(
                                                    button(
                                                        "delete-playlist",
                                                        if armed {
                                                            "Delete? Press again"
                                                        } else {
                                                            "Delete"
                                                        },
                                                        cx.listener(|this, _, _, cx| {
                                                            this.delete_playlist(cx)
                                                        }),
                                                    )
                                                    .when(armed, |d| d.text_color(self.accent)),
                                                )
                                            }),
                                    ),
                            ),
                    )
                    .when_some(bucket_meta, |d, bucket| {
                        let bid = bucket.id.clone();
                        let enabled = bucket.sources.clone();
                        d.child(
                            div()
                                .px_4()
                                .pb_2()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(dim())
                                                .pr_1()
                                                .child("Sources:"),
                                        )
                                        .children({
                                            let has_yt = all_sources.iter().any(|i| {
                                                i.kind == crate::provider::SourceKind::YouTube
                                            });
                                            let mut pills: Vec<Stateful<Div>> = all_sources
                                                .into_iter()
                                                .enumerate()
                                                .map(|(ix, info)| {
                                                    let on = enabled.is_empty()
                                                        || enabled.contains(&info.id);
                                                    let bid = bid.clone();
                                                    let sid = info.id.clone();
                                                    filter_pill(
                                                        ("bucket-src", ix),
                                                        info.kind.name(),
                                                        on,
                                                        self.accent,
                                                        cx.listener(move |this, _, _, cx| {
                                                            this.toggle_bucket_source(
                                                                bid.clone(),
                                                                sid.clone(),
                                                                cx,
                                                            )
                                                        }),
                                                    )
                                                })
                                                .collect();
                                            if has_yt {
                                                pills.push(filter_pill(
                                                    "bucket-yt-videos",
                                                    "YT Videos",
                                                    self.bucket_search_yt_videos,
                                                    self.accent,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.bucket_search_yt_videos =
                                                            !this.bucket_search_yt_videos;
                                                        if !this
                                                            .bucket_search
                                                            .read(cx)
                                                            .text()
                                                            .trim()
                                                            .is_empty()
                                                        {
                                                            this.run_bucket_search(cx);
                                                        } else {
                                                            cx.notify();
                                                        }
                                                    }),
                                                ));
                                            }
                                            pills
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .on_key_down(cx.listener(
                                            |this, e: &gpui::KeyDownEvent, _, cx| {
                                            if e.keystroke.key == "escape"
                                                && (!this.bucket_search_results.is_empty()
                                                    || this.bucket_searching)
                                            {
                                                this.bucket_search_results.clear();
                                                this.bucket_searching = false;
                                                cx.notify();
                                            }
                                        }))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.))
                                                .when(aero(), |d| {
                                                    d.relative()
                                                        .rounded(px(4.))
                                                        .bg(aero_tint(0.24, 0.10, 0.72))
                                                        .border_1()
                                                        .border_color(aero_tint(0.35, 0.80, 0.35))
                                                        .child(mark_bubble_pane())
                                                })
                                                .when(!aero(), |d| {
                                                    d.rounded_md()
                                                        .border_1()
                                                        .border_color(accent_wash(self.accent, 0.22))
                                                })
                                                .child(self.bucket_search.clone()),
                                        )
                                        .child(button(
                                            "bucket-search-go",
                                            if self.bucket_searching {
                                                "Searching…"
                                            } else {
                                                "Search"
                                            },
                                            cx.listener(|this, _, _, cx| this.run_bucket_search(cx)),
                                        )),
                                )
                                .when(!self.bucket_search_results.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .id("bucket-search-results")
                                            .relative()
                                            .max_h(px(180.))
                                            .overflow_y_scroll()
                                            .rounded_md()
                                            .bg(panel())
                                            .border_1()
                                            .border_color(if aero() {
                                                rgba(AERO_EDGE)
                                            } else {
                                                glass_hover()
                                            })
                                            .when(aero(), |d| d.child(mark_bubble_pane()))
                                            .p_1()
                                            .flex()
                                            .flex_col()
                                            .gap_px()
                                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                                this.bucket_search_results.clear();
                                                this.bucket_searching = false;
                                                cx.notify();
                                            }))
                                            .children(
                                                self.bucket_search_results
                                                    .iter()
                                                    .enumerate()
                                                    .map(|(ix, (track, is_video))| {
                                                        let badge = if *is_video {
                                                            "YouTube Video".to_owned()
                                                        } else {
                                                            self.source_badge(track.id.source())
                                                        };
                                                        let add_track = track.clone();
                                                        let bid = bucket_id_for_search.clone();
                                                        div()
                                                            .id(("bucket-hit", ix))
                                                            .px_2()
                                                            .py_1()
                                                            .rounded_sm()
                                                            .flex()
                                                            .items_center()
                                                            .gap_2()
                                                            .cursor_pointer()
                                                            .hover(|s| s.bg(glass_hover()))
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.add_to_bucket(
                                                                        bid.clone(),
                                                                        vec![add_track.clone()],
                                                                        cx,
                                                                    )
                                                                },
                                                            ))
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w(px(0.))
                                                                    .truncate()
                                                                    .text_xs()
                                                                    .child(format!(
                                                                        "{} — {}",
                                                                        track.title, track.artist
                                                                    )),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(dim())
                                                                    .child(badge),
                                                            )
                                                            .child(
                                                                div()
                                                                    .px_2()
                                                                    .text_xs()
                                                                    .text_color(self.accent)
                                                                    .child("+ Add"),
                                                            )
                                                    }),
                                            ),
                                    )
                                }),
                        )
                    })
            }
            Detail::Tracks(title, tracks) => div()
                .flex()
                .flex_col()
                .gap_2()
                .p_4()
                .child(
                    div()
                        .text_xl()
                        .font_weight(weight(FontWeight::BOLD, true))
                        .child(title.clone()),
                )
                .child(div().text_xs().text_color(dim()).child(songs(tracks.len())))
                .when(!tracks.is_empty(), |d| d.child(self.play_buttons(cx))),
        };
        let body = if matches!(self.detail, Detail::Album(..)) {
            self.album_rows(cx).into_any_element()
        } else {
            uniform_list(
                "tracks",
                self.detail.songs().len(),
                cx.processor(|this, range: Range<usize>, _, cx| this.track_rows(range, cx)),
            )
            .track_scroll(&self.track_scroll)
            .flex_1()
            .px_2()
            .pb_4()
            .into_any_element()
        };
        div()
            .flex_1()
            .min_w(px(0.))
            // In the gallery the album page sits in a column, where a flex item would otherwise
            // grow to its content and the track list would never scroll.
            .min_h(px(0.))
            .flex()
            .flex_col()
            .child(header)
            .when(self.pending_edits.keys().any(|key| key.matches(&self.detail)), |el| {
                el.child(div().px_3().text_sm().child("Saving…"))
            })
            .when_some(self.failed_edit.clone().filter(|(key, _)| {
                // The playing song's heart is in the player bar, whatever page is open.
                key.matches(&self.detail)
                    || matches!(key, LibraryField::Song(id) if self.queue.current().is_some_and(|s| s.id == *id))
            }),
                |el, (key, value)| el.child(div().flex().items_center().gap_2().px_3()
                    .child("Couldn't save this change.")
                    .child(button("retry-save", "Retry", cx.listener(move |this, _, _, cx| {
                        this.save_field(key.clone(), value, cx);
                    }))))
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .child(body)
                    .child(self.scrollbar_overlay(
                        "tracks-sb",
                        self.track_scroll.0.borrow().base_handle.clone(),
                        cx,
                    )),
            )
            .into_any_element()
    }

    fn mark_scroll_active(&mut self, id: &'static str, cx: &mut Context<Self>) {
        const HOLD_FOR: Duration = Duration::from_millis(1200);
        const FADE_OUT: Duration = Duration::from_millis(280);
        let now = Instant::now();
        self.scroll_active.insert(id, now);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOLD_FOR).await;
            loop {
                let mut done = false;
                let ok = this
                    .update(cx, |this, cx| {
                        if this.scroll_active.get(id) != Some(&now) {
                            done = true;
                            return;
                        }
                        if now.elapsed() >= HOLD_FOR + FADE_OUT {
                            this.scroll_active.remove(id);
                            done = true;
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !ok || done {
                    break;
                }
                cx.background_executor().timer(Duration::from_millis(16)).await;
            }
        })
        .detach();
    }

    pub(super) fn scrollbar_overlay(
        &self,
        id: &'static str,
        handle: gpui::ScrollHandle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let max_y = handle.max_offset().y;
        let bounds = handle.bounds();
        let vh = bounds.size.height;
        if max_y <= px(0.) || vh <= px(0.) {
            return div().into_any_element();
        }
        let offset = handle.offset();
        let pad = px(4.);
        let track_h = (vh - pad * 2.).max(px(1.));
        let total_h = vh + max_y;
        let thumb_h = (track_h * (vh / total_h)).max(px(28.)).min(track_h);
        let travel = (track_h - thumb_h).max(px(0.));
        let frac = (-offset.y / max_y).clamp(0., 1.);
        let thumb_top = pad + travel * frac;
        let opacity = match self.scroll_active.get(id) {
            Some(at) => {
                let elapsed = at.elapsed().as_secs_f32();
                if elapsed <= 1.2 {
                    1.0
                } else {
                    let t = ((elapsed - 1.2) / 0.28).clamp(0., 1.);
                    (1. - t) * (1. - t)
                }
            }
            None => 0.0,
        };
        let thumb_bg = if light() {
            gpui::Rgba { r: 0., g: 0., b: 0., a: (0x48 as f32 / 255.) * opacity }
        } else {
            gpui::Rgba { r: 1., g: 1., b: 1., a: (0x48 as f32 / 255.) * opacity }
        };
        let thumb_hover = if light() {
            rgba(0x00000080)
        } else {
            rgba(0xffffff80)
        };
        let entity = cx.entity().clone();
        let wheel_watcher = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let entity = entity.clone();
                window.on_mouse_event(move |ev: &ScrollEvent, phase, _, cx| {
                    if phase == gpui::DispatchPhase::Capture && bounds.contains(&ev.position) {
                        entity.update(cx, |this, cx| this.mark_scroll_active(id, cx));
                    }
                });
            },
        )
        .absolute()
        .inset_0();
        div()
            .id(id)
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .w(px(12.))
            .cursor_pointer()
            .child(wheel_watcher)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.mark_scroll_active(id, cx);
                    let click_y = e.position.y - bounds.origin.y - pad;
                    let thumb_y = travel * frac;
                    let grab_offset = if click_y >= thumb_y && click_y <= thumb_y + thumb_h {
                        click_y - thumb_y
                    } else {
                        let new_frac = if travel > px(0.) {
                            ((click_y - thumb_h * 0.5) / travel).clamp(0., 1.)
                        } else {
                            0.
                        };
                        handle.set_offset(point(offset.x, -max_y * new_frac));
                        thumb_h * 0.5
                    };
                    let handle = handle.clone();
                    this.drag = Some(Rc::new(move |this, pos, cx| {
                        let new_frac = if travel > px(0.) {
                            ((pos.y - bounds.origin.y - pad - grab_offset) / travel).clamp(0., 1.)
                        } else {
                            0.
                        };
                        handle.set_offset(point(offset.x, -max_y * new_frac));
                        this.mark_scroll_active(id, cx);
                    }));
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .top(thumb_top)
                    .right(px(3.))
                    .w(px(6.))
                    .h(thumb_h)
                    .rounded_full()
                    .bg(thumb_bg)
                    .hover(|s| s.bg(thumb_hover)),
            )
            .into_any_element()
    }

    // Use absolute positions even for duplicate tracks and scrolled windows.
    fn track_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<Div> {
        let show_album = matches!(self.detail, Detail::Tracks(..) | Detail::Playlist(..));
        let in_playlist = matches!(self.detail, Detail::Playlist(..));
        let in_bucket = matches!(&self.detail, Detail::Playlist(p, _, _) if crate::buckets::is_bucket(&p.id));
        let detail_seq = self.detail_seq;
        let track_count = self.detail.songs().len();
        let own_playlist = matches!(&self.detail, Detail::Playlist(p, _, _) if p.editable) && !self.playlist_busy;
        let can_reorder = own_playlist
            && match &self.detail {
                Detail::Playlist(p, _, _) if crate::buckets::is_bucket(&p.id) => true,
                Detail::Playlist(p, _, _) => self
                    .sources
                    .provider(p.id.source())
                    .is_some_and(|c| c.can_reorder_playlists()),
                _ => false,
            };
        let can_add = self.can_add_to_playlists();
        let playing = self.queue.current().map(|s| s.id.clone());
        let rows =
            range.map(|ix| {
                let song = &self.detail.songs()[ix];
                let starred = song.starred.is_some();
                let is_playing = playing.as_ref() == Some(&song.id);
                let is_s98 = stereo98();
                let source_badge = in_bucket.then(|| self.source_badge(song.id.source()));
                let title = if show_album {
                    if is_playing && is_s98 {
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .child(stereo98::focused_song_name(song.title.clone()))
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(dim())
                                    .child(artist_album(&song.artist, &song.album)),
                            )
                    } else {
                        two_lines(
                            song.title.clone(),
                            artist_album(&song.artist, &song.album),
                        )
                    }
                } else if is_playing && is_s98 {
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .child(stereo98::focused_song_name(song.title.clone()))
                } else {
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .child(song.title.clone())
                };
                let number = if show_album {
                    String::new()
                } else {
                    song.track.map(|t| t.to_string()).unwrap_or_default()
                };
                let love_color = if is_s98 { rgb(0xc2290a) } else { self.accent };
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .px_2()
                    .when(!is_s98, |d| d.rounded_md())
                    .hover(|s| s.bg(glass()))
                    .when(is_playing && !is_s98, |d| {
                        d.text_color(self.accent)
                    })
                    .child(
                        div()
                            .id(("love", ix))
                            .w(px(22.))
                            .cursor_pointer()
                            .text_color(if starred { love_color } else { dim() })
                            .hover(move |s| s.text_color(love_color))
                            .child(if starred { "♥" } else { "♡" })
                            .on_click(cx.listener(move |this, _, _, cx| this.star_song(ix, cx))),
                    )
                    .child(
                        div()
                            .id(("track", ix))
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap_3()
                            .py_1()
                            .px_1()
                            .min_w(px(0.))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| this.play_detail(ix, cx)))
                            .when(!show_album, |d| {
                                d.child(div().w(px(22.)).text_color(dim()).child(number))
                            })
                            .child(title)
                            .when_some(source_badge, |d, badge| {
                                d.child(
                                    div()
                                        .px_2()
                                        .py_px()
                                        .rounded(px(if aero() { 4. } else { 3. }))
                                        .bg(if aero() {
                                            aero_tint(0.26, 0.12, 0.70)
                                        } else {
                                            accent_wash(self.accent, 0.10)
                                        })
                                        .border_1()
                                        .border_color(if aero() {
                                            aero_tint(0.40, 0.80, 0.28)
                                        } else {
                                            accent_wash(self.accent, 0.20)
                                        })
                                        .text_xs()
                                        .text_color(dim())
                                        .child(badge),
                                )
                            })
                            .child(div().text_color(dim()).child(mmss(song.duration as u64))),
                    )
                    .child(
                        div()
                            .id(("enqueue", ix))
                            .px_2()
                            .text_xs()
                            .text_color(dim())
                            .cursor_pointer()
                            .hover(|s| s.text_color(self.accent))
                            .child("+ queue")
                            .on_click(cx.listener(move |this, _, _, cx| this.enqueue(ix, cx))),
                    )
                    .when(can_add && !in_playlist, |d| {
                        let song = song.clone();
                        d.child(
                            div()
                                .id(("to-playlist", ix))
                                .px_2()
                                .text_xs()
                                .text_color(dim())
                                .cursor_pointer()
                                .hover(|s| s.text_color(self.accent))
                                .child("+ playlist")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                        this.open_playlist_menu(vec![song.clone()], e.position, cx)
                                    }),
                                ),
                        )
                    })
                    .when(can_reorder && track_count > 1, |d| {
                        let can_up = ix > 0;
                        let can_down = ix + 1 < track_count;
                        d.child(
                            div()
                                .id(("move-up", ix))
                                .px_1()
                                .text_xs()
                                .text_color(if can_up { dim() } else { rgba(0x88888855) })
                                .when(can_up, |d| {
                                    d.cursor_pointer()
                                        .hover(|s| s.text_color(self.accent))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if this.detail_seq == detail_seq {
                                                this.move_in_playlist(ix, ix - 1, cx);
                                            }
                                        }))
                                })
                                .child("↑"),
                        )
                        .child(
                            div()
                                .id(("move-down", ix))
                                .px_1()
                                .text_xs()
                                .text_color(if can_down { dim() } else { rgba(0x88888855) })
                                .when(can_down, |d| {
                                    d.cursor_pointer()
                                        .hover(|s| s.text_color(self.accent))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if this.detail_seq == detail_seq {
                                                this.move_in_playlist(ix, ix + 1, cx);
                                            }
                                        }))
                                })
                                .child("↓"),
                        )
                    })
                    .when(own_playlist, |d| {
                        d.child(
                            div()
                                .id(("from-playlist", ix))
                                .px_2()
                                .text_xs()
                                .text_color(dim())
                                .cursor_pointer()
                                .hover(|s| s.text_color(self.accent))
                                .child("remove")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if this.detail_seq == detail_seq { this.remove_from_playlist(ix, cx); }
                                })),
                        )
                    })
            }).collect();
        rows
    }

    fn album_rows(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Lollypop heads each disc of a multi-disc album; clicking a heading plays that disc.
        let songs = self.detail.songs();
        let rows = self.track_rows(0..songs.len(), cx);
        let disc_titles = match &self.detail {
            Detail::Album(album, _)
                if songs.iter().any(|s| s.disc_number.unwrap_or(1) != songs[0].disc_number.unwrap_or(1)) =>
            {
                Some(album.disc_titles.as_slice())
            }
            _ => None,
        };
        let mut list = Vec::new();
        let mut last_disc = None;
        for ((ix, song), row) in songs.iter().enumerate().zip(rows) {
            let disc = song.disc_number.unwrap_or(1);
            if let Some(titles) = disc_titles
                && last_disc != Some(disc)
            {
                last_disc = Some(disc);
                let name = match titles.iter().find(|t| t.disc == disc) {
                    Some(t) if !t.title.is_empty() => format!("Disc {disc} · {}", t.title),
                    _ => format!("Disc {disc}"),
                };
                list.push(
                    div()
                        .id(("disc", ix))
                        .px_3()
                        .pt_3()
                        .pb_1()
                        .text_xs()
                        .font_weight(weight(FontWeight::BOLD, false))
                        .text_color(dim())
                        .cursor_pointer()
                        .hover(|s| s.text_color(self.accent))
                        .child(name)
                        .on_click(cx.listener(move |this, _, _, cx| this.play_detail(ix, cx)))
                        .into_any_element(),
                );
            }
            list.push(row.into_any_element());
        }
        div()
            .id("album-tracks")
            .track_scroll(&self.track_scroll.0.borrow().base_handle)
            .flex_1()
            .px_2()
            .pb_4()
            .overflow_y_scroll()
            .children(list)
    }

    fn play_buttons(&self, cx: &mut Context<Self>) -> Div {
        if self.detail.songs().is_empty() {
            return div().flex().mt_2().gap_2().child(div().text_color(dim()).child("No playable songs"));
        }
        div()
            .flex()
            .gap_2()
            .mt_2()
            .child(button(
                "play-all",
                "Play",
                cx.listener(|this, _, _, cx| this.play_detail(0, cx)),
            ))
            .child(button(
                "shuffle-all",
                "Shuffle",
                cx.listener(|this, _, _, cx| {
                    let len = this.detail.songs().len();
                    if len > 0 {
                        this.set_shuffle(Shuffle::Tracks, cx);
                        this.play_detail(fastrand::usize(..len), cx);
                    }
                }),
            ))
            .when_some(self.detail_radio(), |d, seed| {
                d.child(button(
                    "radio",
                    "Radio",
                    cx.listener(move |this, _, _, cx| this.start_radio(seed.clone(), cx)),
                ))
            })
    }

    /// The radio the open album or playlist starts, when its source plays radio.
    fn detail_radio(&self) -> Option<crate::provider::RadioSeed> {
        use crate::provider::RadioSeed;
        let (source, seed) = match &self.detail {
            Detail::Album(album, _) => (album.id.source(), RadioSeed::Album(album.id.clone())),
            Detail::Playlist(playlist, _, _) => {
                (playlist.id.source(), RadioSeed::Playlist(playlist.id.clone()))
            }
            _ => return None,
        };
        self.sources
            .provider(source)
            .is_some_and(|p| p.has_radio())
            .then_some(seed)
    }

    fn player_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.settings.theme == Theme::Stereo98 {
            return self.stereo98_player_bar(cx).into_any_element();
        }
        let song = self.queue.current().cloned();
        let cover = song.as_ref().and_then(|s| s.cover.clone());
        let cover = self.cover(cover.as_ref(), 52., cx);
        // A fresh rodio player is unpaused but empty: that's not "playing".
        let (position, playing) = self.playback();
        let pos = position.as_secs();
        let live = self.audio.as_ref().is_some_and(|audio| audio.live.is_some());
        let (title, time, progress) = match &song {
            Some(s) => (
                if self.loading.is_some() {
                    format!("Loading {}…", s.title)
                } else {
                    s.title.clone()
                },
                {
                    let at = self
                        .scrub
                        .map_or(pos, |share| (share * s.duration as f32) as u64);
                    if live {
                        "LIVE".into()
                    } else if s.duration == 0 {
                        mmss(at)
                    } else {
                        format!("{} / {}", mmss(at), mmss(s.duration as u64))
                    }
                },
                if live || s.duration == 0 {
                    0.
                } else {
                    self.scrub.unwrap_or(pos as f32 / s.duration as f32)
                },
            ),
            None => Default::default(),
        };
        let up_next = self.queue.up_next().len();
        let xrb = self.settings.theme == Theme::Xrb;
        // Aero's capsule layout carries volume, shuffle and repeat in its tray.
        let tray = aero() && aero_controls(self.settings.aero.style) == AeroControls::Capsule;
        div()
            .flex_none()
            .flex()
            .flex_col()
            // Under Aero, darker smoky glass than the panels, so the controls read over the
            // brightest part of the wallpaper.
            .map(|d| {
                if aero() {
                    d.bg(gpui::linear_gradient(
                        180.,
                        stop(0x1e3a4cb3, 0.),
                        stop(0x04090ee0, 1.),
                    ))
                    .border_t_1()
                    .border_color(rgba(AERO_EDGE))
                } else {
                    d.bg(surface(PANEL))
                }
            })
            .child(
                // Click to seek, or drag: the bar follows, and it seeks where it's let go.
                // The bar stays thin; a clear catch over it reaches 6 px above and below, so
                // it's easy to grab. The knob sits in the catch so pointing anywhere on it
                // shows the knob.
                self.bar(progress, if aero() { 4. } else { 6. })
                    .relative()
                    .when(!live, |bar| bar.child(
                        div()
                            .id("seek")
                            .group("seek")
                            .absolute()
                            .left_0()
                            .right_0()
                            .top(px(-SEEK_CATCH))
                            .bottom(px(-SEEK_CATCH))
                            .cursor_pointer()
                            .child({
                                let bounds = self.seek_bounds.clone();
                                canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                                    .absolute()
                                    .size_full()
                            })
                            .when(aero(), |d| {
                                // The glossy knob shows on the seek bar while it's pointed at.
                                d.child(
                                    self.aero_knob(progress, 12., SEEK_CATCH - 4.)
                                        .when(self.scrub.is_none(), |d| {
                                            d.opacity(0.).group_hover("seek", |s| s.opacity(1.))
                                        }),
                                )
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                                    this.scrub = Some(this.seek_share(e.position.x));
                                    this.drag = Some(Rc::new(
                                        |this: &mut Main, pos, cx: &mut Context<Main>| {
                                            this.scrub = Some(this.seek_share(pos.x));
                                            cx.notify();
                                        },
                                    ));
                                    cx.notify();
                                }),
                            ),
                    )),
            )
            .child(
                // The two sides share what's left equally, so the transport sits in the middle of
                // the window whatever its width.
                div()
                    .h(px(72.))
                    .flex()
                    .items_center()
                    .gap_4()
                    .px_4()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .gap_4()
                            // Cover and title open Now Playing; the album name opens the album.
                            .child(
                                div()
                                    .id("now-playing-cover")
                                    .flex_none()
                                    .cursor_pointer()
                                    .child(cover_box(cover, 52.))
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.show_now_playing(cx)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .max_w(px(300.))
                                    .flex()
                                    .flex_col()
                                    .min_w(px(0.))
                                    .child(
                                        div()
                                            .id("now-playing-title")
                                            .truncate()
                                            .cursor_pointer()
                                            .hover(|s| s.text_color(self.accent))
                                            .child(title)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.show_now_playing(cx)
                                            })),
                                    )
                                    .map(|d| match (self.play_error.clone(), self.soloist_note()) {
                                        (Some(error), _) => d
                                            .max_w(px(480.))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(self.accent)
                                                    .line_clamp(if self.soloist_offer.is_some() { 1 } else { 2 })
                                                    .text_ellipsis()
                                                    .child(error),
                                            )
                                            .when_some(self.soloist_offer.clone(), |d, source| {
                                                d.child(
                                                    div().flex().child(
                                                        div()
                                                            .id("soloist-offer")
                                                            .text_xs()
                                                            .underline()
                                                            .cursor_pointer()
                                                            .hover(|s| s.text_color(self.accent))
                                                            .child(if crate::soloist::ready(&source) {
                                                                "Check Spotify's player…"
                                                            } else {
                                                                "Use Spotify's own player…"
                                                            })
                                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                                this.show_soloist_setup(source.clone(), window, cx)
                                                            })),
                                                    ),
                                                )
                                            }),
                                        (None, Some(note)) => {
                                            d.max_w(px(480.)).child(div().text_xs().text_color(dim()).truncate().child(note))
                                        }
                                        (None, None) => {
                                            let current_failed = self.failed_edit.clone().filter(|(key, _)| {
                                                matches!(key, LibraryField::Song(id) if self.queue.current().is_some_and(|s| s.id == *id))
                                            });
                                            match current_failed {
                                                Some((key, value)) => d.child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_2()
                                                        .text_xs()
                                                        .text_color(self.accent)
                                                        .child("Couldn't save favourite.")
                                                        .child(
                                                            div()
                                                                .id("retry-save-bar")
                                                                .underline()
                                                                .cursor_pointer()
                                                                .child("Retry")
                                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                                    this.save_field(key.clone(), value, cx);
                                                                })),
                                                        ),
                                                ),
                                                None => d.child(self.artist_and_album(song.as_ref(), cx)),
                                            }
                                        }
                                    }),
                            )
                            .when_some(song.as_ref(), |d, song| {
                                d.child(self.heart("like-current", song.starred.is_some(), 22., cx))
                            })
                            .child(div().flex_none().text_color(dim()).child(time)),
                    )
                    .child(self.transport(["prev", "play", "next"], playing, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_4()
                            .when(up_next > 0, |d| {
                                d.child(
                                    div()
                                        .text_xs()
                                        .text_color(dim())
                                        .child(format!("{up_next} queued")),
                                )
                            })
                            .when(!tray, |d| d.child(self.volume_control(cx)))
                            .when(!xrb && !tray, |d| {
                                let (shuffle, shuffling) = match self.queue.shuffle() {
                                    Shuffle::Off => (Control::Shuffle, "Shuffle: off"),
                                    Shuffle::Tracks => (Control::Shuffle, "Shuffle: tracks"),
                                    Shuffle::Albums => (Control::ShuffleAlbums, "Shuffle: albums"),
                                };
                                let (repeat, repeating) = match self.queue.repeat {
                                    Repeat::None => (Control::Repeat, "Repeat: off"),
                                    Repeat::All => (Control::Repeat, "Repeat: all"),
                                    Repeat::Track => (Control::RepeatOne, "Repeat: one"),
                                };
                                d.child(
                                    div()
                                        .flex()
                                        .flex_none()
                                        .gap_1()
                                        .child(
                                            self.mode_button("shuffle", shuffle, self.queue.shuffle() != Shuffle::Off, shuffling)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    let mode = this.queue.shuffle().cycle();
                                                    this.set_shuffle(mode, cx);
                                                })),
                                        )
                                        .child(
                                            self.mode_button("repeat", repeat, self.queue.repeat != Repeat::None, repeating)
                                                .on_click(cx.listener(|this, _, _, cx| this.cycle_repeat(cx))),
                                        ),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    /// Authentic Windows 98 hi-fi stereo deck + sunken status bar for `Theme::Stereo98`.
    fn stereo98_player_bar(&mut self, cx: &mut Context<Self>) -> Div {
        let song = self.queue.current().cloned();
        let (position, playing) = self.playback();
        let pos = position.as_secs();
        let live = self.audio.as_ref().is_some_and(|audio| audio.live.is_some());
        let pal = self.stereo_palette();

        let (title, artist, elapsed_str, total_str, progress) = match &song {
            Some(s) => {
                let at = self
                    .scrub
                    .map_or(pos, |share| (share * s.duration as f32) as u64);
                let title = if self.loading.is_some() {
                    format!("Loading {}…", s.title)
                } else {
                    s.title.clone()
                };
                let elapsed = if live { "00:00".into() } else { mmss(at) };
                let total = if live {
                    "LIVE".into()
                } else if s.duration > 0 {
                    mmss(s.duration as u64)
                } else {
                    "--:--".into()
                };
                let prog = if live || s.duration == 0 {
                    0.
                } else {
                    self.scrub.unwrap_or(pos as f32 / s.duration as f32)
                };
                (title, s.artist.clone(), elapsed, total, prog.clamp(0., 1.))
            }
            None => (
                "No track loaded".into(),
                "LARPlayer".into(),
                "00:00".into(),
                "0:00".into(),
                0.,
            ),
        };

        let up_next_count = self.queue.up_next().len();
        let level = self.settings.volume;
        let vol_label = if level == 0. {
            "Muted".to_string()
        } else {
            format!("{:.0}%", level * 100.)
        };
        let source_name = self
            .sources
            .active_label(self.settings.show_source_name)
            .unwrap_or_else(|| "Local library".into());
        let status_left = if song.is_none() {
            format!("Ready - {source_name}")
        } else if playing {
            format!("Playing - {source_name}")
        } else {
            format!("Paused - {source_name}")
        };
        let queue_len = self.queue.up_next().len() + usize::from(song.is_some());
        let track_status = if song.is_some() {
            format!("Track 01 of {queue_len:02}")
        } else {
            "No tracks".into()
        };

        let s98_thumb = |share: f32| {
            div()
                .absolute()
                .top(px(-5.))
                .left(relative(share.clamp(0., 1.)))
                .ml(px(-5.))
                .w(px(10.))
                .h(px(18.))
                .bg(rgb(stereo98::FACE))
                .child(stereo98::bevel_overlay(false))
        };

        let s98_transport_btn = |id: &'static str, kind: Glyph, active: bool, col: Rgba| {
            div()
                .id(id)
                .relative()
                .w(px(44.))
                .h(px(36.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .bg(rgb(if active { stereo98::LIGHT } else { stereo98::FACE }))
                .hover(|s| s.bg(rgb(stereo98::FACE_HOVER)))
                .child(stereo98::bevel_overlay(active))
                .child(glyph(kind, 15., col))
        };

        let shuffle_on = self.queue.shuffle() != Shuffle::Off;
        let shuffle_label = match self.queue.shuffle() {
            Shuffle::Off => "Shuffle",
            Shuffle::Tracks => "Shuffle",
            Shuffle::Albums => "Shuf Alb",
        };
        let repeat_on = self.queue.repeat != Repeat::None;
        let repeat_label = match self.queue.repeat {
            Repeat::None => "Repeat",
            Repeat::All => "Repeat All",
            Repeat::Track => "Repeat 1",
        };

        let seek_bounds = self.seek_bounds.clone();
        let vol_bounds = self.volume_bounds.clone();

        div()
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(stereo98::FACE))
            .child(stereo98::groove())
            // Seek slider row
            .child(
                div()
                    .px_3()
                    .pt(px(8.))
                    .pb(px(4.))
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .relative()
                            .h(px(18.))
                            .flex()
                            .items_center()
                            .child(self.bar(progress, 8.))
                            .when(!live, |d| {
                                d.child(
                                    div()
                                        .id("seek")
                                        .absolute()
                                        .inset_0()
                                        .flex()
                                        .items_center()
                                        .cursor_pointer()
                                        .child(
                                            canvas(move |b, _, _| seek_bounds.set(b), |_, _, _, _| {})
                                                .absolute()
                                                .size_full(),
                                        )
                                        .child(div().relative().w_full().h(px(8.)).child(s98_thumb(progress)))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, e: &MouseDownEvent, _, cx| {
                                                this.scrub = Some(this.seek_share(e.position.x));
                                                this.drag = Some(Rc::new(
                                                    |this: &mut Main, pos, cx: &mut Context<Main>| {
                                                        this.scrub = Some(this.seek_share(pos.x));
                                                        cx.notify();
                                                    },
                                                ));
                                                cx.notify();
                                            }),
                                        ),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w(px(44.))
                            .flex_none()
                            .text_right()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(stereo98::INK))
                            .child(total_str.clone()),
                    ),
            )
            // Main stereo deck row
            .child(
                div()
                    .px_3()
                    .pb(px(8.))
                    .flex()
                    .items_stretch()
                    .gap_3()
                    // Left transport cluster
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(3.))
                                    .child(
                                        s98_transport_btn("prev", Glyph::Prev, false, rgb(stereo98::INK))
                                            .on_click(cx.listener(|this, _, _, cx| this.prev(cx))),
                                    )
                                    .child(
                                        s98_transport_btn(
                                            "play",
                                            if playing { Glyph::Pause } else { Glyph::Play },
                                            playing,
                                            pal.selection,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx))),
                                    )
                                    .child(
                                        s98_transport_btn("next", Glyph::Next, false, rgb(stereo98::INK))
                                            .on_click(cx.listener(|this, _, _, cx| this.next(cx))),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(3.))
                                    .child(
                                        div()
                                            .id("shuffle")
                                            .relative()
                                            .flex_1()
                                            .h(px(26.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_xs()
                                            .text_color(rgb(stereo98::INK))
                                            .when(shuffle_on, |d| d.font_weight(FontWeight::BOLD))
                                            .bg(rgb(if shuffle_on { stereo98::LIGHT } else { stereo98::FACE }))
                                            .hover(|s| s.bg(rgb(stereo98::FACE_HOVER)))
                                            .child(stereo98::bevel_overlay(shuffle_on))
                                            .child(shuffle_label)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let mode = this.queue.shuffle().cycle();
                                                this.set_shuffle(mode, cx);
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("repeat")
                                            .relative()
                                            .flex_1()
                                            .h(px(26.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_xs()
                                            .text_color(rgb(stereo98::INK))
                                            .when(repeat_on, |d| d.font_weight(FontWeight::BOLD))
                                            .bg(rgb(if repeat_on { stereo98::LIGHT } else { stereo98::FACE }))
                                            .hover(|s| s.bg(rgb(stereo98::FACE_HOVER)))
                                            .child(stereo98::bevel_overlay(repeat_on))
                                            .child(repeat_label)
                                            .on_click(cx.listener(|this, _, _, cx| this.cycle_repeat(cx))),
                                    ),
                            ),
                    )
                    // Center dark VFD / LCD display
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w(px(280.))
                            .h(px(66.))
                            .bg(rgb(stereo98::LCD_BG))
                            .px_4()
                            .py_2()
                            .flex()
                            .items_center()
                            .gap_4()
                            .child(stereo98::bevel_overlay(true))
                            .child(stereo98::vfd_clock(elapsed_str, pal))
                            .child(div().w(px(2.)).h(px(44.)).flex_none().bg(pal.led_dim))
                            .child(
                                div()
                                    .id("now-playing-title")
                                    .flex_1()
                                    .min_w(px(0.))
                                    .flex()
                                    .flex_col()
                                    .justify_center()
                                    .gap(px(2.))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| this.show_now_playing(cx)))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_sm()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(pal.led)
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(pal.led)
                                            .opacity(0.82)
                                            .child(artist),
                                    ),
                            )
                            .child(div().w(px(2.)).h(px(44.)).flex_none().bg(pal.led_dim))
                            .child(
                                div()
                                    .w(px(164.))
                                    .h(px(46.))
                                    .flex_none()
                                    .child(
                                        canvas(
                                            |_, _, _| {},
                                            move |bounds, _, window, _| {
                                                stereo98::paint_led_analyzer(
                                                    bounds, pal, 18, 8, 2.0, true, window,
                                                );
                                            },
                                        )
                                        .size_full(),
                                    ),
                            ),
                    )
                    // Right volume + up next cluster
                    .child(
                        div()
                            .w(px(210.))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .justify_between()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .h(px(30.))
                                    .child(
                                        div()
                                            .id("mute")
                                            .flex_none()
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| this.toggle_mute(cx)))
                                            .child(stereo_icon(
                                                if level == 0. {
                                                    icons::StereoIcon::Muted
                                                } else {
                                                    icons::StereoIcon::Speaker
                                                },
                                                22.,
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("volume")
                                            .relative()
                                            .flex_1()
                                            .h(px(18.))
                                            .flex()
                                            .items_center()
                                            .cursor_pointer()
                                            .child(
                                                canvas(move |b, _, _| vol_bounds.set(b), |_, _, _, _| {})
                                                    .absolute()
                                                    .size_full(),
                                            )
                                            .child(self.bar(level, 8.))
                                            .child(div().absolute().inset_0().flex().items_center().child(
                                                div().relative().w_full().h(px(8.)).child(s98_thumb(level)),
                                            ))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                                                    this.drag = Some(Rc::new(
                                                        |this: &mut Main, pos, cx: &mut Context<Main>| {
                                                            this.set_volume_at(pos.x, cx)
                                                        },
                                                    ));
                                                    this.set_volume_at(e.position.x, cx)
                                                }),
                                            )
                                            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| {
                                                this.set_volume(
                                                    this.settings.volume + volume_step(e.delta),
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("volume-level")
                                            .w(px(38.))
                                            .flex_none()
                                            .text_right()
                                            .text_xs()
                                            .text_color(rgb(stereo98::INK))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| this.toggle_mute(cx)))
                                            .child(vol_label),
                                    ),
                            )
                            .child(
                                div()
                                    .id("s98-up-next-btn")
                                    .relative()
                                    .h(px(30.))
                                    .px_2()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(6.))
                                    .cursor_pointer()
                                    .bg(rgb(stereo98::FACE))
                                    .hover(|s| s.bg(rgb(stereo98::FACE_HOVER)))
                                    .text_xs()
                                    .text_color(rgb(stereo98::INK))
                                    .child(stereo98::bevel_overlay(false))
                                    .child(navigation::plain_icon(icons::Nav::Playlists, Theme::Stereo98, 16.))
                                    .child(format!("Up next ({up_next_count} tracks)"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.settings.now_playing_tab = NowPlayingTab::UpNext;
                                        this.show_now_playing(cx);
                                    })),
                            ),
                    ),
            )
            // Classic Windows 98 status bar
            .child(
                div()
                    .px(px(4.))
                    .pb(px(3.))
                    .pt(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_xs()
                    .text_color(rgb(stereo98::INK))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w(px(0.))
                            .px_2()
                            .py(px(2.))
                            .truncate()
                            .child(stereo98::thin_sunken_overlay())
                            .child(status_left),
                    )
                    .child(
                        div()
                            .relative()
                            .w(px(130.))
                            .flex_none()
                            .px_2()
                            .py(px(2.))
                            .truncate()
                            .child(stereo98::thin_sunken_overlay())
                            .child(track_status),
                    )
                    .child(
                        div()
                            .relative()
                            .w(px(76.))
                            .flex_none()
                            .px_2()
                            .py(px(2.))
                            .truncate()
                            .child(stereo98::thin_sunken_overlay())
                            .child(total_str),
                    )
                    .child(
                        div()
                            .relative()
                            .w(px(120.))
                            .flex_none()
                            .px_2()
                            .py(px(2.))
                            .truncate()
                            .child(stereo98::thin_sunken_overlay())
                            .child("Stereo 98"),
                    ),
            )
    }

    /// The PS3 music player's controls, for the XRB theme, in its flat grey icons: repeat,
    /// then previous track, play or pause (whichever isn't in effect) and next track, then
    /// the SHUF badge. No stop, and no seeking: the seek bar does that.
    fn xrb_transport(&self, ids: [&'static str; 3], playing: bool, cx: &mut Context<Self>) -> Div {
        let unit = XRB_ICON_H;
        let tag = |what: &str| SharedString::from(format!("{}-{what}", ids[0]));
        let sized = |id: SharedString, kind: Glyph, dim: bool, h: f32| {
            div()
                .id(id)
                .w(px(h * kind.aspect()))
                .h(px(h))
                .flex_none()
                .cursor_pointer()
                .opacity(if dim { 0.38 } else { 0.86 })
                .hover(|s| s.opacity(1.))
                .active(|s| s.opacity(0.7))
                .child(xrb_glyph(kind, h))
        };
        let icon = |id, kind, dim| sized(id, kind, dim, unit);
        let repeat = self.queue.repeat;
        let shuffle = self.queue.shuffle();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(unit * 0.5))
            .child(
                sized(
                    tag("repeat"),
                    if repeat == Repeat::Track {
                        Glyph::XrbRepeatOne
                    } else {
                        Glyph::XrbRepeat
                    },
                    repeat == Repeat::None,
                    unit * 0.8,
                )
                .mr(px(unit * 0.4))
                .on_click(cx.listener(|this, _, _, cx| this.cycle_repeat(cx))),
            )
            .child(
                icon(ids[0].into(), Glyph::XrbPrev, false)
                    .on_click(cx.listener(|this, _, _, cx| this.prev(cx))),
            )
            .child(
                icon(
                    ids[1].into(),
                    if playing {
                        Glyph::XrbPause
                    } else {
                        Glyph::XrbPlay
                    },
                    false,
                )
                // The same room either way, so the row doesn't shift as it changes.
                .w(px(unit * Glyph::XrbPlay.aspect()))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx))),
            )
            .child(
                icon(ids[2].into(), Glyph::XrbNext, false)
                    .on_click(cx.listener(|this, _, _, cx| this.next(cx))),
            )
            .child(
                // The SHUF badge: a grey pill with dark lettering, dim when off.
                div()
                    .id(tag("shuffle"))
                    .ml(px(unit * 0.4))
                    .h(px(unit * 0.8))
                    .px(px(unit * 0.3))
                    .flex()
                    .flex_none()
                    .items_center()
                    .rounded_full()
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgb(0x262626))
                    .bg(gpui::linear_gradient(
                        180.,
                        stop(0xe8e8e8ff, 0.),
                        stop(0x9a9a9aff, 1.),
                    ))
                    .shadow(vec![drop_shadow(unit * 0.07, unit * 0.12, 0.7)])
                    .text_color(rgb(0x161616))
                    .text_size(px(unit * 0.5))
                    .font_weight(weight(FontWeight::EXTRA_BOLD, false))
                    .opacity(if shuffle == Shuffle::Off { 0.38 } else { 0.86 })
                    .hover(|s| s.opacity(1.))
                    .active(|s| s.opacity(0.7))
                    .child(if shuffle == Shuffle::Albums {
                        "SHUF ALB"
                    } else {
                        "SHUF"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        let mode = this.queue.shuffle().cycle();
                        this.set_shuffle(mode, cx);
                    })),
            )
    }

    /// Aero's control strip around the capsule: a thin glass tray, shuffle and
    /// repeat on its left (aqua when on), the volume on its right. Both sides are built to
    /// the same width, so the play orb sits in the middle of the tray, and with it of the
    /// window, without the tray stretching. Shuffling albums adds an A to the shuffle icon.
    fn aero_tray(&self, capsule: Div, cx: &mut Context<Self>) -> Div {
        // Shuffle, repeat and the divider one side; the speaker and the slider the other.
        const SIDE: f32 = 100.;
        let repeat = self.queue.repeat;
        let shuffle = self.queue.shuffle();
        let lit = |on: bool| if on { rgb(0x8fdcff) } else { rgba(0xffffff80) };
        let mode = |id: &'static str| {
            div()
                .id(id)
                .size(px(30.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .border_1()
                .border_color(gpui::transparent_black())
                .hover(|s| {
                    s.bg(gpui::linear_gradient(
                        180.,
                        stop(0xffffff40, 0.),
                        stop(0xffffff0d, 1.),
                    ))
                    .border_color(rgba(0xffffff4d))
                })
                .active(|s| s.bg(rgba(0x00000040)))
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .relative()
            .h(px(42.))
            .px(px(11.))
            .rounded_full()
            .bg(gpui::linear_gradient(
                180.,
                stop(0xffffff1f, 0.),
                stop(0x00000038, 1.),
            ))
            // Its outline is a layer of its own: a box's border is painted over what's in it,
            // and would cross the orb, which is taller than the tray.
            .child(div().absolute().inset_0().rounded_full().border_1().border_color(rgba(0xffffff40)))
            .child(
                div()
                    .w(px(SIDE))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(2.))
                    .child(
                        mode("aero-shuffle")
                            .relative()
                            .child(glyph(Glyph::Shuffle, 17., lit(shuffle != Shuffle::Off)))
                            .when(shuffle == Shuffle::Albums, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .top(px(-1.))
                                        .right(px(-2.))
                                        .text_size(px(10.))
                                        .font_weight(weight(FontWeight::BOLD, false))
                                        .text_color(lit(true))
                                        .child("A"),
                                )
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                let mode = this.queue.shuffle().cycle();
                                this.set_shuffle(mode, cx);
                            })),
                    )
                    .child(
                        mode("aero-repeat")
                            .child(glyph(
                                if repeat == Repeat::Track {
                                    Glyph::RepeatOne
                                } else {
                                    Glyph::Repeat
                                },
                                17.,
                                lit(repeat != Repeat::None),
                            ))
                            .on_click(cx.listener(|this, _, _, cx| this.cycle_repeat(cx))),
                    )
                    .child(div().w(px(1.)).h(px(22.)).mx(px(8.)).bg(rgba(0xffffff33))),
            )
            .child(capsule)
            .child(
                div()
                    .w(px(SIDE))
                    .pl(px(10.))
                    .flex()
                    .items_center()
                    .child(self.volume_control(cx)),
            )
    }

    /// A bar showing `value` (0 to 1), for volume, seeking and the settings' sliders, in
    /// the theme's own look: under Aero a dark sunken track with a glassy fill in the
    /// wallpaper's colour, under the XRB the PS3 player's grey groove with a white fill,
    /// otherwise a `thin` line in the album's accent.
    fn bar(&self, value: f32, thin: f32) -> Div {
        let fill = div()
            .h_full()
            .rounded_full()
            .w(relative(value.clamp(0., 1.)));
        let track = div().w_full().rounded_full();
        match self.settings.theme {
            // Frutiger Aero styling: a hairline dark groove with a faint light edge, and a bright
            // fill in the wallpaper's colour.
            Theme::Aero => track
                .relative()
                .h(px(thin))
                .border_1()
                .border_color(rgba(0xffffff2e))
                .bg(rgba(0x000000a6))
                .child(fill.bg(self.aero_fill())),
            Theme::Xrb => xrb_groove(track.h(px(8.))).child(fill.bg(xrb_fill())),
            Theme::Album => track.h(px(thin)).bg(glass()).child(fill.bg(self.accent)),
            Theme::Stereo98 => {
                let pal = self.stereo_palette();
                div()
                    .relative()
                    .w_full()
                    .h(px(8.))
                    .bg(rgb(stereo98::FACE))
                    .p(px(2.))
                    .child(stereo98::bevel_overlay(true))
                    .child(div().h_full().w(relative(value.clamp(0., 1.))).bg(pal.selection))
            }
        }
    }

    /// Aero's fill, in the wallpaper's colour: bright, lighter along its top.
    fn aero_fill(&self) -> gpui::Background {
        let hue = self.aero_hue();
        let shade =
            |s: f32, l: f32, at: f32| gpui::linear_color_stop(gpui::hsla(hue, s, l, 1.), at);
        gpui::linear_gradient(180., shade(0.9, 0.8, 0.), shade(0.95, 0.55, 1.))
    }

    /// Aero's glossy ball knob, `size` across, at `value` along a slider, `top`
    /// down from it: deep in the wallpaper's colour, a bright shine over its top half.
    fn aero_knob(&self, value: f32, size: f32, top: f32) -> Div {
        let hue = self.aero_hue();
        let shade =
            |s: f32, l: f32, at: f32| gpui::linear_color_stop(gpui::hsla(hue, s, l, 1.), at);
        div()
            .absolute()
            .top(px(top))
            .left(relative(value.clamp(0., 1.)))
            .ml(px(-size / 2.))
            .size(px(size))
            .rounded_full()
            .border_1()
            .border_color(gpui::hsla(hue, 0.5, 0.82, 0.9))
            .bg(gpui::linear_gradient(
                180.,
                shade(0.85, 0.35, 0.),
                shade(0.95, 0.62, 1.),
            ))
            .shadow(vec![drop_shadow(1., 2., 0.6)])
            .child(
                div()
                    .absolute()
                    .top(px(0.5))
                    .left(relative(0.12))
                    .w(relative(0.76))
                    .h(relative(0.48))
                    .rounded_full()
                    .bg(gpui::linear_gradient(
                        180.,
                        stop(0xffffffee, 0.),
                        stop(0xffffff40, 1.),
                    )),
            )
    }

    /// The Aero wallpaper's hue: the album's with album colours on, else the slider's.
    fn aero_hue(&self) -> f32 {
        let accent = Hsla::from(self.backdrop.to.accent);
        aero::Paint::new(self.settings.aero, (accent.s > 0.1).then_some(accent.h)).back
    }

    /// Previous, play/pause and next, as drawn icons. Under Aero, laid out as the style's
    /// `AeroControls` say.
    fn transport(&self, ids: [&'static str; 3], playing: bool, cx: &mut Context<Self>) -> Div {
        let prev = cx.listener(|this, _: &ClickEvent, _, cx| this.prev(cx));
        let play = cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_play(cx));
        let next = cx.listener(|this, _: &ClickEvent, _, cx| this.next(cx));
        let face = if playing { Glyph::Pause } else { Glyph::Play };
        if self.settings.theme == Theme::Xrb {
            return self.xrb_transport(ids, playing, cx);
        }
        if !aero() {
            let round = |id: &'static str, side: f32, kind: Glyph| {
                div()
                    .id(id)
                    .size(px(side))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .bg(glass())
                    .hover(|s| s.bg(glass_hover()))
                    .child(glyph(kind, side * 0.4, text()))
            };
            return div()
                .flex()
                .flex_none()
                .items_center()
                .gap_3()
                .child(round(ids[0], 34., Glyph::Prev).on_click(prev))
                .child(round(ids[1], 44., face).on_click(play))
                .child(round(ids[2], 34., Glyph::Next).on_click(next));
        }
        match aero_controls(self.settings.aero.style) {
            AeroControls::Capsule => {
                let end_hover = aero_tint(0.65, 0.72, 0.22);
                let capsule_border = aero_tint(0.38, 0.76, 0.78);
                let end = |id: &'static str, kind: Glyph| {
                    div()
                        .id(id)
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .w(px(46.))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(end_hover))
                        .active(|s| s.bg(rgba(0x00000040)))
                        .child(glyph(kind, 15., rgb(0xffffff)))
                };
                let capsule = div()
                    .relative()
                    .flex_none()
                    .w(px(132.))
                    .h(px(56.))
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .top(px(11.))
                            .h(px(34.))
                            .rounded_full()
                            .border_1()
                            .border_color(capsule_border)
                            .bg(dark_glass())
                            .child(sheen(0.46, 0x66))
                            .child(
                                end(ids[0], Glyph::Prev)
                                    .left_0()
                                    .pl(px(11.))
                                    .rounded_l(px(17.))
                                    .on_click(prev),
                            )
                            .child(
                                end(ids[2], Glyph::Next)
                                    .right_0()
                                    .justify_end()
                                    .pr(px(11.))
                                    .rounded_r(px(17.))
                                    .on_click(next),
                            ),
                    )
                    .child(
                        orb(ids[1], 56., face)
                            .absolute()
                            .left(px(38.))
                            .top_0()
                            .on_click(play),
                    );
                self.aero_tray(capsule, cx)
            }
            AeroControls::Balls => div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .child(glass_ball(ids[0], 32., Glyph::Prev).on_click(prev))
                .child(orb(ids[1], 48., face).on_click(play))
                .child(glass_ball(ids[2], 32., Glyph::Next).on_click(next)),
        }
    }

    /// Click or drag to set, scroll to nudge, click the speaker or the number to mute.
    /// Under Aero, a dark sunken track with a bright glassy fill so it reads over any
    /// wallpaper: with a glossy knob beside the capsule, the level in a glass pill beside
    /// the balls.
    fn volume_control(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let level = self.settings.volume;
        let bounds = self.volume_bounds.clone();
        let style = aero().then(|| aero_controls(self.settings.aero.style));
        let label = if level == 0. {
            "Muted".to_string()
        } else {
            format!("{:.0}%", level * 100.)
        };
        let mute = |id: &'static str| {
            div()
                .id(id)
                .flex_none()
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| this.toggle_mute(cx)))
        };
        let xrb = self.settings.theme == Theme::Xrb;
        let speaker = if level == 0. {
            Glyph::Muted
        } else {
            Glyph::Speaker
        };
        let tray = style == Some(AeroControls::Capsule);
        // In the tray, a short slider: a hairline groove, a small glossy knob,
        // and the level shown above the knob only while it's pointed at or dragged.
        let width = if tray { 64. } else { 110. };
        div()
            .group("volume")
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .child(mute("mute").map(|d| {
                if xrb {
                    d.size(px(18.)).child(xrb_glyph(speaker, 18.))
                } else {
                    d.child(glyph(speaker, 18., text()))
                }
            }))
            .child(
                div()
                    .id("volume")
                    .relative()
                    .w(px(width))
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(
                        canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .map(|d| {
                        if tray {
                            d.child(self.bar(level, 4.)).child(
                                div()
                                    .absolute()
                                    .bottom(px(19.))
                                    .left(relative(level))
                                    .ml(px(-17.))
                                    .w(px(34.))
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .border_1()
                                    .border_color(rgba(0xffffff4d))
                                    .bg(dark_glass())
                                    .text_size(px(10.))
                                    .text_color(text())
                                    .flex()
                                    .justify_center()
                                    .when(self.drag.is_none(), |d| {
                                        d.opacity(0.).group_hover("volume", |s| s.opacity(1.))
                                    })
                                    .child(label.clone()),
                            )
                        } else {
                            d.child(self.bar(level, 4.))
                        }
                    })
                    .when(tray, |d| d.child(self.aero_knob(level, 12., 3.)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, _, cx| {
                            this.drag =
                                Some(Rc::new(|this: &mut Main, pos, cx: &mut Context<Main>| {
                                    this.set_volume_at(pos.x, cx)
                                }));
                            this.set_volume_at(e.position.x, cx)
                        }),
                    )
                    .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| {
                        this.set_volume(this.settings.volume + volume_step(e.delta), cx);
                    })),
            )
            .child(
                mute("volume-level")
                    .text_xs()
                    .map(|d| match style {
                        Some(AeroControls::Balls) => d
                            .px_2()
                            .rounded_full()
                            .border_1()
                            .border_color(rgba(0x9fc8e0b3))
                            .bg(dark_glass())
                            .text_color(text()),
                        // The tray shows the level above its knob instead.
                        Some(AeroControls::Capsule) => d.hidden(),
                        None if xrb => d
                            .w(px(40.))
                            .text_color(rgb(0xd2d2d2))
                            .hover(|s| s.text_color(rgb(0xffffff))),
                        None => d
                            .w(px(40.))
                            .text_color(text())
                            .hover(|s| s.text_color(self.accent)),
                    })
                    .child(label),
            )
    }
}

impl Render for Main {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.scale = window.scale_factor();
        // The native lyrics view sits above GPUI's layer, so hide it whenever anything
        // other than the lyrics tab is what the page shows (tabs, settings, editors,
        // popups, other views). The lyrics placeholder shows it again in its paint pass.
        #[cfg(target_os = "macos")]
        if let Some(overlay) = self.lyrics_overlay.clone() {
            let lyrics_tab = self.view == View::NowPlaying
                && self.settings.now_playing_tab == NowPlayingTab::Lyrics
                && self.settings_pane.is_none()
                && self.editor.is_none()
                && self.playlist_menu.is_none()
                && self.naming.is_none()
                && self.connecting.is_none()
                && !self.welcome
                && self.login.is_none()
                && self.tidal_login.is_none()
                && self.spotify_login.is_none()
                && self.youtube_login.is_none()
                && self.soloist_setup.is_none();
            if !lyrics_tab {
                overlay.borrow_mut().hide();
            }
        }
        let is_stereo98 = self.settings.theme == Theme::Stereo98;
        let is_light = is_stereo98
            || (self.settings.theme == Theme::Album
                && self.settings.default_look.tone == DefaultTone::Light);
        STEREO98.store(is_stereo98, Ordering::Relaxed);
        AERO.store(self.settings.theme == Theme::Aero, Ordering::Relaxed);
        LIGHT.store(is_light, Ordering::Relaxed);
        icons::LIGHT_ICONS.store(is_light, Ordering::Relaxed);
        icons::FLAT_RIBBON.store(self.settings.xrb.flat_icons, Ordering::Relaxed);
        if aero() {
            icons::AERO_HUE.store((self.aero_hue() * 360.).round() as u16, Ordering::Relaxed);
        }
        DEFAULT_FONT_ON.store(
            self.settings.font == DEFAULT_FONT && self.settings.theme != Theme::Stereo98,
            Ordering::Relaxed,
        );
        COVERS.with_borrow_mut(Vec::clear);
        BUBBLE_PANES.with_borrow_mut(Vec::clear);
        #[cfg(windows)]
        theme_icon(window, self.settings.theme);
        let (position, playing) = self.playback();
        self.playback_last = self.playback_shown();
        let song = self.queue.current().filter(|_| {
            self.settings.discord && playing && self.loading.is_none()
        });
        let source = song.and_then(|s| self.sources.provider(s.id.source()));
        discord::show(
            &self.settings.discord_app_id,
            song.map(|s| discord::Playing {
                source_kind: source
                    .as_ref()
                    .filter(|_| self.settings.discord_show_source)
                    .map(|p| p.kind()),
                show_album: self.settings.discord_show_album,
                album_id: s.album_id.clone(),
                cover: s.cover.clone(),
                source_covers: self.settings.discord_source_covers,
                look_up_cover: self.settings.discord_covers,
                title: s.title.clone(),
                artist: s.artist.clone(),
                album: s.album.clone(),
                position: position.as_secs(),
                duration: s.duration.into(),
                art: theme_art(self.settings.theme).0,
                small_art: theme_art(self.settings.theme).1,
            }),
            source,
        );
        let root =
            div()
                .key_context("Player")
                .track_focus(&self.focus)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.cancel_capture(cx)),
                )
                .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                    if let Some(drag) = this.drag.clone() {
                        if e.pressed_button == Some(MouseButton::Left) {
                            drag(this, e.position, cx);
                        } else {
                            this.end_drag(cx);
                        }
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.end_drag(cx)),
                )
                .on_action(cx.listener(Self::on_play_pause))
                .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
                .on_key_down(cx.listener(|this, e: &gpui::KeyDownEvent, _, cx| {
                    this.capture_key(&e.keystroke, cx)
                }))
                .on_action(cx.listener(Self::on_play))
                .on_action(cx.listener(Self::on_stop))
                .on_action(cx.listener(Self::on_next))
                .on_action(cx.listener(Self::on_previous))
                .on_action(cx.listener(Self::on_seek_forward))
                .on_action(cx.listener(Self::on_seek_back))
                .on_action(cx.listener(Self::on_focus_search))
                .on_action(cx.listener(Self::on_unfocus))
                .on_action(cx.listener(Self::on_quit))
                .on_action(cx.listener(Self::on_minimize))
                .on_action(cx.listener(Self::on_hide))
                .on_action(cx.listener(Self::on_hide_others))
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .text_color(text())
                .text_sm()
                .when(!self.settings.font.is_empty(), |d| {
                    d.font_family(active_font(&self.settings))
                });
        if let Some(waiting) = self.connecting {
            return root.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(dim())
                    .child(waiting),
            );
        }
        if self.tidal_login.is_some() {
            return root.child(self.tidal_login_view(cx));
        }
        if self.spotify_login.is_some() {
            return root.child(self.spotify_login_view(cx));
        }
        if self.youtube_login.is_some() {
            return root.child(self.youtube_login_view(cx));
        }
        if self.apple_login.is_some() {
            return root.child(self.apple_login_view(cx));
        }
        // A refused song asks for Spotify's player there and then: a link alone is easy to miss.
        if let Some(source) = self.soloist_offer.clone()
            && !self.soloist_asked
            && !crate::soloist::ready(&source)
        {
            self.soloist_asked = true;
            self.show_soloist_setup(source, window, cx);
        }
        if self.soloist_setup.is_some() {
            return root.child(self.soloist_setup_view(cx));
        }
        if self.welcome {
            return root.child(self.welcome_view(cx));
        }
        if self.login.as_ref().is_some_and(|login| !login.focused) {
            let input = {
                let login = self.login.as_ref().expect("login was just checked");
                let server = login.server.read(cx).text().to_string();
                let user = login.user.read(cx).text().to_string();
                if server.is_empty() {
                    login.server.clone()
                } else if user.is_empty() {
                    login.user.clone()
                } else {
                    login.secret.clone()
                }
            };
            window.focus(&input.focus_handle(cx), cx);
            if let Some(login) = &mut self.login {
                login.focused = true;
            }
        }
        if self.login.is_some() {
            return root.child(self.login_view(cx));
        }
        // Under Aero, a light smoke over the bright wallpaper keeps the light text readable.
        let main = div()
            .flex()
            .flex_1()
            .min_h(px(0.))
            .when(aero(), |d| d.bg(gpui::hsla(0., 0., 0., 1. - MAIN_SMOKE)))
            .child(self.sidebar_shown(window, cx));
        let main = if self.settings_pane.is_some() {
            main.child(self.settings_view(cx))
        } else if self.editor.is_some() {
            main.child(self.editor_view(cx))
        } else if self.view == View::NowPlaying {
            main.child(self.now_playing_view(window, cx))
        } else if self.view == View::Loved && self.list.len() == 0 && matches!(self.detail, Detail::Tracks(..)) {
            // A streaming library with only liked songs has no album pane to switch to.
            main.child(self.detail_view(cx))
        } else if self.view == View::Moods && matches!(self.list, List::Genres(_)) && !self.album_page {
            main.child(self.moods_page(cx))
        } else if matches!(self.list, List::Home(_) | List::Shelves(_)) {
            // A service's own pages take the whole width; an album or playlist opened from
            // them shows as the gallery's album page, with a way back.
            if self.album_page && matches!(self.detail, Detail::Album(..) | Detail::Playlist(..)) {
                main.child(self.gallery_view(window, cx).into_any_element())
            } else if self.view == View::Search && self.show_tracks {
                main.child(self.all_songs(cx))
            } else {
                main.child(self.home_page(window, cx))
            }
        } else if self.settings.gallery {
            main.child(self.gallery_view(window, cx))
        } else {
            main.child(self.list_view(cx)).child(self.detail_view(cx))
        };
        if let Some(naming) = &mut self.naming
            && !naming.focused
        {
            naming.focused = true;
            window.focus(&naming.input.focus_handle(cx), cx);
        }
        let menu = self.playlist_menu.clone();
        let naming = self
            .naming
            .as_ref()
            .map(|n| self.naming_view(n, cx).into_any_element());
        root.relative()
            .child(main)
            .child(self.player_bar(cx))
            .when_some(menu, |d, (songs, at)| {
                d.child(
                    deferred(
                        anchored()
                            .position(at + point(px(-12.), px(14.)))
                            .snap_to_window_with_margin(px(8.))
                            .child(self.playlist_menu_view(&songs, cx)),
                    )
                    .with_priority(2),
                )
            })
            .children(naming)
    }
}

/// The window's root: the backdrop (the album's colours, or the XRB wave), with the
/// rest of the window over it as a cached view, so a backdrop frame repaints the
/// backdrop without rebuilding the UI. The wave is drawn on a background thread.
struct Shell {
    #[cfg(all(test, windows))]
    bench_frames: u32,
    #[cfg(all(test, windows))]
    bench_updates: u32,
    main: Entity<Main>,
    wave: Arc<std::sync::Mutex<xrb::Wave>>,
    shown: Rc<std::cell::RefCell<xrb::Shown>>,
    /// The analogous washes over the XRB gradient, baked into a small image, and when.
    washes: Rc<std::cell::RefCell<Option<(Arc<RenderImage>, Instant)>>>,
    /// A frame is being drawn; the next waits for it.
    drawing: bool,
    /// Where the wave is in its motion, and when that last moved on (or was held while
    /// paused), so it never jumps.
    wave_t: f32,
    wave_last: Instant,
    /// The Aero wallpaper, and whether one is being drawn.
    aero: Rc<std::cell::RefCell<aero::Shown>>,
    aero_drawing: bool,
    /// The Aero bubbles, their sprite, and when they last moved.
    bubbles: Rc<std::cell::RefCell<Vec<aero::Bubble>>>,
    /// What's behind each bubble, bent through its rim, redrawn as they move.
    lenses: Rc<std::cell::RefCell<Vec<Option<aero::Lens>>>>,
    /// The same over album covers, bending the covers.
    cover_lenses: Rc<std::cell::RefCell<Vec<Option<aero::Lens>>>>,
    bubbles_last: Instant,
    /// LiquidGlass's renderer for the glass bubbles, made on first use; `Err` once it
    /// couldn't be (no OpenGL), and the bubbles stay soap.
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    liquid: Liquid,
    xrb_fade: XrbFade,
    /// Whether the shared backdrop layer under GPUI's view is showing (the Default
    /// or Aero theme on macOS).
    backdrop_external: bool,
    #[cfg(target_os = "macos")]
    backdrop_layer: Option<crate::mac_backdrop::Backdrop>,
    /// Whether the XRB wave is on its own Metal layer under GPUI's view (macOS).
    #[cfg(target_os = "macos")]
    xrb_external: bool,
    #[cfg(target_os = "macos")]
    xrb_layer: Option<crate::mac_xrb::XrbWave>,
    #[cfg(any(windows, target_os = "macos"))]
    xrb_native: XrbNativeFade,
    #[cfg(windows)]
    /// Aero's composition layers, while Aero is drawn on them rather than by GPUI, and
    /// whether they failed (GPUI draws it then).
    #[cfg(windows)]
    aero_layers: Rc<std::cell::RefCell<Option<crate::aero_layer::Layers>>>,
    #[cfg(windows)]
    aero_failed: Rc<std::cell::Cell<bool>>,
    /// The wallpaper and bubbles are on the underlay; and those over the covers and the
    /// settings pane on the overlay (not while a menu is open: it would cover the menu).
    #[cfg(any(windows, target_os = "macos"))]
    aero_external: bool,
    #[cfg(target_os = "macos")]
    films: Option<Rc<std::cell::RefCell<crate::mac_backdrop::Films>>>,
    #[cfg(windows)]
    aero_over: bool,
    #[cfg(windows)]
    native_wave: Option<xrb::native::Layer>,
    #[cfg(windows)]
    native_failed: bool,
    #[cfg(windows)]
    native_look: Option<XrbLook>,
    #[cfg(windows)]
    native_particles: Option<crate::particles::native::Layer>,
    /// Whether the particle visualizer failed to initialize on Windows.
    #[cfg(windows)]
    particles_failed: bool,
    #[cfg(windows)]
    last_theme_tick: Instant,
    #[cfg(windows)]
    soloist_loopback: Option<(u32, crate::audio_tap::loopback::Loopback)>,
    /// The wave frame last drawn on the Metal layer: logical size, look and wave moment.
    #[cfg(target_os = "macos")]
    xrb_wave_key: Option<((u32, u32), XrbLook, u32)>,
}

/// The XRB backdrop fading from one album's light to the next: the old gradient blends
/// into the new and the old washes fade out where they lie as the new ones fade in, so
/// nothing swings round on its way.
#[derive(Default)]
struct XrbFade {
    /// The backdrop blend it's fading for, by when that started.
    since: Option<Instant>,
    /// The gradient on screen when it started, and on screen now.
    from: Option<(Rgba, Rgba)>,
    shown: Option<(Rgba, Rgba)>,
    /// Washes on their way out, each with its opacity when this fade started: the last
    /// album's, and any an earlier fade hadn't finished with, so skipping quickly never
    /// drops a layer still on screen.
    washes: Vec<(Arc<RenderImage>, f32)>,
    /// How far the fade had got.
    t: f32,
}

/// How long the XRB takes to fade from one album's colours to the next.
const XRB_FADE: Duration = Duration::from_millis(2400);

/// The same fade for the XRB backdrop on native layers: its old washes are frozen scenes
/// (their opacity at the fade's start), and the current drifted scene is the one baked last.
#[cfg(any(windows, target_os = "macos"))]
#[derive(Default)]
struct XrbNativeFade {
    since: Option<Instant>,
    from: Option<(Rgba, Rgba)>,
    shown: Option<(Rgba, Rgba)>,
    washes: Vec<(Scene, f32)>,
    current: Option<Scene>,
    t: f32,
    last_bake: Option<Instant>,
    #[cfg(target_os = "macos")]
    last_size: Option<(u32, u32)>,
    #[cfg(target_os = "macos")]
    last_gradient: Option<(Rgba, Rgba)>,
    #[cfg(target_os = "macos")]
    last_harmony: Option<bool>,
}

/// CPU time so far (kernel and user) of this process (every thread) and of the UI thread
/// calling, for the benchmark.
#[cfg(all(windows, test))]
fn process_cpu() -> (Duration, Duration) {
    use windows::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentProcess, GetCurrentThread, GetProcessTimes, GetThreadTimes},
    };
    let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    let (mut a, mut b, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: pseudo handles for this process and thread, and four FILETIMEs each fills.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut kernel, &mut user).ok() };
    let process = Duration::from_nanos((ticks(kernel) + ticks(user)) * 100);
    unsafe { GetThreadTimes(GetCurrentThread(), &mut a, &mut b, &mut kernel, &mut user).ok() };
    (
        process,
        Duration::from_nanos((ticks(kernel) + ticks(user)) * 100),
    )
}

impl Shell {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let main = cx.new(|cx| Main::new(window, cx));
        #[cfg(all(windows, test))]
        if let Ok(mode) = std::env::var("LARPLAYER_RENDER_BENCH") {
            main.update(cx, |main, _| {
                main.settings.pause_unfocused = false;
                main.settings.xrb.full_rate = mode == "display";
                main.settings.aero.full_rate = matches!(mode.as_str(), "aero-display" | "soap-display");
                if matches!(mode.as_str(), "soap" | "soap-display") {
                    main.settings.aero.bubbles = true;
                    main.settings.aero.glass = false;
                }
                main.settings.full_rate_unfocused = true;
                main.settings.theme = match mode.as_str() {
                    "xrb" | "verify" | "display" => Theme::Xrb,
                    "aero" | "aero-display" | "soap" | "soap-display" => Theme::Aero,
                    "stereo98" => Theme::Stereo98,
                    _ => Theme::Album,
                };
            });
            cx.spawn_in(window, async move |this, cx| {
                let start = Instant::now();
                // CPU from 3 s in, once the layers and shaders are made.
                let mut cpu_start = None;
                let seconds = if mode == "verify" { 2 } else { 10 };
                let mut before = None;
                while start.elapsed() < Duration::from_secs(seconds) {
                    cx.background_executor().timer(Duration::from_millis(22)).await;
                    if cpu_start.is_none() && start.elapsed() >= Duration::from_secs(3) {
                        cpu_start = Some((Instant::now(), process_cpu()));
                    }
                    if mode == "redraw" {
                        this.update(cx, |_, cx| cx.notify()).unwrap();
                    }
                    if mode == "verify" && before.is_none() && start.elapsed() >= Duration::from_secs(1) {
                        before = this.update_in(cx, |shell, window, _| {
                            window.resize(size(px(1500.), px(900.)));
                            shell.native_wave.as_ref().map(|l| (l.size, l.chains()))
                        }).unwrap();
                    }
                }
                this.update_in(cx, |shell, window, cx| {
                    eprintln!("viewport {:?}, refresh {:?}, {} animation updates",
                        window.viewport_size(), window.refresh_interval(cx), shell.bench_updates);
                    if matches!(mode.as_str(), "soap" | "soap-display")
                        && std::env::var_os("LARPLAYER_GPUI_AERO").is_none()
                    {
                        assert!(shell.aero_external && shell.aero_layers.borrow().is_some());
                        assert!(shell.bench_updates > shell.bench_frames, "bubble animation redrew the UI");
                    }
                    if mode == "verify" {
                        let layer = shell.native_wave.as_ref().expect("native XRB validation failed");
                        let (size, chains) = before.expect("no XRB layer to resize");
                        assert_ne!(layer.size, size, "the layer didn't follow the window");
                        // A new chain shows the desktop, or a second wave over the first, until it settles.
                        assert!(layer.chains() == chains, "resizing replaced the layer's swap chains");
                    }
                    eprintln!(
                        "{mode}: {} shell renders in {:?}, {:?} of CPU ({:?} on the UI thread) in the last {:?}, native XRB: {}, Aero layers: {}",
                        shell.bench_frames,
                        start.elapsed(),
                        cpu_start.map(|(_, c)| process_cpu().0 - c.0).unwrap_or_default(),
                        cpu_start.map(|(_, c)| process_cpu().1 - c.1).unwrap_or_default(),
                        cpu_start.map(|(at, _)| at.elapsed()).unwrap_or_default(),
                        shell.native_wave.is_some(),
                        shell.aero_layers.borrow().is_some()
                    );
                    cx.quit();
                }).unwrap();
            }).detach();
        }
        // The lyrics pane on macOS draws on its own Core Animation layer above GPUI's
        // view, so lyric fades and scrolling don't redraw the GPUI page.
        #[cfg(target_os = "macos")]
        {
            let (lyrics_tx, mut lyrics_rx) = tokio::sync::mpsc::unbounded_channel::<Duration>();
            if let Some(overlay) = crate::mac_lyrics::LyricsOverlay::new(window, lyrics_tx)
                .map(|overlay| Rc::new(std::cell::RefCell::new(overlay)))
            {
                main.update(cx, |main, cx| {
                    main.lyrics_overlay = Some(overlay);
                    cx.spawn(async move |this, cx| {
                        while let Some(at) = lyrics_rx.recv().await {
                            if this.update(cx, |this, cx| this.seek(at, cx)).is_err() {
                                break;
                            }
                        }
                    })
                    .detach();
                });
            }
        }
        #[cfg(target_os = "macos")]
        let backdrop_layer = crate::mac_backdrop::Backdrop::new(window);
        #[cfg(target_os = "macos")]
        let xrb_layer =
            crate::mac_xrb::XrbWave::new(window, backdrop_layer.as_ref().map(|layer| layer.view()));
        #[cfg(any(windows, target_os = "macos"))]
        cx.observe_window_visibility(window, |this, visibility, _, cx| {
            this.wave_last = Instant::now();
            this.bubbles_last = Instant::now();
            if visibility.is_visible() {
                cx.notify();
            }
        })
        .detach();
        // Backdrop motion: the album washes drift slowly while an album's
        // colours show; the XRB wave draws a frame every tick or, set to the
        // display's rate, each finished frame starts the next.
        cx.spawn_in(window, async move |this, cx| {
            let mut deadline = Instant::now();
            let mut previous = Duration::ZERO;
            loop {
                #[cfg(windows)]
                let mut native_wave = false;
                #[cfg(not(windows))]
                let native_wave = false;
                let Ok(frame) = this.update_in(cx, |this, window, cx| {
                    #[cfg(windows)]
                    {
                        native_wave = this.native_wave.is_some()
                            || this.aero_external
                            || this.native_particles.is_some();
                    }
                    let main = this.main.read(cx);
                    let settings = &main.settings;
                    #[cfg(windows)]
                    {
                        if !window.is_visible() {
                            return TICK;
                        }
                        if main.visualizer_open() && this.native_particles.is_some() {
                            let active = window.is_window_active();
                            let v = settings.particles;
                            let playing = if main.remote {
                                main.soloist.as_ref().is_some_and(|s| s.player().position().1)
                            } else {
                                main.audio
                                    .as_ref()
                                    .is_some_and(|a| !a.player.is_paused() && !a.player.empty())
                            };
                            if !active && v.pause_unfocused {
                                return TICK;
                            }
                            if !active && !v.full_rate_unfocused {
                                return Duration::from_nanos(33_333_333);
                            }
                            if v.full_rate {
                                return window
                                    .refresh_interval(cx)
                                    .unwrap_or(Duration::from_nanos(16_666_667));
                            }
                            return if playing {
                                Duration::from_nanos(22_222_222)
                            } else {
                                Duration::from_nanos(66_666_667)
                            };
                        }
                        if settings.theme == Theme::Xrb
                            && this.native_wave.is_some()
                            && settings.xrb.full_rate
                            && wave_moving(settings.pause_unfocused, window)
                            && (window.is_window_active() || settings.full_rate_unfocused)
                        {
                            return window
                                .refresh_interval(cx)
                                .unwrap_or(Duration::from_nanos(16_666_667));
                        }
                        let active = window.is_window_active();
                        if settings.theme == Theme::Aero
                            && this.aero_external
                            && settings.aero.full_rate
                            && settings.aero.bubbles
                            && (active || !settings.pause_unfocused)
                            && (active || settings.full_rate_unfocused)
                        {
                            return window
                                .refresh_interval(cx)
                                .unwrap_or(Duration::from_nanos(16_666_667));
                        }
                    }
                    #[cfg(target_os = "macos")]
                    {
                        if !window.is_visible() {
                            return TICK;
                        }
                        match settings.theme {
                            Theme::Aero if !this.aero.borrow().fading() => {
                                let look = settings.aero;
                                let active = window.is_window_active();
                                if !look.bubbles || (settings.pause_unfocused && !active) {
                                    return TICK;
                                }
                                if !look.full_rate {
                                    // Run both effects on one clock. Ease off while paused
                                    // or in the background, keeping the bubbles in motion.
                                    return if !active { DEFAULT_FRAME } else { BUBBLE_FRAME };
                                }
                            }
                            Theme::Xrb if !wave_moving(settings.pause_unfocused, window) => {
                                return TICK;
                            }
                            // With its own layer the backdrop needs no GPUI redraws at all;
                            // the fallback draws at the rate the washes actually change.
                            Theme::Album | Theme::Stereo98 => {
                                return if this.backdrop_external && settings.theme == Theme::Album {
                                    TICK
                                } else if settings.theme == Theme::Stereo98 {
                                    TICK
                                } else {
                                    ALBUM_FRAME_MAC
                                };
                            }
                            _ => {}
                        }
                    }
                    match settings.theme {
                        Theme::Xrb => {
                            #[cfg(target_os = "macos")]
                            if this.xrb_external && settings.xrb.full_rate {
                                return display_frame();
                            }
                            WAVE_FRAME
                        }
                        #[cfg(target_os = "macos")]
                        Theme::Aero if this.aero_external && settings.aero.full_rate => {
                            display_frame()
                        }
                        Theme::Aero if settings.aero.bubbles => BUBBLE_FRAME,
                        #[cfg(not(target_os = "macos"))]
                        Theme::Album => {
                            if palette::is_neutral(&main.backdrop.to)
                                && main.backdrop.since.elapsed() >= Backdrop::BLEND
                            {
                                TICK
                            } else if main.backdrop.since.elapsed() < Backdrop::BLEND {
                                DEFAULT_FRAME
                            } else {
                                ALBUM_FRAME
                            }
                        }
                        Theme::Stereo98 => {
                            let (_, playing) = main.playback();
                            let active = !settings.pause_unfocused || window.is_window_active();
                            if active && (playing || stereo98::analyzer_active()) {
                                Duration::from_millis(33)
                            } else {
                                TICK
                            }
                        }
                        _ => DEFAULT_FRAME,
                    }
                }) else {
                    break;
                };
                let delay = if cfg!(target_os = "macos") || native_wave {
                    let now = Instant::now();
                    deadline += frame;
                    if frame != previous || deadline <= now {
                        deadline = now + frame;
                    }
                    previous = frame;
                    deadline - now
                } else {
                    frame
                };
                // The Windows thread-pool timer rounded 6 ms waits to ~15 ms
                // with no GPUI redraws. Sleep off the UI thread using Rust's
                // high-resolution wait, with at most one outstanding wakeup.
                if cfg!(windows) && native_wave && frame < Duration::from_millis(16) {
                    cx.background_executor()
                        .spawn(async move { std::thread::sleep(delay) })
                        .await;
                } else {
                    cx.background_executor().timer(delay).await;
                }
                if this
                    .update_in(cx, |this, window, cx| this.tick(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        // The Default backdrop on macOS has its own layer, so its drift ticks here
        // without waking GPUI: the UI is only drawn when the UI itself changes. It runs at
        // the same pace while the window is visible but unfocused, and skips the work
        // (slowing its wakeups) while hidden. `backdrop_external` is set by the render
        // that turns the layer on; until then it costs one sleep.
        #[cfg(target_os = "macos")]
        cx.spawn_in(window, async move |this, cx| {
            let mut wait = ALBUM_FRAME_MAC;
            loop {
                cx.background_executor().timer(wait).await;
                let Ok(next) =
                    this.update_in(cx, |this, window, cx| this.step_underlay(window, cx))
                else {
                    break;
                };
                wait = next;
            }
        })
        .detach();
        Self {
            main,
            #[cfg(all(test, windows))]
            bench_frames: 0,
            #[cfg(all(test, windows))]
            bench_updates: 0,
            wave: Arc::default(),
            shown: Rc::default(),
            washes: Rc::default(),
            drawing: false,
            wave_t: 0.,
            wave_last: Instant::now(),
            aero: Rc::default(),
            aero_drawing: false,
            bubbles: Rc::default(),
            lenses: Rc::default(),
            cover_lenses: Rc::default(),
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            liquid: Liquid::default(),
            bubbles_last: Instant::now(),
            xrb_fade: XrbFade::default(),
            backdrop_external: false,
            #[cfg(target_os = "macos")]
            films: backdrop_layer
                .as_ref()
                .filter(|_| std::env::var_os("LARPLAYER_GPUI_AERO").is_none())
                .and_then(|layer| crate::mac_backdrop::Films::new(window, layer))
                .map(|films| Rc::new(std::cell::RefCell::new(films))),
            #[cfg(target_os = "macos")]
            backdrop_layer,
            #[cfg(target_os = "macos")]
            xrb_external: false,
            #[cfg(target_os = "macos")]
            xrb_layer,
            #[cfg(any(windows, target_os = "macos"))]
            xrb_native: XrbNativeFade::default(),
            #[cfg(windows)]
            native_wave: None,
            #[cfg(windows)]
            aero_layers: Default::default(),
            #[cfg(windows)]
            aero_failed: Rc::new(std::cell::Cell::new(
                std::env::var_os("LARPLAYER_GPUI_AERO").is_some(),
            )),
            #[cfg(any(windows, target_os = "macos"))]
            aero_external: false,
            #[cfg(windows)]
            aero_over: false,
            #[cfg(windows)]
            native_failed: std::env::var_os("LARPLAYER_SOFTWARE_XRB").is_some(),
            #[cfg(windows)]
            native_look: None,
            #[cfg(windows)]
            native_particles: None,
            #[cfg(windows)]
            particles_failed: false,
            #[cfg(windows)]
            last_theme_tick: Instant::now(),
            #[cfg(windows)]
            soloist_loopback: None,
            #[cfg(target_os = "macos")]
            xrb_wave_key: None,
        }
    }

    /// Moves the XRB fade on: the gradient to show now, the old washes fading out with
    /// their opacity, the album's scene the new ones come from, and how far in they are.
    fn xrb_fade(
        &mut self,
        window: &mut Window,
        cx: &App,
    ) -> ((Rgba, Rgba), Vec<(Arc<RenderImage>, f32)>, Scene, f32) {
        let main = self.main.read(cx);
        let backdrop = &main.backdrop;
        let fade = &mut self.xrb_fade;
        if fade.since != Some(backdrop.since) {
            // A new album: fade from whatever is on screen now.
            fade.since = Some(backdrop.since);
            fade.from = fade.shown;
            let shown = 1. - fade.t;
            for layer in &mut fade.washes {
                layer.1 *= shown;
            }
            fade.washes.extend(
                self.washes
                    .borrow_mut()
                    .take()
                    .map(|(image, _)| (image, fade.t)),
            );
            for (old, _) in fade.washes.extract_if(.., |layer| layer.1 < 0.01) {
                window.drop_image(old).ok();
            }
        }
        let t = ease_in_out(
            ((Instant::now() - backdrop.since).as_secs_f32() / XRB_FADE.as_secs_f32()).min(1.),
        );
        fade.t = t;
        // The washes' scene: the album's, or one made from the XRB's own colour as an
        // album's is made from its cover.
        let scene = match xrb::own(main.settings.xrb) {
            Some(own) => palette::scene(own, 7),
            None => backdrop.to,
        };
        let to = palette::drift(&scene, main.started.elapsed().as_secs_f32());
        let target = xrb::backdrop(main.settings.xrb, to.accent);
        let from = fade.from.unwrap_or(target);
        let lerp = |a: Rgba, b: Rgba| Rgba {
            r: a.r + (b.r - a.r) * t,
            g: a.g + (b.g - a.g) * t,
            b: a.b + (b.b - a.b) * t,
            a: 1.,
        };
        let shown = (lerp(from.0, target.0), lerp(from.1, target.1));
        fade.shown = Some(shown);
        if t >= 1. {
            for (old, _) in fade.washes.drain(..) {
                window.drop_image(old).ok();
            }
        }
        (
            shown,
            fade.washes
                .iter()
                .map(|(image, o)| (image.clone(), o * (1. - t)))
                .collect(),
            to,
            t,
        )
    }

    /// What the Aero wallpaper is drawn with: the look, and the hue of the album the
    /// backdrop is blending to (none for a grey cover or no album). Drawn once for where
    /// the blend ends, then faded in, rather than redrawn at every step of the blend.
    #[cfg(windows)]
    fn aero_parts(&self, soap: bool) -> AeroParts {
        AeroParts {
            soap,
            layers: self.aero_layers.clone(),
            failed: self.aero_failed.clone(),
            aero: self.aero.clone(),
            bubbles: self.bubbles.clone(),
            cover_lenses: self.cover_lenses.clone(),
            liquid: self.liquid.clone(),
        }
    }

    fn aero_paint(&self, cx: &App) -> aero::Paint {
        let main = self.main.read(cx);
        let accent = gpui::Hsla::from(main.backdrop.to.accent);
        aero::Paint::new(main.settings.aero, (accent.s > 0.1).then_some(accent.h))
    }

    /// The Aero theme's frame: draws the wallpaper if the window's size or the look has
    /// changed, and moves the bubbles on (held while the window isn't the active one, unless
    /// set to keep moving).
    fn tick_aero(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = &self.main.read(cx).settings;
        let (look, pause) = (settings.aero, settings.pause_unfocused);
        self.draw_wallpaper(window, cx);
        // On its own layers the bubbles move, and the wallpaper fades, without GPUI.
        #[cfg(windows)]
        if self.aero_external {
            let moving = look.bubbles && !(pause && !window.is_window_active());
            if moving {
                self.step_bubbles(look.glass, window);
            }
            if (moving || self.aero.borrow().fading())
                && (!self.aero_parts(!look.glass).present(self.aero_over, window) || !self.aero_over)
            {
                cx.notify();
            }
            return;
        }
        #[cfg(target_os = "macos")]
        if self.aero_external && !look.glass && look.bubbles && !self.aero.borrow().fading() {
            if wave_moving(pause, window) {
                self.step_bubbles(false, window);
                if let Some(films) = &self.films {
                    films.borrow_mut().update(
                        &self.bubbles.borrow(),
                        window.scale_factor(),
                        MAIN_SMOKE,
                    );
                }
            }
            return;
        }
        if self.aero.borrow().fading() {
            cx.notify();
        }
        if !look.bubbles || (pause && !window.is_window_active()) {
            return;
        }
        // At the display's rate, each frame shown moves them on and asks for the next;
        // this only restarts that once the window is active again (or keeps it going).
        if !look.full_rate {
            self.step_bubbles(look.glass, window);
        }
        cx.notify();
    }

    /// Moves the bubbles on by the time since they last moved, and bends what's behind each
    /// anew.
    fn step_bubbles(&mut self, glass: bool, window: &mut Window) {
        let now = Instant::now();
        let dt = (now - self.bubbles_last).as_secs_f32().min(0.1);
        self.bubbles_last = now;
        let viewport = window.viewport_size();
        let (w, h) = (f32::from(viewport.width), f32::from(viewport.height));
        #[cfg(all(test, windows))]
        {
            self.bench_updates += 1;
        }
        let mut bubbles = self.bubbles.borrow_mut();
        let mut rng = fastrand::Rng::new();
        if bubbles.is_empty() {
            *bubbles = aero::spawn(w, h, &mut rng);
        }
        aero::settle(&mut bubbles, w, h, &mut rng);
        aero::step(&mut bubbles, dt, w, h);
        // For looking at the bubbles closely: `LARPLAYER_BUBBLES="x,y,r;x,y,r"` pins them there.
        if let Ok(pinned) = std::env::var("LARPLAYER_BUBBLES") {
            *bubbles = pinned
                .split(';')
                .filter_map(|b| {
                    let v: Vec<f32> = b.split(',').filter_map(|n| n.trim().parse().ok()).collect();
                    (v.len() == 3).then(|| aero::Bubble {
                        x: v[0],
                        y: v[1],
                        r: v[2],
                        ..aero::Bubble::default()
                    })
                })
                .collect();
        }
        // With Liquid Glass off, bubbles are just their cached soap-film sprites. Do not
        // manufacture per-bubble refracted images on the CPU; besides being expensive, that
        // made the off setting do more work than the glass setting on macOS.
        if !glass {
            let old = self.lenses.replace(Vec::new());
            drop_stale(old, &self.lenses.borrow(), window);
            let old = self.cover_lenses.replace(Vec::new());
            drop_stale(old, &self.cover_lenses.borrow(), window);
            return;
        }
        // The live glass materials sample the wallpaper on the GPU; no CPU lens images.
        #[cfg(target_os = "macos")]
        if glass {
            return;
        }
        // On Windows, `aero_layer` draws all background glass bubbles in one instanced shader
        // pass directly on the underlay, so no per-bubble LiquidGlass snapshots are needed.
        #[cfg(windows)]
        if self.aero_external {
            let old = self.lenses.replace(Vec::new());
            drop_stale(old, &self.lenses.borrow(), window);
            return;
        }
        // Every step, so the bend moves with the bubble.
        let wall = self.aero.borrow().pixels.clone();
        if let Some(wall) = wall {
            let scale = wall.width() as f32 / w.max(1.);
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            if glass {
                let mut liquid = self.liquid.borrow_mut();
                let renderer = liquid.get_or_insert_with(|| {
                    crate::liquid_glass::Glass::new().map_err(|e| format!("{e:#}"))
                });
                if let Ok(renderer) = renderer {
                    let fade = self.aero.borrow().fade();
                    let behind: Vec<_> = bubbles
                        .iter()
                        .map(|_| wall_layers(&wall, &fade, w))
                        .collect();
                    match aero::glass_lenses(renderer, &bubbles, &behind, window.scale_factor(), 0)
                    {
                        Ok(fresh) => {
                            let old = self.lenses.replace(fresh);
                            drop_stale(old, &self.lenses.borrow(), window);
                            return;
                        }
                        // GPUI's device was lost and made again: start over on the new one.
                        Err(e) => {
                            eprintln!("liquid glass: {e}");
                            *liquid = None;
                        }
                    }
                }
            }
            let fresh = bubbles
                .iter()
                .map(|b| aero::lens_image(&wall, scale, (0., 0.), b, scale, [0., 0., w, h]))
                .collect();
            let old = self.lenses.replace(fresh);
            drop_stale(old, &self.lenses.borrow(), window);
        }
    }

    /// Draws the Aero wallpaper on a background thread, at half the window's resolution,
    /// unless it's already drawn (or being drawn) for this size and look.
    fn draw_wallpaper(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (device, viewport) = (window.scale_factor(), window.viewport_size());
        let key = (
            (f32::from(viewport.width) * device / 2.).ceil() as usize,
            (f32::from(viewport.height) * device / 2.).ceil() as usize,
            self.aero_paint(cx),
        );
        if self.aero_drawing || self.aero.borrow().key == Some(key) {
            return;
        }
        self.aero_drawing = true;
        self.aero.borrow_mut().key = Some(key);
        cx.spawn_in(window, async move |this, cx| {
            let pixels = cx
                .background_executor()
                .spawn(async move { aero::wallpaper(key.2, key.0, key.1) })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.aero_drawing = false;
                this.aero.borrow_mut().put(pixels);
                // The size or look may have moved on while it drew.
                this.draw_wallpaper(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(any(windows, target_os = "macos"))]
        if !window.is_visible() {
            return;
        }
        let underlay_drives = self.backdrop_external;
        #[cfg(windows)]
        let particles_active = self.main.read(cx).visualizer_open();
        #[cfg(windows)]
        if particles_active {
            self.tick_particles(window, cx);
        }
        let main = self.main.read(cx);
        #[cfg(windows)]
        if particles_active {
            let theme_due = match main.settings.theme {
                Theme::Album => {
                    if main.backdrop.since.elapsed() < Backdrop::BLEND {
                        DEFAULT_FRAME
                    } else {
                        ALBUM_FRAME
                    }
                }
                Theme::Xrb => {
                    if main.settings.xrb.full_rate {
                        Duration::ZERO
                    } else {
                        WAVE_FRAME
                    }
                }
                Theme::Aero => {
                    if main.settings.aero.full_rate {
                        Duration::ZERO
                    } else {
                        BUBBLE_FRAME
                    }
                }
                Theme::Stereo98 => {
                    let (_, playing) = main.playback();
                    if playing || stereo98::analyzer_active() {
                        Duration::from_millis(33)
                    } else {
                        TICK
                    }
                }
            };
            let now = Instant::now();
            if theme_due > Duration::ZERO
                && now.duration_since(self.last_theme_tick)
                    < theme_due.saturating_sub(Duration::from_millis(2))
            {
                return;
            }
            self.last_theme_tick = now;
        }
        if main.settings.theme == Theme::Aero {
            return self.tick_aero(window, cx);
        }
        if main.settings.theme == Theme::Stereo98 {
            let (_, playing) = main.playback();
            let active = !main.settings.pause_unfocused || window.is_window_active();
            if active && (playing || stereo98::analyzer_active()) {
                stereo98::step_analyzer(&main.tap, playing);
                cx.notify();
            }
            return;
        }
        if main.settings.theme != Theme::Xrb {
            if !palette::is_neutral(&main.backdrop.to) && !underlay_drives {
                cx.notify();
            }
            return;
        }
        let look = main.settings.xrb;
        let moving = wave_moving(main.settings.pause_unfocused, window);
        #[cfg(windows)]
        if self.native_wave.is_some() {
            self.advance_wave(if moving { xrb::pace(look) } else { 0. });
            if moving || self.xrb_native.t < 1. {
                if !self.present_wave(window, cx, true) {
                    cx.notify();
                }
            }
            return;
        }
        #[cfg(target_os = "macos")]
        if self.xrb_external {
            if !moving {
                self.advance_wave(0.);
                return;
            }
            let speed = if look.full_rate {
                xrb::pace(look)
            } else {
                WAVE_SLOW * xrb::pace(look)
            };
            self.advance_wave(speed);
            self.draw_xrb_layer(window, cx, false);
            return;
        }
        if !moving {
            self.advance_wave(0.);
        } else if look.full_rate {
            self.draw_wave(xrb::pace(look), window, cx); // starts the chain if it's idle
        } else {
            self.draw_wave(WAVE_SLOW * xrb::pace(look), window, cx);
        }
    }

    // The layer has its own swap chain. A tick presents only that chain; normal UI
    // repaints refresh it only on resize, device change or a change of settings.
    #[cfg(windows)]
    fn present_wave(&mut self, window: &Window, cx: &App, tick: bool) -> bool {
        match self.try_present_wave(window, cx, tick) {
            Ok(()) => {
                #[cfg(test)]
                if tick {
                    self.bench_updates += 1;
                }
                true
            }
            Err(error) => {
                eprintln!("XRB underlay unavailable, using software: {error:#}");
                self.native_wave = None;
                self.native_failed = true;
                false
            }
        }
    }

    #[cfg(windows)]
    fn try_present_wave(&mut self, window: &Window, cx: &App, tick: bool) -> Result<()> {
        let viewport = window.viewport_size();
        let logical = (f32::from(viewport.width), f32::from(viewport.height));
        let pixels = |v: f32| (v * window.scale_factor()).round().max(1.) as u32;
        let size = (pixels(logical.0), pixels(logical.1));
        let main = self.main.read(cx);
        let look = main.settings.xrb;
        let reset = self
            .native_wave
            .as_ref()
            .is_none_or(|l| !l.current() || l.size != size);
        let changed = reset
            || self.native_look != Some(look)
            || self.xrb_native.since != Some(main.backdrop.since);
        if !tick && !changed {
            return Ok(());
        }
        if self.native_wave.as_ref().is_none_or(|l| !l.current()) {
            self.native_wave = None;
            self.native_wave = Some(xrb::native::Layer::new(window, size, look.style)?);
        }
        self.native_wave.as_mut().unwrap().resize(size, look.style)?;
        let now = Instant::now();
        let due = changed
            || self.xrb_native.t < 1.
            || self
                .xrb_native
                .last_bake
                .is_none_or(|at| now.duration_since(at) >= WASH_REBAKE);
        let bg = due.then(|| {
            let (gradient, layers, to, _) = self.xrb_native_step(cx);
            self.xrb_native.last_bake = Some(now);
            self.xrb_native.current = look.harmony.then_some(to);
            palette::xrb_backdrop_image(gradient, &layers, logical, backdrop_texels(logical), false)
        });
        self.native_look = Some(look);
        let mut wave = self.wave.lock().unwrap_or_else(|e| e.into_inner());
        self.native_wave
            .as_mut()
            .unwrap()
            .draw(&mut wave, self.wave_t, look, window.scale_factor(), bg)
    }

    #[cfg(windows)]
    fn sync_soloist_loopback(&mut self, cx: &App) {
        let main = self.main.read(cx);
        let soloist = main
            .remote
            .then(|| main.soloist.as_ref())
            .flatten()
            .and_then(|s| s.player().pid().map(|pid| (pid, s.player().volume_percent())));
        match soloist {
            Some((pid, pct)) if main.visualizer_open() => {
                if self.soloist_loopback.as_ref().is_none_or(|(p, _)| *p != pid) {
                    let tap = main.tap.clone();
                    self.soloist_loopback = Some((
                        pid,
                        crate::audio_tap::loopback::Loopback::start(
                            pid,
                            tap,
                            pct,
                            main.settings.volume,
                        ),
                    ));
                } else if let Some((_, lb)) = &self.soloist_loopback {
                    lb.set_volume_percent(pct, main.settings.volume);
                }
            }
            _ => {
                self.soloist_loopback = None;
            }
        }
    }

    #[cfg(windows)]
    fn tick_particles(&mut self, window: &Window, cx: &App) {
        if self.native_particles.is_none() || self.particles_failed {
            return;
        }
        let _ = self.present_particles(window, cx, true);
    }

    #[cfg(windows)]
    fn present_particles(&mut self, window: &Window, cx: &App, tick: bool) -> bool {
        match self.try_present_particles(window, cx, tick) {
            Ok(()) => {
                #[cfg(test)]
                if tick {
                    self.bench_updates += 1;
                }
                true
            }
            Err(error) => {
                eprintln!("Particle underlay unavailable: {error:#}");
                self.native_particles = None;
                self.particles_failed = true;
                false
            }
        }
    }

    #[cfg(windows)]
    fn try_present_particles(&mut self, window: &Window, cx: &App, tick: bool) -> Result<()> {
        self.sync_soloist_loopback(cx);
        let main = self.main.read(cx);
        let bounds = main.visualizer_bounds.get();
        let logical = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        if logical.0 < 8. || logical.1 < 8. {
            return Ok(());
        }
        let scale_factor = window.scale_factor();
        let pixels = |v: f32| (v * scale_factor).round().max(1.) as u32;
        let origin = (
            (f32::from(bounds.origin.x) * scale_factor).round() as i32,
            (f32::from(bounds.origin.y) * scale_factor).round() as i32,
        );
        let size = (pixels(logical.0), pixels(logical.1));

        let reset = self
            .native_particles
            .as_ref()
            .is_none_or(|l| !l.current());
        if !tick && !reset {
            if let Some(layer) = self.native_particles.as_mut() {
                layer.resize(size, origin)?;
            }
            return Ok(());
        }
        if reset {
            self.native_particles = None;
            self.native_particles = Some(crate::particles::native::Layer::new(window, size)?);
        }
        self.native_particles.as_mut().unwrap().resize(size, origin)?;

        let look = main.settings.particles;
        let accent = gpui::Hsla::from(main.backdrop.to.accent);
        let (hue, sat) = if look.album_hue {
            match main.settings.theme {
                Theme::Aero => (
                    aero::Paint::new(main.settings.aero, (accent.s > 0.1).then_some(accent.h)).back,
                    1.0,
                ),
                Theme::Xrb => {
                    let c = xrb::own(main.settings.xrb).unwrap_or(accent);
                    (c.h, (c.s / 0.5).min(1.0))
                }
                Theme::Album | Theme::Stereo98 => (accent.h, (accent.s / 0.5).min(1.0)),
            }
        } else {
            (look.hue, 1.0)
        };
        let light_mode = main.settings.theme == Theme::Album
            && main.settings.default_look.tone == DefaultTone::Light;
        let tap = Some(&main.tap);
        let moving = !look.pause_unfocused || window.is_window_active();
        let uniforms = main.particles.borrow_mut().step(
            look,
            (hue, sat),
            light_mode,
            tap,
            moving,
            logical,
            scale_factor,
        );
        self.native_particles.as_mut().unwrap().render(&uniforms)
    }

    /// Moves the XRB wave on by the time since it last moved, at `speed` (0 holds it).
    fn advance_wave(&mut self, speed: f32) {
        let now = Instant::now();
        self.wave_t += (now - self.wave_last).as_secs_f32() * speed;
        self.wave_last = now;
    }

    /// Moves the wave on and draws its next frame on a background thread, unless one is
    /// already being drawn. The finished frame redraws the backdrop.
    fn draw_wave(&mut self, speed: f32, window: &mut Window, cx: &mut Context<Self>) {
        if self.drawing {
            return;
        }
        self.advance_wave(speed);
        self.drawing = true;
        let (device, viewport) = (window.scale_factor(), window.viewport_size());
        let size = (
            (f32::from(viewport.width) * device).ceil() as usize,
            (f32::from(viewport.height) * device).ceil() as usize,
        );
        let (wave, t, look) = (
            self.wave.clone(),
            self.wave_t,
            self.main.read(cx).settings.xrb,
        );
        cx.spawn_in(window, async move |this, cx| {
            let frame = cx
                .background_executor()
                .spawn(async move {
                    xrb::draw_frame(
                        &mut wave.lock().unwrap_or_else(|e| e.into_inner()),
                        t,
                        look,
                        size,
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                this.drawing = false;
                if let Some(frame) = frame {
                    this.shown.borrow_mut().put(frame);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Moves the Default backdrop layer on and says how long until its next step.
    /// While the window is visible the drift keeps its full cadence, focused or not; when
    /// the window is hidden or covered the layer isn't redrawn and its timer backs off.
    #[cfg(target_os = "macos")]
    fn step_underlay(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Duration {
        if !self.backdrop_external || self.main.read(cx).settings.theme != Theme::Album {
            return TICK;
        }
        if !window.is_visible() {
            return Duration::from_secs(1);
        }
        // Outside GPUI's paint phase, so this asks for the scene without requesting an
        // animation frame (the UI's own redraws, while an album fades, do that).
        let (scene, blending) = self.main.update(cx, |main, cx| main.backdrop_state(cx));
        // No album: the backdrop is a single flat colour, which the UI's own renders
        // already put on the layer; there is nothing to drift.
        if palette::is_neutral(&scene) && !blending {
            return TICK;
        }
        self.paint_underlay(&scene);
        ALBUM_FRAME_MAC
    }

    /// Bakes `scene` into the Album backdrop layer below GPUI's view.
    #[cfg(target_os = "macos")]
    fn paint_underlay(&mut self, scene: &Scene) {
        let Some(layer) = self.backdrop_layer.as_mut() else {
            return;
        };
        let (w, h) = layer.size();
        if w < 1. || h < 1. {
            return;
        }
        let image = if palette::is_neutral(scene) {
            // One texel stretched over the window is the flat base colour.
            let c = scene.base;
            let q = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
            Arc::new(image::RgbaImage::from_pixel(
                1,
                1,
                image::Rgba([q(c.b), q(c.g), q(c.r), 255]),
            ))
        } else {
            Arc::new(palette::backdrop_image(
                scene,
                xrb::gradient(scene.accent),
                palette::presence(scene),
                (w, h),
                backdrop_texels((w, h)),
                0,
            ))
        };
        if let Err(e) = layer.put(image) {
            eprintln!("album backdrop: {e:#}");
        }
    }

    /// Moves the native XRB colour fade on: the gradient to show, the washes over it
    /// (`(scene, opacity)` layers, old frozen ones first), the drifted current scene, and
    /// how far through the fade it is. Mirrors [`Self::xrb_fade`] for the baked layer.
    #[cfg(any(windows, target_os = "macos"))]
    fn xrb_native_step(&mut self, cx: &App) -> ((Rgba, Rgba), Vec<(Scene, f32)>, Scene, f32) {
        let look = self.main.read(cx).settings.xrb;
        let (backdrop, elapsed) = {
            let main = self.main.read(cx);
            (&main.backdrop, main.started.elapsed().as_secs_f32())
        };
        let backdrop_since = backdrop.since;
        let backdrop_to = backdrop.to;
        let fade = &mut self.xrb_native;
        if fade.since != Some(backdrop_since) {
            fade.since = Some(backdrop_since);
            fade.from = fade.shown;
            let shown = 1. - fade.t;
            for layer in &mut fade.washes {
                layer.1 *= shown;
            }
            if let Some(scene) = fade.current {
                fade.washes.push((scene, fade.t));
            }
            fade.washes.retain(|(_, opacity)| *opacity >= 0.01);
        }
        let t = ease_in_out(
            ((Instant::now() - backdrop_since).as_secs_f32() / XRB_FADE.as_secs_f32()).min(1.),
        );
        fade.t = t;
        let scene = match xrb::own(look) {
            Some(own) => palette::scene(own, 7),
            None => backdrop_to,
        };
        let to = palette::drift(&scene, elapsed);
        let target = xrb::backdrop(look, to.accent);
        let from = fade.from.unwrap_or(target);
        let lerp = |a: Rgba, b: Rgba| Rgba {
            r: a.r + (b.r - a.r) * t,
            g: a.g + (b.g - a.g) * t,
            b: a.b + (b.b - a.b) * t,
            a: 1.,
        };
        let shown = (lerp(from.0, target.0), lerp(from.1, target.1));
        fade.shown = Some(shown);
        if t >= 1. {
            fade.washes.clear();
        }
        let layers = if look.harmony {
            fade.washes
                .iter()
                .map(|(scene, opacity)| (*scene, opacity * (1. - t)))
                .chain(std::iter::once((to, t)))
                .collect()
        } else {
            Vec::new()
        };
        (shown, layers, to, t)
    }

    /// Bakes the XRB gradient and washes into the Metal layer. Bakes each frame
    /// during a colour fade; otherwise at the washes' 10 fps, or at once when forced or the
    /// window has resized.
    #[cfg(target_os = "macos")]
    fn paint_xrb_bg(&mut self, force: bool, cx: &App) {
        if !self.xrb_external || self.xrb_layer.is_none() {
            return;
        }
        let look_harmony = self.main.read(cx).settings.xrb.harmony;
        let (gradient, layers, to, t) = self.xrb_native_step(cx);
        let (w, h) = {
            let Some(layer) = self.xrb_layer.as_ref() else {
                return;
            };
            layer.size()
        };
        if w < 1. || h < 1. {
            return;
        }
        let now = Instant::now();
        let size = backdrop_texels((w, h));
        let native = &self.xrb_native;
        // Without harmony, the only moving backdrop input is the monthly daylight
        // gradient. Once the fade settles, avoid rebuilding the same 100x64 image and
        // recreating its GPU texture on every washes tick.
        if !force
            && !look_harmony
            && t >= 1.
            && native.last_size == Some(size)
            && native.last_gradient == Some(gradient)
            && native.last_harmony == Some(false)
        {
            return;
        }
        let due = force
            || native.last_bake.is_none()
            || native.last_size != Some(size)
            || native.last_harmony != Some(look_harmony)
            || t < 1.
            || native
                .last_bake
                .is_some_and(|at| now.saturating_duration_since(at) >= WASH_REBAKE);
        if !due {
            return;
        }
        let image = palette::xrb_backdrop_image(gradient, &layers, (w, h), size, false);
        let Some(layer) = self.xrb_layer.as_mut() else {
            return;
        };
        if let Err(e) = layer.set_backdrop(&image) {
            eprintln!("XRB backdrop: {e:#}");
            return;
        }
        let native = &mut self.xrb_native;
        native.last_bake = Some(now);
        native.last_size = Some(size);
        native.last_gradient = Some(gradient);
        native.last_harmony = Some(look_harmony);
        native.current = look_harmony.then_some(to);
    }

    /// Draws the XRB wave's current moment on its own Metal layer over the backdrop.
    #[cfg(target_os = "macos")]
    fn draw_xrb_layer(&mut self, window: &mut Window, cx: &mut Context<Self>, force_bg: bool) {
        if !self.xrb_external || self.xrb_layer.is_none() {
            return;
        }
        self.paint_xrb_bg(force_bg, cx);
        let look = self.main.read(cx).settings.xrb;
        let t = self.wave_t;
        let viewport = window.viewport_size();
        let (w, h) = (f32::from(viewport.width), f32::from(viewport.height));
        if w < 1. || h < 1. {
            return;
        }
        let device = window.scale_factor();
        let sparkle_vertices = xrb::sparkle_vertices(t, look, w, h);
        let mut wave = self.wave.lock().unwrap_or_else(|e| e.into_inner());
        let params = xrb::prepare_frame(&mut wave, t, look);
        let heights = xrb::heights(&wave);
        if let Some(layer) = self.xrb_layer.as_mut() {
            layer.render(&params, heights, &sparkle_vertices, (w, h), device);
        }
        self.xrb_wave_key = Some(((w.round() as u32, h.round() as u32), look, t.to_bits()));
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, windows))]
        {
            self.bench_frames += 1;
        }
        let scene = self
            .main
            .update(cx, |main, cx| main.backdrop_scene(window, cx));
        let (theme, xrb, look, aero_look, pause) = {
            let settings = &self.main.read(cx).settings;
            let is_stereo98 = settings.theme == Theme::Stereo98;
            let is_light = is_stereo98
                || (settings.theme == Theme::Album
                    && settings.default_look.tone == DefaultTone::Light);
            STEREO98.store(is_stereo98, Ordering::Relaxed);
            LIGHT.store(is_light, Ordering::Relaxed);
            icons::LIGHT_ICONS.store(is_light, Ordering::Relaxed);
            (
                settings.theme,
                settings.theme == Theme::Xrb,
                settings.xrb,
                (settings.theme == Theme::Aero).then_some(settings.aero),
                settings.pause_unfocused,
            )
        };
        // On macOS the Default backdrop lives on its own layer beneath GPUI's view.
        // The window turns transparent for it, GPUI draws only the translucent UI over it,
        // and the layer's contents are kept current here (on every UI frame, e.g. while an
        // album fades) and by its own 10 fps timer (`step_underlay`).
        #[cfg(target_os = "macos")]
        let album_external = theme == Theme::Album && self.backdrop_layer.is_some();
        #[cfg(not(target_os = "macos"))]
        let album_external = false;
        #[cfg(target_os = "macos")]
        let xrb_external = theme == Theme::Xrb && self.xrb_layer.is_some();
        // Both soap (retained visuals) and glass (single instanced underlay pass) run on
        // DirectComposition layers at either rate, avoiding GPUI UI redraws.
        #[cfg(windows)]
        let (aero_external, aero_over) = {
            let main = self.main.read(cx);
            let on = !self.aero_failed.get()
                && self.aero.borrow().pixels.is_some()
                && aero_look.is_some_and(|look| look.bubbles);
            if !on {
                *self.aero_layers.borrow_mut() = None;
            }
            let menu = main.source_menu_open
                || main.playlist_menu.is_some()
                || main.settings_pane.as_ref().is_some_and(|p| p.font_menu);
            self.aero_external = on;
            self.aero_over = on && !menu;
            (on, on && !menu)
        };
        let back = self.aero_paint(cx).back;
        if aero_look.is_some() {
            self.draw_wallpaper(window, cx);
        }
        let (under, over) = if aero_look.is_some() {
            self.aero.borrow_mut().frame(window)
        } else {
            (None, None)
        };
        #[cfg(target_os = "macos")]
        let films = self.films.clone();
        #[cfg(target_os = "macos")]
        let (aero_external, aero_over) = {
            let main = self.main.read(cx);
            let menu = main.source_menu_open
                || main.playlist_menu.is_some()
                || main.settings_pane.as_ref().is_some_and(|p| p.font_menu);
            let wall = self.aero.borrow();
            // GPUI handles wallpaper transitions and menus so their stacking stays intact.
            let on = aero_look.is_some_and(|l| l.bubbles && !l.glass)
                && !menu
                && !wall.fading()
                && match (&films, self.backdrop_layer.as_mut(), &wall.pixels) {
                    (Some(films), Some(layer), Some(image)) => {
                        films.borrow_mut().show(layer, image.clone())
                    }
                    _ => false,
                };
            if self.aero_external
                && !on
                && let Some(films) = &films
            {
                films.borrow_mut().clear();
            }
            self.aero_external = on;
            (on, on)
        };
        #[cfg(not(any(windows, target_os = "macos")))]
        let (aero_external, aero_over) = (false, false);
        #[cfg(windows)]
        let xrb_external = {
            let use_layer =
                theme == Theme::Xrb && !self.native_failed && self.present_wave(window, cx, false);
            if !use_layer {
                self.native_wave = None;
            }
            let viz_open = {
                let main = self.main.read(cx);
                let b = main.visualizer_bounds.get();
                main.visualizer_open() && f32::from(b.size.width) >= 8. && f32::from(b.size.height) >= 8.
            };
            let use_particles = viz_open
                && !self.particles_failed
                && self.present_particles(window, cx, false);
            if !use_particles {
                self.native_particles = None;
                self.soloist_loopback = None;
            }
            let external = use_layer || aero_external;
            if external != self.backdrop_external {
                self.backdrop_external = external;
                window.set_background_appearance(if external {
                    gpui::WindowBackgroundAppearance::Transparent
                } else {
                    gpui::WindowBackgroundAppearance::Opaque
                });
            }
            use_layer
        };
        #[cfg(not(any(windows, target_os = "macos")))]
        let xrb_external = false;
        let underlay_external = album_external || xrb_external || aero_external;
        #[cfg(target_os = "macos")]
        {
            let was_xrb = self.xrb_external;
            if album_external {
                self.paint_underlay(&scene);
            }
            self.xrb_external = xrb_external;
            if underlay_external != self.backdrop_external {
                self.backdrop_external = underlay_external;
                window.set_background_appearance(if underlay_external {
                    WindowBackgroundAppearance::Transparent
                } else {
                    WindowBackgroundAppearance::Opaque
                });
            }
            if let Some(layer) = self.backdrop_layer.as_mut() {
                layer.set_shown(album_external || aero_external);
            }
            if let Some(layer) = self.xrb_layer.as_mut() {
                layer.set_shown(xrb_external);
            }
            if xrb_external {
                let viewport = window.viewport_size();
                let (w, h) = (f32::from(viewport.width), f32::from(viewport.height));
                let key = (
                    (w.round() as u32, h.round() as u32),
                    look,
                    self.wave_t.to_bits(),
                );
                if !was_xrb || self.xrb_wave_key != Some(key) {
                    self.draw_xrb_layer(window, cx, true);
                } else {
                    self.paint_xrb_bg(false, cx);
                }
            }
        }
        let bubbles = self.bubbles.clone();
        let over_covers = bubbles.clone();
        let over_pane = bubbles.clone();
        // The wallpaper's pixels, for the glass over covers to see what's round them.
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let wall_pixels = self.aero.borrow().pixels.clone();
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let wall_fade = self.aero.borrow().fade();
        let cover_lenses = self.cover_lenses.clone();
        let bend_covers = aero_look.is_some_and(|l| l.glass && l.bend_covers);
        let lenses = self.lenses.clone();
        // LiquidGlass bubbles, when they're on and its renderer is working.
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let glass =
            aero_look.is_some_and(|l| l.glass) && matches!(*self.liquid.borrow(), Some(Ok(_)));
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let liquid = self.liquid.clone();
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        let glass = aero_look.is_some_and(|l| l.glass);
        // At the display's rate, each frame shown starts drawing the next.
        if xrb && !xrb_external && look.full_rate && wave_moving(pause, window) {
            self.draw_wave(xrb::pace(look), window, cx);
        }
        // Likewise the bubbles: each frame moves them on and asks for the next.
        if (!cfg!(any(windows, target_os = "macos")) || window.is_visible())
            && !aero_external
            && aero_look.is_some_and(|l| l.bubbles && l.full_rate)
            && (!pause || window.is_window_active())
        {
            self.step_bubbles(aero_look.is_some_and(|l| l.glass), window);
            window.request_animation_frame();
        }
        let xrb_fade = (xrb && !xrb_external).then(|| self.xrb_fade(window, cx));
        let xrb_gradient = xrb_fade.as_ref().map(|fade| fade.0);
        let (shown, washes) = (self.shown.clone(), self.washes.clone());
        let xrb_washes = washes.clone();
        let main = self.main.read(cx);
        let font = active_font(&main.settings);
        let blending = main.backdrop.since.elapsed() < Backdrop::BLEND;
        #[cfg(windows)]
        let aero_parts = self.aero_parts(aero_look.is_some_and(|l| !l.glass));
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .when(!underlay_external, |d| {
                d.bg(rgb(if light() { LIGHT_BG } else { BG }))
            })
            .text_color(text())
            .text_sm()
            .when(!font.is_empty(), |d| d.font_family(font))
            .when(!underlay_external, |d| {
                d.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            if stereo98() {
                                window.paint_quad(fill(bounds, rgb(0xc0c0c0)));
                            } else if aero_look.is_some() {
                                aero::paint(under.as_ref(), back, bounds, window);
                            } else if let Some((top, bottom)) = xrb_gradient {
                                window.paint_quad(fill(
                                    bounds,
                                    gpui::linear_gradient(
                                        180.,
                                        gpui::linear_color_stop(top, 0.),
                                        gpui::linear_color_stop(bottom, 1.),
                                    ),
                                ));
                            } else {
                                paint_album_backdrop(
                                    &scene,
                                    &mut washes.borrow_mut(),
                                    #[cfg(not(target_os = "macos"))]
                                    blending,
                                    #[cfg(target_os = "macos")]
                                    true,
                                    bounds,
                                    window,
                                );
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            })
            // The XRB's washes, the old fading out under the new fading in, then the wave.
            // The analogous washes, of the album's colour or the XRB's own (`xrb_fade`).
            .when_some(xrb_fade.filter(|_| look.harmony), |d, (_, old, to, t)| {
                d.children(old.into_iter().map(|(image, opacity)| {
                    div().absolute().inset_0().opacity(opacity).child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| paint_baked_washes(&image, bounds, window),
                        )
                        .size_full(),
                    )
                }))
                .child(
                    div().absolute().inset_0().opacity(t).child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                paint_washes_image(
                                    &to,
                                    &mut xrb_washes.borrow_mut(),
                                    false,
                                    bounds,
                                    window,
                                )
                            },
                        )
                        .size_full(),
                    ),
                )
            })
            .when(xrb && !xrb_external, |d| {
                d.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            xrb::paint(&mut shown.borrow_mut(), bounds, window)
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            })
            .when_some(over.filter(|_| !aero_external), |d, (image, opacity)| {
                d.child(
                    div().absolute().inset_0().opacity(opacity).child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                aero::paint(Some(&image), back, bounds, window)
                            },
                        )
                        .size_full(),
                    ),
                )
            })
            .when(
                aero_look.is_some_and(|l| l.bubbles) && !aero_external,
                |d| {
                    d.child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                let bubbles = bubbles.borrow();
                                #[cfg(target_os = "macos")]
                                if glass {
                                    // One layer: every bubble's glass shares one snapshot, and the
                                    // soap film (a later primitive kind) is drawn over the glass.
                                    window.paint_layer(|window| {
                                        aero::paint_glass(&bubbles, bounds.origin, window);
                                        aero::paint_bubbles(
                                            &bubbles,
                                            &[],
                                            1.,
                                            bounds.origin,
                                            window,
                                        );
                                    });
                                    return;
                                }
                                aero::paint_bubbles(
                                    &bubbles,
                                    &lenses.borrow(),
                                    1.,
                                    bounds.origin,
                                    window,
                                )
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
                },
            )
            // The title strip is drawn here rather than in the cached view: GPUI doesn't
            // replay a cached view's window control areas, so the drag strip and caption
            // buttons would vanish on every frame the backdrop alone redraws.
            .child(title_bar(window, aero_look.map(|_| back), self.main.clone(), cx))
            .child(
                AnyView::from(self.main.clone())
                    .cached(StyleRefinement::default().flex_1().w_full().min_h(px(0.))),
            )
            // The bubbles again, over the album covers only: drawn after the main view,
            // clipped to each cover, so they float over the art but under every bit of text,
            // each bending the cover under its rim. Those lenses are made fresh each frame.
            .when(aero_look.is_some_and(|l| l.bubbles) && !aero_over, |d| {
                d.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            let bubbles = over_covers.borrow();
                            #[cfg(target_os = "macos")]
                            if glass {
                                // All covers in one layer, so every cover's glass shares a single
                                // snapshot taken after the covers were drawn.
                                window.paint_layer(|window| {
                                    for cover in COVERS.with_borrow(Clone::clone) {
                                        let near: Vec<_> = bubbles
                                            .iter()
                                            .filter(|b| {
                                                let at = Bounds::new(
                                                    point(
                                                        bounds.origin.x + px(b.x - b.r),
                                                        bounds.origin.y + px(b.y - b.r),
                                                    ),
                                                    size(px(2. * b.r), px(2. * b.r)),
                                                );
                                                at.intersects(&cover.shown)
                                            })
                                            .copied()
                                            .collect();
                                        if near.is_empty() {
                                            continue;
                                        }
                                        for clip in cover.clips() {
                                            window.with_content_mask(
                                                Some(gpui::ContentMask { bounds: clip }),
                                                |window| {
                                                    // Glass per row of a circle would be far too many panes.
                                                    if bend_covers && !cover.round && !cover.drawn {
                                                        aero::paint_glass(&near, bounds.origin, window);
                                                    }
                                                    aero::paint_bubbles(
                                                        &near,
                                                        &[],
                                                        MAIN_SMOKE,
                                                        bounds.origin,
                                                        window,
                                                    );
                                                },
                                            );
                                        }
                                    }
                                });
                                return;
                            }
                            let scale = window.scale_factor();
                            // Each cover a bubble touches: the bubbles near it, and the cover's
                            // pixels as it's fitted (object-fit: cover) in the window's logical
                            // pixels, if they're to be bent.
                            let mut shown = Vec::new();
                            for cover in COVERS.with_borrow(Clone::clone) {
                                let near: Vec<_> = bubbles
                                    .iter()
                                    .filter(|b| {
                                        let at = Bounds::new(
                                            point(
                                                bounds.origin.x + px(b.x - b.r),
                                                bounds.origin.y + px(b.y - b.r),
                                            ),
                                            size(px(2. * b.r), px(2. * b.r)),
                                        );
                                        at.intersects(&cover.shown)
                                    })
                                    .copied()
                                    .collect();
                                if near.is_empty() {
                                    continue;
                                }
                                let fit = (bend_covers && !cover.drawn)
                                    .then(|| cover_pixels(&cover.image, cover.round))
                                    .flatten()
                                    .map(|pixels| {
                                        let (s, offset) = cover_transform(
                                            (pixels.width() as f32, pixels.height() as f32),
                                            cover.full,
                                            bounds.origin,
                                        );
                                        (pixels, s, offset)
                                    });
                                shown.push((cover, near, fit));
                            }
                            // LiquidGlass's: one panel per bubble touching a cover, which sees what's
                            // really round it (the wallpaper through the main area's smoke, every
                            // cover in reach over that), painted inside each cover it touches.
                            #[cfg(any(target_os = "windows", target_os = "linux"))]
                            if glass
                                && bend_covers
                                && let (Some(Ok(g)), Some(wall)) =
                                    (liquid.borrow_mut().as_mut(), wall_pixels.as_ref())
                            {
                                let (near, lenses, covers_touched) =
                                    glass_over_covers(g, &bubbles, wall, &wall_fade, bounds, scale);
                                for ((b, lens), touched) in
                                    near.iter().zip(&lenses).zip(&covers_touched)
                                {
                                    for (shown, drawn) in touched
                                        .iter()
                                        .flat_map(|c| c.clips().into_iter().map(|clip| (clip, c.drawn)))
                                    {
                                        window.with_content_mask(
                                            Some(gpui::ContentMask { bounds: shown }),
                                            |window| {
                                                aero::paint_bubbles(
                                                    std::slice::from_ref(b),
                                                    if drawn { &[] } else { std::slice::from_ref(lens) },
                                                    MAIN_SMOKE,
                                                    bounds.origin,
                                                    window,
                                                )
                                            },
                                        );
                                    }
                                }
                                let old = cover_lenses.replace(lenses);
                                drop_stale(old, &cover_lenses.borrow(), window);
                                return;
                            }
                            let glassed: Option<Vec<Vec<Option<aero::Lens>>>> = None;
                            let mut glassed = glassed.map(Vec::into_iter);
                            let mut fresh = Vec::new();
                            for (cover, near, fit) in &shown {
                                let lenses: Vec<_> = match glassed.as_mut() {
                                    Some(it) => it.next().unwrap_or_default(),
                                    None => fit
                                        .as_ref()
                                        .map(|(pixels, s, offset)| {
                                            let shown = cover.shown;
                                            let clip = [
                                                f32::from(shown.origin.x - bounds.origin.x),
                                                f32::from(shown.origin.y - bounds.origin.y),
                                                f32::from(
                                                    shown.origin.x - bounds.origin.x
                                                        + shown.size.width,
                                                ),
                                                f32::from(
                                                    shown.origin.y - bounds.origin.y
                                                        + shown.size.height,
                                                ),
                                            ];
                                            near.iter()
                                                .map(|b| {
                                                    aero::lens_image(
                                                        pixels, *s, *offset, b, scale, clip,
                                                    )
                                                })
                                                .collect()
                                        })
                                        .unwrap_or_default(),
                                };
                                for clip in cover.clips() {
                                    window.with_content_mask(
                                        Some(gpui::ContentMask { bounds: clip }),
                                        |window| {
                                            aero::paint_bubbles(
                                                near,
                                                &lenses,
                                                MAIN_SMOKE,
                                                bounds.origin,
                                                window,
                                            )
                                        },
                                    );
                                }
                                fresh.extend(lenses);
                            }
                            let old = cover_lenses.replace(fresh);
                            drop_stale(old, &cover_lenses.borrow(), window);
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            })
            // And over the settings pane, so they drift over its dark glass, not under it.
            .when(aero_look.is_some_and(|l| l.bubbles) && !aero_over, |d| {
                d.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            BUBBLE_PANES.with_borrow(|panes| {
                                for &pane in panes {
                                    window.with_content_mask(
                                        Some(gpui::ContentMask { bounds: pane }),
                                        |window| {
                                            aero::paint_bubbles(
                                                &over_pane.borrow(),
                                                &[],
                                                MAIN_SMOKE,
                                                bounds.origin,
                                                window,
                                            )
                                        },
                                    );
                                }
                            });
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            })
            // Aero's layers, presented once GPUI has laid out this frame's covers.
            .map(|d| {
                #[cfg(target_os = "macos")]
                if aero_external && let Some(films) = films {
                    let bubbles = self.bubbles.clone();
                    return d.child(
                        canvas(
                            |_, _, _| {},
                            move |_, _, window, _| {
                                let mut films = films.borrow_mut();
                                COVERS.with_borrow(|covers| {
                                    BUBBLE_PANES.with_borrow(|panes| {
                                        films.set_clips(
                                            covers
                                                .iter()
                                                .flat_map(ShownCover::clips)
                                                .chain(panes.iter().copied()),
                                        );
                                    });
                                });
                                films.update(&bubbles.borrow(), window.scale_factor(), MAIN_SMOKE);
                            },
                        )
                        .absolute()
                        .inset_0(),
                    );
                }
                #[cfg(windows)]
                if aero_external {
                    return d.child(
                        canvas(
                            |_, _, _| {},
                            move |_, _, window, _| {
                                aero_parts.present(aero_over, window);
                            },
                        )
                        .absolute()
                        .inset_0(),
                    );
                }
                d
            })
    }
}

const TITLE_H: f32 = 32.;

/// The window's own title strip, part of the UI rather than Windows' grey bar. GPUI tells
/// Windows which parts are the drag area and the caption buttons, so dragging, snapping,
/// double-click to maximise and the buttons themselves all behave natively.
fn title_bar(_window: &Window, aero_hue: Option<f32>, main: Entity<Main>, cx: &App) -> impl IntoElement {
    let main_ref = main.read(cx);
    let settings = &main_ref.settings;
    let is_s98 = settings.theme == Theme::Stereo98;
    let pal = is_s98.then(|| main_ref.stereo_palette());
    let win_title = if is_s98 {
        match main_ref.queue.current() {
            Some(song) => format!("LARPlayer - {} - {}", song.artist, song.title),
            None => "LARPlayer".to_string(),
        }
    } else {
        "LARPlayer".to_string()
    };
    let expanded = settings.sidebar == SidebarMode::Full;
    let toggle = if expanded { icons::Nav::Collapse } else { icons::Nav::Expand };
    let bar = div()
        .h(px(TITLE_H))
        .flex_none()
        .when_some(pal, |d, p| {
            d.bg(gpui::linear_gradient(
                90.,
                gpui::linear_color_stop(p.title_left, 0.),
                gpui::linear_color_stop(p.title_right, 1.),
            ))
            .px_1()
        })
        // Under Aero, the main area's smoke carries on up through the title strip.
        .when(aero_hue.is_some(), |d| d.bg(gpui::hsla(0., 0., 0., 1. - MAIN_SMOKE)))
        .flex()
        .items_center()
        // The sidebar's toggle, beside where macOS draws its traffic lights. Outside the
        // drag area, which would swallow its clicks. Stereo 98 places it inside the sidebar
        // rail instead to keep the Win98 titlebar clean.
        .when(!is_s98, |d| {
            d.child(
                div()
                    .id("sidebar-toggle")
                    .relative()
                    .ml(px(if cfg!(target_os = "macos") { 76. } else { 6. }))
                    .w(px(32.))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .hover(|s| s.bg(glass()).text_color(text()))
                    .text_color(dim())
                    .cursor_pointer()
                    .child(navigation::plain_icon(toggle, settings.theme, 17.))
                    .tooltip(navigation::tip(if expanded { "Collapse sidebar" } else { "Expand sidebar" }))
                    .on_click(move |_, _, cx| main.update(cx, |main, cx| main.toggle_sidebar(cx))),
            )
        })
        // Only the strip itself drags. A Drag area that contains the caption buttons would
        // swallow their clicks: GPUI reports the first (outer) control area it finds.
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .h_full()
                .flex()
                .items_center()
                .gap(px(6.))
                .pl(px(if is_s98 && !cfg!(target_os = "macos") { 4. } else { 6. }))
                .when(is_s98 && cfg!(target_os = "macos"), |d| d.pl(px(76.)))
                .window_control_area(WindowControlArea::Drag)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_xs()
                        .when(is_s98, |d| d.font_weight(FontWeight::BOLD).text_color(rgb(0xffffff)))
                        .when(!is_s98, |d| d.text_color(dim()))
                        .child(win_title),
                ),
        );
    #[cfg(windows)]
    let bar = {
        use icons::caption::{Button, Style};
        let style = Style::from_settings(settings, aero_hue);
        let middle = if _window.is_maximized() { Button::Restore } else { Button::Maximize };
        bar.child(
            div()
                .flex()
                .items_center()
                .h_full()
                .when(is_s98, |d| d.gap(px(2.)).pr(px(2.)))
                .child(caption_button(Button::Minimize, style))
                .child(caption_button(middle, style))
                .child(caption_button(Button::Close, style)),
        )
    };
    bar
}

/// The glass ends above the bottom of the hitbox. Windows owns the full button,
/// including the Max area used for snap layouts and restoring a maximized window.
#[cfg(windows)]
fn caption_button(button: icons::caption::Button, style: icons::caption::Style) -> impl IntoElement {
    use icons::caption::Button;
    let area = match button {
        Button::Minimize => WindowControlArea::Min,
        Button::Maximize | Button::Restore => WindowControlArea::Max,
        Button::Close => WindowControlArea::Close,
    };
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
        move |bounds, hitbox, window, _| {
            window.insert_window_control_hitbox(area, hitbox.id);
            let hovered = hitbox.is_hovered(window);
            let view = window.current_view();
            window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                if phase == gpui::DispatchPhase::Capture && hitbox.is_hovered(window) != hovered {
                    cx.notify(view);
                }
            });
            let scale = window.scale_factor();
            let width = (f32::from(bounds.size.width) * scale).round() as u32;
            let height = (f32::from(bounds.size.height) * scale).round() as u32;
            icons::paint(bounds, style.image(button, hovered, width, height), window);
        },
    )
    .w(px(style.width(button)))
    .h_full()
    .flex_none()
}

/// One of Stereo 98's extra pixel-art UI icons (tabs, speaker).
fn stereo_icon(kind: icons::StereoIcon, side: f32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let pixels = (side * window.scale_factor()).round().max(1.) as u32;
            icons::paint(bounds, kind.image(pixels), window);
        },
    )
    .size(px(side))
    .flex_none()
}

/// Registers a font file with GPUI; returns the families it added (none if already installed).
fn add_font_file(path: &Path, cx: &App) -> Result<Vec<String>> {
    let before: HashSet<String> = cx.text_system().all_font_names().into_iter().collect();
    cx.text_system()
        .add_fonts(vec![std::fs::read(path)?.into()])?;
    Ok(cx
        .text_system()
        .all_font_names()
        .into_iter()
        .filter(|n| !before.contains(n))
        .collect())
}

fn selected_button(d: Stateful<Div>, accent: Rgba) -> Stateful<Div> {
    if stereo98() {
        d.relative()
            .bg(rgb(stereo98::LIGHT))
            .text_color(rgb(stereo98::INK))
            .child(stereo98::bevel_overlay(true))
            .child(stereo98::focus_rect_inset(3.))
    } else {
        d.bg(glass_hover()).text_color(accent)
    }
}

fn button(
    id: &'static str,
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let button = div().id(id).px_3().py_1().cursor_pointer();
    if stereo98() {
        return button
            .relative()
            .bg(rgb(stereo98::FACE))
            .text_color(rgb(stereo98::INK))
            .hover(|s| s.bg(rgb(stereo98::FACE_HOVER)))
            .child(stereo98::bevel_overlay(false))
            .child(label)
            .on_click(on_click);
    }
    if !aero() {
        return button
            .rounded_md()
            .bg(glass())
            .hover(|s| s.bg(glass_hover()))
            .child(label)
            .on_click(on_click);
    }
    // A glossy button in Frutiger Aero styling: a smoky glass body subtly tinted to the
    // wallpaper/album hue, with a bright specular shine over its top half and a tinted glow
    // on hover.
    let top_idle = aero_tint(0.24, 0.20, 0.72);
    let bot_idle = aero_tint(0.26, 0.08, 0.80);
    let top_hover = aero_tint(0.54, 0.42, 0.78);
    let bot_hover = aero_tint(0.58, 0.22, 0.84);
    let border_hover = aero_tint(0.55, 0.86, 0.70);
    let top_active = aero_tint(0.58, 0.18, 0.86);
    let bot_active = aero_tint(0.54, 0.38, 0.82);
    button
        .relative()
        .rounded(px(4.))
        .border_1()
        .border_color(rgba(0xffffff59))
        .bg(gpui::linear_gradient(
            180.,
            gpui::linear_color_stop(top_idle, 0.),
            gpui::linear_color_stop(bot_idle, 1.),
        ))
        .hover(move |s| {
            s.bg(gpui::linear_gradient(
                180.,
                gpui::linear_color_stop(top_hover, 0.),
                gpui::linear_color_stop(bot_hover, 1.),
            ))
            .border_color(border_hover)
        })
        .active(move |s| {
            s.bg(gpui::linear_gradient(
                180.,
                gpui::linear_color_stop(top_active, 0.),
                gpui::linear_color_stop(bot_active, 1.),
            ))
        })
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(relative(0.5))
                .rounded_t(px(3.))
                .bg(gpui::linear_gradient(
                    180.,
                    stop(0xffffff52, 0.),
                    stop(0xffffff1a, 1.),
                )),
        )
        .child(mark_bubble_pane())
        .child(div().relative().child(label))
        .on_click(on_click)
}

fn filter_pill(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    on: bool,
    accent: Rgba,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let pill = div()
        .id(id)
        .px(px(10.))
        .py(px(3.))
        .text_xs()
        .cursor_pointer();
    if stereo98() {
        return pill
            .relative()
            .bg(rgb(if on { stereo98::LIGHT } else { stereo98::FACE }))
            .text_color(rgb(stereo98::INK))
            .hover(|s| s.bg(rgb(stereo98::FACE_HOVER)))
            .child(stereo98::bevel_overlay(on))
            .when(on, |d| d.child(stereo98::focus_rect_inset(3.)))
            .child(label)
            .on_click(on_click);
    }
    if !aero() {
        return pill
            .rounded_md()
            .border_1()
            .border_color(if on {
                accent_wash(accent, 0.34)
            } else {
                rgba(0xffffff14)
            })
            .bg(if on { accent_wash(accent, 0.16) } else { glass() })
            .text_color(if on { accent } else { dim() })
            .hover(move |s| {
                s.bg(if on {
                    accent_wash(accent, 0.22)
                } else {
                    accent_wash(accent, 0.10)
                })
                .border_color(accent_wash(accent, 0.38))
                .text_color(if on { accent } else { text() })
            })
            .child(label)
            .on_click(on_click);
    }
    // Frutiger Aero glossy filter pill: subtly tinted to the live Aero hue when active,
    // smoky glass with a faint hue echo when inactive.
    let (top_bg, bot_bg, border, fg, shine_top, shine_bot) = if on {
        (
            aero_tint(0.52, 0.42, 0.78),
            aero_tint(0.58, 0.22, 0.84),
            aero_tint(0.55, 0.86, 0.70),
            rgba(0xffffffff),
            0xffffff59,
            0xffffff1f,
        )
    } else {
        (
            aero_tint(0.22, 0.20, 0.62),
            aero_tint(0.24, 0.08, 0.72),
            rgba(0xffffff40),
            rgba(0xd6e2eacc),
            0xffffff33,
            0xffffff0d,
        )
    };
    let hover_top = if on {
        aero_tint(0.58, 0.48, 0.84)
    } else {
        aero_tint(0.48, 0.38, 0.70)
    };
    let hover_bot = if on {
        aero_tint(0.62, 0.26, 0.88)
    } else {
        aero_tint(0.52, 0.20, 0.78)
    };
    let hover_border = aero_tint(0.55, 0.88, 0.76);
    let act_top = aero_tint(0.58, 0.18, 0.86);
    let act_bot = aero_tint(0.54, 0.38, 0.82);
    pill.relative()
        .rounded(px(4.))
        .border_1()
        .border_color(border)
        .text_color(fg)
        .bg(gpui::linear_gradient(
            180.,
            gpui::linear_color_stop(top_bg, 0.),
            gpui::linear_color_stop(bot_bg, 1.),
        ))
        .hover(move |s| {
            s.bg(gpui::linear_gradient(
                180.,
                gpui::linear_color_stop(hover_top, 0.),
                gpui::linear_color_stop(hover_bot, 1.),
            ))
            .border_color(hover_border)
            .text_color(rgb(0xffffff))
        })
        .active(move |s| {
            s.bg(gpui::linear_gradient(
                180.,
                gpui::linear_color_stop(act_top, 0.),
                gpui::linear_color_stop(act_bot, 1.),
            ))
        })
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(relative(0.5))
                .rounded_t(px(3.))
                .bg(gpui::linear_gradient(
                    180.,
                    stop(shine_top, 0.),
                    stop(shine_bot, 1.),
                )),
        )
        .child(mark_bubble_pane())
        .child(div().relative().child(label))
        .on_click(on_click)
}

/// How the Aero player controls are laid out. Each Aero style picks one, so a new style
/// (or a variant of one) can pick another without touching the rest.
#[derive(Clone, Copy, PartialEq)]
enum AeroControls {
    /// A big glossy orb for play/pause on a glass capsule that holds
    /// previous and next, and a volume slider with a glossy knob.
    Capsule,
    /// Three separate glass balls, the middle one the orb, and the volume level in a
    /// glass pill. No style picks it yet; kept for variants.
    #[allow(dead_code)]
    Balls,
}

fn aero_controls(style: AeroStyle) -> AeroControls {
    match style {
        AeroStyle::Aurora | AeroStyle::Skyline => AeroControls::Capsule,
    }
}

/// A round glass button's shine: a true ellipse `w` by `h` of the button, `top` down from
/// its top, white at `alpha` fading out downwards. An ellipse rather than a rounded box, so
/// it follows the button's curve instead of standing flat against its top.
fn gloss(w: f32, h: f32, top: f32, alpha: f32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |b, _, window, _| {
            let scale = window.scale_factor();
            let size = (
                (f32::from(b.size.width) * scale).round() as u32,
                (f32::from(b.size.height) * scale).round() as u32,
            );
            let image = icons::gloss(size, w, h, top, alpha);
            icons::paint(b, image, window);
        },
    )
    .absolute()
    .inset_0()
}

/// Aero's dark smoky glass, subtly tinted to the wallpaper/album hue, for the capsule,
/// 7's small buttons and the volume pill.
fn dark_glass() -> gpui::Background {
    gpui::linear_gradient(
        180.,
        gpui::linear_color_stop(aero_tint(0.24, 0.28, 0.90), 0.),
        gpui::linear_color_stop(aero_tint(0.28, 0.08, 0.95), 1.),
    )
}

fn drop_shadow(y: f32, blur: f32, alpha: f32) -> gpui::BoxShadow {
    gpui::BoxShadow {
        color: gpui::hsla(0., 0., 0., alpha),
        offset: point(px(0.), px(y)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset: false,
    }
}

/// The shine over the capsule's top, end to end and rounded with it: `height` of it,
/// from white at `alpha` fading out.
fn sheen(height: f32, alpha: u32) -> Div {
    div()
        .absolute()
        .top(px(1.))
        .left(px(2.))
        .right(px(2.))
        .h(relative(height))
        .rounded_t(px(16.))
        .bg(gpui::linear_gradient(
            180.,
            stop(0xffffff00 | alpha, 0.),
            stop(0xffffff0a, 1.),
        ))
}

/// Aero's glossy play orb: subtly tinted to the wallpaper/album hue, deep at the rim
/// lightening toward the bottom, with a bright shine over the top and a drop shadow under it.
fn orb(id: &'static str, side: f32, face: Glyph) -> Stateful<Div> {
    let border = aero_tint(0.50, 0.88, 0.80);
    let top_idle = aero_tint(0.62, 0.28, 1.0);
    let bot_idle = aero_tint(0.68, 0.54, 1.0);
    let top_hover = aero_tint(0.66, 0.34, 1.0);
    let bot_hover = aero_tint(0.74, 0.64, 1.0);
    let top_active = aero_tint(0.64, 0.18, 1.0);
    let bot_active = aero_tint(0.64, 0.44, 1.0);
    div()
        .id(id)
        .size(px(side))
        .flex_none()
        .relative()
        .rounded_full()
        .cursor_pointer()
        .border_1()
        .border_color(border)
        .bg(gpui::linear_gradient(
            180.,
            gpui::linear_color_stop(top_idle, 0.),
            gpui::linear_color_stop(bot_idle, 1.),
        ))
        .shadow(vec![drop_shadow(2., 5., 0.55)])
        .hover(move |s| {
            s.bg(gpui::linear_gradient(
                180.,
                gpui::linear_color_stop(top_hover, 0.),
                gpui::linear_color_stop(bot_hover, 1.),
            ))
        })
        .active(move |s| {
            s.bg(gpui::linear_gradient(
                180.,
                gpui::linear_color_stop(top_active, 0.),
                gpui::linear_color_stop(bot_active, 1.),
            ))
        })
        .child(gloss(0.74, 0.46, 0.04, 0.85))
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(glyph(face, side * 0.38, rgb(0xffffff))),
        )
}

/// Aero's small round glass button.
fn glass_ball(id: &'static str, side: f32, kind: Glyph) -> Stateful<Div> {
    let border_idle = aero_tint(0.38, 0.76, 0.78);
    let border_hover = aero_tint(0.55, 0.88, 1.0);
    let top_hover = aero_tint(0.52, 0.42, 0.90);
    let bot_hover = aero_tint(0.58, 0.22, 0.95);
    let top_active = aero_tint(0.58, 0.18, 0.95);
    let bot_active = aero_tint(0.54, 0.38, 0.90);
    div()
        .id(id)
        .size(px(side))
        .flex_none()
        .relative()
        .rounded_full()
        .cursor_pointer()
        .border_1()
        .border_color(border_idle)
        .bg(dark_glass())
        .shadow(vec![drop_shadow(1., 3., 0.5)])
        .hover(move |s| {
            s.bg(gpui::linear_gradient(
                180.,
                gpui::linear_color_stop(top_hover, 0.),
                gpui::linear_color_stop(bot_hover, 1.),
            ))
            .border_color(border_hover)
        })
        .active(move |s| {
            s.bg(gpui::linear_gradient(
                180.,
                gpui::linear_color_stop(top_active, 0.),
                gpui::linear_color_stop(bot_active, 1.),
            ))
        })
        .child(gloss(0.72, 0.44, 0.05, 0.5))
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(glyph(kind, side * 0.42, rgb(0xffffff))),
        )
}

/// The XRB's bars (seek and volume): the PS3 player's sunken grey groove...
fn xrb_groove(d: Div) -> Div {
    d.p(px(1.))
        .border_1()
        .border_color(rgb(0x1e1e1e))
        .bg(gpui::linear_gradient(
            180.,
            stop(0x2e2e2eff, 0.),
            stop(0x6e6e6eff, 1.),
        ))
        .shadow(vec![drop_shadow(1., 2., 0.5)])
}

/// ...and their fill: neutral white, shading to light grey.
fn xrb_fill() -> gpui::Background {
    gpui::linear_gradient(180., stop(0xffffffff, 0.), stop(0xb4b4b4ff, 1.))
}

/// How tall the XRB controls' icons are.
const XRB_ICON_H: f32 = 24.;

/// A PS3-style icon `h` tall, as wide as its shape is, its shadow spilling past its box.
fn xrb_glyph(kind: Glyph, h: f32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |b, _, window, _| {
            let scale = window.scale_factor();
            let (image, margin) = icons::xrb(kind, (h * scale).round() as u32);
            let (w, out) = (px(h * kind.aspect()), px(margin as f32 / scale));
            let at = Bounds::new(
                point(
                    b.origin.x + (b.size.width - w) / 2. - out,
                    b.origin.y + (b.size.height - px(h)) / 2. - out,
                ),
                size(w + out + out, px(h) + out + out),
            );
            icons::paint(at, image, window);
        },
    )
    .size_full()
}

/// An icon, painted from its cached image at the window's scale.
fn glyph(kind: Glyph, side: f32, color: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |b, _, window, _| {
            let image = icons::glyph(kind, (side * window.scale_factor()).round() as u32, color);
            icons::paint(b, image, window);
        },
    )
    .size(px(side))
    .flex_none()
}

fn field(label: &'static str, input: Entity<TextInput>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_xs().text_color(dim()).child(label))
        .child(input)
}

/// The Quick picks deck: rows at least this wide, at most this many columns, this many deep.
const DECK_COLUMN: f32 = 280.;
const DECK_COLUMNS: usize = 3;
const DECK_ROWS: usize = 5;
/// A shelf card's width.
const CARD_W: f32 = 168.;
/// How many songs a search lists before "Show all".
const SEARCH_SONGS: usize = 10;
/// A mood tile's width.
const MOOD_W: f32 = 200.;

/// A shelf card's cover, its two lines, and whether the cover is round (an artist's).
/// A search's cards: who matched first, then what they released. Its songs are listed below.
fn search_shelves(artists: Vec<Artist>, albums: Vec<Album>) -> Vec<crate::provider::Shelf> {
    use crate::provider::{Shelf, ShelfItem};
    [
        ("Artists", artists.into_iter().map(ShelfItem::Artist).collect::<Vec<_>>()),
        ("Albums", albums.into_iter().map(ShelfItem::Album).collect()),
    ]
    .into_iter()
    .filter(|(_, items)| !items.is_empty())
    .map(|(title, items)| Shelf { title: title.into(), items })
    .collect()
}

fn shelf_item_lines(item: &crate::provider::ShelfItem) -> (Option<CoverKey>, String, String, bool) {
    use crate::provider::ShelfItem;
    match item {
        ShelfItem::Track(track) => (track.cover.clone(), track.title.clone(), track.artist.clone(), false),
        ShelfItem::Album(album) => {
            let under = if album.artist.is_empty() { "Album".to_owned() } else { format!("Album · {}", album.artist) };
            (album.cover.clone(), album.name.clone(), under, false)
        }
        ShelfItem::Playlist(playlist) => {
            let under = if playlist.song_count > 0 { format!("Playlist · {}", songs(playlist.song_count as usize)) } else { "Playlist".to_owned() };
            (playlist.cover.clone(), playlist.name.clone(), under, false)
        }
        ShelfItem::Artist(artist) => (artist.cover.clone(), artist.name.clone(), "Artist".to_owned(), true),
    }
}

/// "Artist — Album", or just the artist when the song has no album (a radio pick, a video).
fn artist_album(artist: &str, album: &str) -> String {
    if album.is_empty() {
        artist.to_owned()
    } else {
        format!("{artist} — {album}")
    }
}

fn two_lines(top: String, bottom: String) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.))
        .overflow_hidden()
        .child(div().truncate().child(top))
        .child(div().truncate().text_xs().text_color(dim()).child(bottom))
}

/// A card's picture: an artist's is a circle. The picture has to be rounded itself, as a
/// rounded box doesn't clip what's in it.
fn shelf_cover(image: Option<Arc<Image>>, side: f32, round: bool) -> Div {
    if !round {
        return cover_box(image, side);
    }
    let frame = div().size(px(side)).flex_none().rounded_full().bg(glass());
    match image {
        Some(image) => frame
            .when(aero(), |d| d.relative().child(mark_cover(image.clone(), true)))
            .child(img(image).size_full().rounded_full().object_fit(ObjectFit::Cover)),
        None => frame,
    }
}

fn cover_box(image: Option<Arc<Image>>, side: f32) -> Div {
    let frame = div()
        .size(px(side))
        .flex_none()
        .rounded(px(4.))
        .overflow_hidden()
        .bg(glass())
        .when_some(image.clone().filter(|_| aero()), |d, image| {
            d.relative().child(mark_cover(image, false))
        });
    match image {
        Some(image) => frame.child(img(image).size_full().object_fit(ObjectFit::Cover)),
        None => frame,
    }
}

/// A wheel notch is 5% whatever the OS's lines-per-notch (Windows says 3);
/// touchpads send pixels and move smoothly, 5% per 20 px.
fn volume_step(delta: ScrollDelta) -> f32 {
    match delta {
        ScrollDelta::Lines(lines) | ScrollDelta::Pages(lines) if lines.y > 0. => 0.05,
        ScrollDelta::Lines(lines) | ScrollDelta::Pages(lines) if lines.y < 0. => -0.05,
        ScrollDelta::Lines(_) | ScrollDelta::Pages(_) => 0.,
        ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / 400.,
    }
}

fn aero() -> bool {
    AERO.load(Ordering::Relaxed)
}

fn aero_hue_norm() -> f32 {
    icons::AERO_HUE.load(Ordering::Relaxed) as f32 / 360.
}

fn aero_tint(s: f32, l: f32, a: f32) -> Rgba {
    gpui::Hsla {
        h: aero_hue_norm(),
        s,
        l,
        a,
    }
    .to_rgb()
}

fn accent_wash(accent: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..accent }
}

/// The weight for text drawn at `weight`: as it is in other fonts, but with the default
/// font nothing is bold: `large` text (headings, the playing lyric) takes its Thin and
/// smaller text its Regular.
fn weight(weight: FontWeight, large: bool) -> FontWeight {
    match (DEFAULT_FONT_ON.load(Ordering::Relaxed), large) {
        (false, _) => weight,
        (true, true) => FontWeight::THIN,
        (true, false) => FontWeight::NORMAL,
    }
}

fn stop(color: u32, at: f32) -> gpui::LinearColorStop {
    gpui::linear_color_stop(rgba(color), at)
}

fn light() -> bool {
    LIGHT.load(Ordering::Relaxed)
}

/// Text colours: under Aero white and near-white, as the wallpaper behind can be bright.
fn text() -> Rgba {
    rgb(if stereo98() {
        0x101010
    } else if aero() {
        0xffffff
    } else if light() {
        LIGHT_TEXT
    } else {
        TEXT
    })
}

fn dim() -> Rgba {
    rgb(if stereo98() {
        0x494949
    } else if aero() {
        0xd6e2ea
    } else if light() {
        LIGHT_DIM
    } else {
        DIM
    })
}

/// The fill for a highlighted row or button.
fn glass() -> Rgba {
    rgba(if aero() {
        AERO_GLASS
    } else if light() {
        LIGHT_GLASS
    } else {
        GLASS
    })
}

fn glass_hover() -> Rgba {
    rgba(if aero() {
        AERO_GLASS_HOVER
    } else if light() {
        LIGHT_GLASS_HOVER
    } else {
        GLASS_HOVER
    })
}

/// Panels are see-through, so the whole window takes the album's colours. Under Aero
/// they're glass: the wallpaper shows through, under a sheen brightest at the top.
/// ponytail: no blur behind the glass; GPUI can't blur what's under an element.
fn surface(color: u32) -> gpui::Background {
    if stereo98() {
        rgb(0xc0c0c0).into()
    } else if aero() {
        gpui::linear_gradient(180., stop(0xffffff2e, 0.), stop(0x00000047, 1.))
    } else if light() {
        let base = if color == SIDEBAR { LIGHT_SIDEBAR } else { LIGHT_PANEL };
        rgba(base << 8 | if color == SIDEBAR { 0xdd } else { 0xb8 }).into()
    } else {
        rgba(color << 8 | if color == SIDEBAR { 0x99 } else { 0x66 }).into()
    }
}

/// Menus, dialogs and sign-in cards: solid, or under Aero, smoky glass subtly tinted to
/// the wallpaper/album hue so it stays readable over any wallpaper.
fn panel() -> gpui::Background {
    if stereo98() {
        rgb(0xc0c0c0).into()
    } else if aero() {
        gpui::linear_gradient(
            180.,
            gpui::linear_color_stop(aero_tint(0.24, 0.28, 0.94), 0.),
            gpui::linear_color_stop(aero_tint(0.26, 0.11, 0.96), 1.),
        )
    } else if light() {
        rgb(LIGHT_PANEL).into()
    } else {
        rgb(PANEL).into()
    }
}

/// The base, then each wash as a full-window linear gradient. GPUI dithers gradients, so
/// the long dark fades stay smooth.
/// One frame at the main display's refresh rate (the XRB set to full rate).
#[cfg(target_os = "macos")]
fn display_frame() -> Duration {
    let fps = objc2::MainThreadMarker::new()
        .and_then(objc2_app_kit::NSScreen::mainScreen)
        .map(|screen| screen.maximumFramesPerSecond())
        .filter(|fps| *fps > 0)
        .unwrap_or(60);
    Duration::from_nanos(1_000_000_000 / fps as u64)
}

/// Whether the XRB wave should be moving: always, or, set to pause, only while the window
/// is active.
fn wave_moving(pause_unfocused: bool, window: &Window) -> bool {
    (!cfg!(any(windows, target_os = "macos")) || window.is_visible())
        && (!pause_unfocused || window.is_window_active())
}

/// How many texels across and down cover a window of this many logical pixels.
fn backdrop_texels((w, h): (f32, f32)) -> (u32, u32) {
    (
        (w / WASH_TEXEL).ceil().max(2.) as u32,
        (h / WASH_TEXEL).ceil().max(2.) as u32,
    )
}

/// The whole Default backdrop (base, accent gradient and washes) baked into one
/// small opaque image and stretched over `bounds`: one textured quad a frame instead of a
/// full-window solid, a full-window gradient and a washes image. The one-texel bleed round
/// the image keeps GPUI's atlas filtering from pulling in its neighbours.
fn paint_album_backdrop(
    scene: &Scene,
    last: &mut Option<(Arc<RenderImage>, Instant)>,
    every_frame: bool,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    if w < 1. || h < 1. {
        return;
    }
    if palette::is_neutral(scene) {
        window.paint_quad(fill(bounds, scene.base));
        return;
    }
    let texels = backdrop_texels((w, h));
    let stale = last.as_ref().is_none_or(|(image, at)| {
        let size = image.size(0);
        every_frame
            || at.elapsed() >= WASH_REBAKE
            || (size.width.0 as u32, size.height.0 as u32) != (texels.0 + 2, texels.1 + 2)
    });
    if stale {
        let image = Arc::new(RenderImage::new([image::Frame::new(
            palette::backdrop_image(
                scene,
                xrb::gradient(scene.accent),
                palette::presence(scene),
                (w, h),
                texels,
                1,
            ),
        )]));
        if let Some((old, _)) = last.replace((image, Instant::now())) {
            window.drop_image(old).ok();
        }
    }
    if let Some((image, _)) = last {
        paint_baked_washes(image, bounds, window);
    }
}

/// The scene's washes baked into one small image and stretched over `bounds`: one
/// textured quad a frame rather than a full-window gradient per wash. Under the XRB wave
/// they're re-baked only every `WASH_REBAKE`, as they drift slowly; between, the same
/// texture is drawn again with nothing uploaded. `every_frame` re-bakes every frame (the
/// Default theme, where the swirl is the motion, and while albums blend). `last`
/// holds the current image and when it was baked; a replaced one is freed.
fn paint_washes_image(
    scene: &Scene,
    last: &mut Option<(Arc<RenderImage>, Instant)>,
    every_frame: bool,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    if palette::is_neutral(scene) || w < 1. || h < 1. {
        return;
    }
    let texels = backdrop_texels((w, h));
    let stale = last.as_ref().is_none_or(|(image, at)| {
        let size = image.size(0);
        every_frame
            || at.elapsed() >= WASH_REBAKE
            || (size.width.0 as u32, size.height.0 as u32) != (texels.0 + 2, texels.1 + 2)
    });
    if stale {
        let image = Arc::new(RenderImage::new([image::Frame::new(
            palette::washes_image(scene, (w, h), texels),
        )]));
        if let Some((old, _)) = last.replace((image, Instant::now())) {
            window.drop_image(old).ok();
        }
    }
    if let Some((image, _)) = last {
        paint_baked_washes(image, bounds, window);
    }
}

/// Baked washes stretched over `bounds`. Their border texels lie just outside the
/// window, where they're clipped off.
fn paint_baked_washes(image: &Arc<RenderImage>, bounds: Bounds<Pixels>, window: &mut Window) {
    let texels = image.size(0);
    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let texel = size(
        px(w / (texels.width.0 as f32 - 2.).max(1.)),
        px(h / (texels.height.0 as f32 - 2.).max(1.)),
    );
    let outset = Bounds::new(
        bounds.origin - point(texel.width, texel.height),
        bounds.size + texel + texel,
    );
    window
        .paint_image(outset, outset, Default::default(), image.clone(), 0, false)
        .ok();
}

/// How many window pixels each texel of the baked washes covers.
const WASH_TEXEL: f32 = 6.;
/// How often the baked washes catch up with their drift: often enough that their slow
/// swing never visibly steps.
#[cfg(target_os = "macos")]
const WASH_REBAKE: Duration = Duration::from_millis(100);
#[cfg(not(target_os = "macos"))]
const WASH_REBAKE: Duration = Duration::from_secs(1);

/// How far in from the lyrics pane's top and bottom lines fade in.
const LYRIC_EDGE: f32 = 90.;

/// How long a lyric line takes to light up as it's reached, and to dim as it's left.
const LYRIC_FADE: Duration = Duration::from_millis(280);

/// Where the lyrics' motion is: the line being sung and the one before, since when, the
/// scroll it last set, when it may follow the song again after the reader scrolled, and
/// the next line it's waking for.
struct LyricsMotion {
    song: Option<TrackId>,
    line: Option<usize>,
    previous: Option<usize>,
    since: Instant,
    stepped: Instant,
    set: Option<f32>,
    held_until: Option<Instant>,
    wake: Option<Duration>,
}

impl Default for LyricsMotion {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            song: None,
            line: None,
            previous: None,
            since: now,
            stepped: now,
            set: None,
            held_until: None,
            wake: None,
        }
    }
}

use crate::provider::ArtworkKey as BackdropKey;

fn backdrop_key((album, cover): &(AlbumId, CoverKey)) -> BackdropKey {
    BackdropKey::new(album, cover)
}

/// The window's colours on their way from one scene to another.
struct Backdrop {
    from: Scene,
    to: Scene,
    since: Instant,
    /// The cover it's heading for, and whether that cover's colours were known.
    aim: (Option<BackdropKey>, bool),
}

/// How long the backdrop waits for a new cover's colours before heading for neutral.
const COVER_WAIT: Duration = Duration::from_millis(1500);

impl Backdrop {
    const BLEND: Duration = Duration::from_millis(650);

    fn at(&self, now: Instant) -> Scene {
        let t = (now - self.since).as_secs_f32() / Self::BLEND.as_secs_f32();
        palette::blend(&self.from, &self.to, ease_in_out(t.min(1.)))
    }

    fn blending(&self, now: Instant) -> bool {
        now - self.since < Self::BLEND
    }
}

/// "1 song", "12 songs".
fn songs(count: usize) -> String {
    if count == 1 {
        "1 song".into()
    } else {
        format!("{count} songs")
    }
}

/// A playlist's length: "42 min", "1 h 12 min".
fn length(secs: u32) -> String {
    let minutes = (secs + 30) / 60;
    match minutes / 60 {
        0 => format!("{minutes} min"),
        hours => format!("{hours} h {} min", minutes % 60),
    }
}

fn mmss(secs: u64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Opens `url` in the system browser.
/// Whether a load started in `epoch` still belongs to the visible source.
fn is_current(epoch: u64, now: u64) -> bool {
    epoch == now
}

/// Subsonic doesn't say what format a cover is in.
/// A cover's bytes as an image at most `edge` pixels on its longer side: shrunk with a Lanczos
/// filter and kept losslessly when it's larger, else as it came.
type PreparedCover = (Cover, Arc<image::RgbaImage>);

fn prepared_cover(bytes: Vec<u8>, edge: u32) -> Option<PreparedCover> {
    let picture = image::load_from_memory(&bytes).ok()?;
    let colors = palette::image_color(&picture);
    if picture.width().max(picture.height()) <= edge {
        let image = Arc::new(Image::from_bytes(image_format(&bytes), bytes));
        let mut pixels = picture.into_rgba8();
        swap_red_blue(&mut pixels);
        return Some((Cover { image, colors }, Arc::new(pixels)));
    }
    let small = picture.resize(edge, edge, image::imageops::FilterType::Lanczos3);
    encode_cover(small.into_rgba8(), colors)
}

fn smaller_cover(bgra: &image::RgbaImage, colors: Option<Hsla>, edge: u32) -> Option<PreparedCover> {
    let scale = edge as f64 / bgra.width().max(bgra.height()) as f64;
    let fit = |size: u32| ((size as f64 * scale).round() as u32).max(1);
    let mut pixels = image::imageops::resize(
        bgra, fit(bgra.width()), fit(bgra.height()), image::imageops::FilterType::Lanczos3,
    );
    swap_red_blue(&mut pixels);
    encode_cover(pixels, colors)
}

fn encode_cover(mut pixels: image::RgbaImage, colors: Option<Hsla>) -> Option<PreparedCover> {
    let mut png = std::io::Cursor::new(Vec::new());
    pixels.write_to(&mut png, image::ImageFormat::Png).ok()?;
    let image = Arc::new(Image::from_bytes(ImageFormat::Png, png.into_inner()));
    swap_red_blue(&mut pixels);
    Some((Cover { image, colors }, Arc::new(pixels)))
}

fn image_format(bytes: &[u8]) -> ImageFormat {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => ImageFormat::Png,
        [b'G', b'I', b'F', ..] => ImageFormat::Gif,
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => ImageFormat::Webp,
        _ => ImageFormat::Jpeg,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::point;

    #[test]
    fn a_search_shows_artists_before_albums_and_no_empty_rows() {
        let titles = |artists, albums| search_shelves(artists, albums).into_iter().map(|shelf| shelf.title).collect::<Vec<_>>();
        assert_eq!(titles(vec![Artist::default()], vec![Album::default()]), ["Artists", "Albums"]);
        assert_eq!(titles(Vec::new(), vec![Album::default()]), ["Albums"]);
    }

    #[test]
    fn listening_counts_delayed_progress_but_skips_stalls_and_seeks() {
        let mut clock = ListeningTime::default();
        let start = Instant::now();
        let secs = Duration::from_secs;
        for (time, position) in [(0, 0), (3, 3), (5, 3), (6, 91), (7, 4), (8, 5)] {
            clock.observe(secs(position), start + secs(time));
        }
        assert_eq!(clock.heard, secs(4));
        clock.last = None;
        clock.observe(secs(20), start + secs(30));
        clock.observe(secs(21), start + secs(31));
        assert_eq!(clock.heard, secs(5));
    }

    #[cfg(feature = "ui-tests")]
    #[test]
    fn tag_lookup_belongs_to_one_editor_and_folder_submission() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let open = |cx: &mut App| {
                let mut ed = Editor::new(
                    Album::default(), vec![Track::default()], false, "library".into(), String::new(), cx,
                );
                ed.mapping = Some(ed.folders(cx));
                ed
            };
            let first = open(cx);
            let mut second = open(cx);
            let session = second.folder.entity_id();
            let valid = vec![Some(PathBuf::from("second.flac"))];
            let stale = || Ok(vec![Some(PathBuf::from("first.mp3"))]);
            assert!(!second.can_save(cx));
            second.finish_lookup(first.folder.entity_id(), first.lookup, stale(), cx);
            assert!(!second.can_save(cx));
            second.finish_lookup(session, second.lookup, Ok(valid.clone()), cx);
            second.finish_lookup(first.folder.entity_id(), first.lookup, stale(), cx);
            assert_eq!(second.files, valid);
            assert!(second.can_save(cx));

            let previous = second.lookup;
            second.folder.update(cx, |input, cx| input.set_text("", cx));
            assert!(!second.can_save(cx));
            second.invalidate_files();
            second.folder.update(cx, |input, cx| input.set_text("library", cx));
            second.mapping = Some(second.folders(cx));
            second.finish_lookup(session, previous, stale(), cx);
            assert!(second.files.is_empty());
            second.finish_lookup(session, second.lookup, Ok(valid), cx);
            assert!(second.can_save(cx));
            second.prefix.update(cx, |input, cx| input.set_text("/new", cx));
            assert!(!second.can_save(cx));
        });
    }

    #[test]
    fn middle_click_targets_album_and_playlist_cards_without_rewriting_mix_ids() {
        use crate::provider::ShelfItem;
        for (source, key) in [("youtube", "VLRD123"), ("spotify", "abc"), ("tidal", "mix:abc")] {
            let id = PlaylistId::new(source.into(), key);
            let card = ShelfItem::Playlist(Playlist { id: id.clone(), ..Default::default() });
            assert_eq!(Collection::from_card(&card), Some(Collection::Playlist(id)));
        }
        let album = Album::default();
        assert_eq!(Collection::from_card(&ShelfItem::Album(album.clone())), Some(Collection::Album(album.id)));
        assert!(Collection::from_card(&ShelfItem::Artist(Artist::default())).is_none());
        assert!(Collection::from_card(&ShelfItem::Track(Track::default())).is_none());
    }

    #[test]
    #[ignore = "requires a signed-in TIDAL account with Home mixes and playlists"]
    fn live_tidal_middle_play() -> Result<()> {
        use crate::provider::{HomeFeed, SourceKind};
        let config = config::SourcesConfig::load().unwrap();
        let account = config.sources.iter().find(|s| s.kind == SourceKind::Tidal).unwrap();
        let provider = crate::sources::build_provider(account, &account.secret()?)?;
        let mut home = HomeFeed::default();
        provider.home(&mut |feed| home = feed)?;
        let mut queue = Queue::default();
        for mix in [false, true] {
            let target = home.shelves.iter().flat_map(|s| &s.items)
                .filter_map(Collection::from_card)
                .find(|c| matches!(c, Collection::Playlist(id) if id.as_str().starts_with("mix:") == mix))
                .unwrap();
            let (playlist, tracks) = target.load(&*provider)?;
            let playlist = playlist.unwrap();
            assert_eq!(target, Collection::Playlist(playlist.id.clone()));
            let first = tracks[0].id.clone();
            println!("{} loaded {} tracks", if mix { "mix" } else { "playlist" }, tracks.len());
            assert_eq!(queue.play_playlist(playlist.clone(), tracks, 0).unwrap().id, first);
            assert_eq!(queue.origin().unwrap().0.id, playlist.id);
        }
        Ok(())
    }

    #[test]
    fn backdrop_key_tracks_artwork_only_when_album_id_is_missing() {
        let source = SourceId::new("youtube");
        let key = |album: &str, url: &str| {
            backdrop_key(&(
                AlbumId::new(source.clone(), album),
                CoverKey::new(source.clone(), url),
            ))
        };
        assert_ne!(key("", "blue.jpg"), key("", "green.jpg"));
        assert_eq!(key("", "blue.jpg"), key("", "blue.jpg"));
        assert_eq!(key("album", "blue.jpg"), key("album", "green.jpg"));
        assert_ne!(key("album", "blue.jpg"), key("other", "blue.jpg"));
    }

    #[test]
    fn glass_samples_the_same_center_crop_as_the_cover() {
        for factor in [1., 1.5, 2.] {
            let origin = point(px(7.), px(9.));
            let frame = Bounds::new(point(px(17.), px(29.)), size(px(100.), px(100.)));
            for (w, h, left, top) in [(160., 90., 35., 0.), (90., 160., 0., 35.), (90., 90., 0., 0.)] {
                let (s, (x, y)) = cover_transform((w * factor, h * factor), frame, origin);
                assert!((10. * s - x - left * factor).abs() < 0.001);
                assert!((20. * s - y - top * factor).abs() < 0.001);
                assert!((100. * s - 90. * factor).abs() < 0.001);
            }
        }
    }

    #[test]
    fn artwork_derivatives_preserve_color_and_aspect_ratio() {
        let rgba = image::RgbaImage::from_pixel(160, 90, image::Rgba([210, 80, 10, 255]));
        let (original, _) = encode_cover(rgba, None).unwrap();
        let (cover, pixels) = prepared_cover(original.image.bytes.clone(), 128).unwrap();
        assert_eq!(pixels.dimensions(), (128, 72));
        let (small, bgra) = smaller_cover(&pixels, cover.colors, 64).unwrap();
        assert_eq!(small.colors, cover.colors);
        assert_eq!(bgra.dimensions(), (64, 36));
        assert_eq!(bgra.get_pixel(0, 0).0, [10, 80, 210, 255]);
        let decoded = image::load_from_memory(&small.image.bytes).unwrap().into_rgba8();
        assert_eq!(decoded.get_pixel(0, 0).0, [210, 80, 10, 255]);
    }

    #[test]
    fn lens_cache_evicts_only_the_coldest_derivative() {
        let mut cache = CoverPixels::default();
        let pixels = Arc::new(image::RgbaImage::new(4, 4));
        cache.bytes = CoverPixels::LIMIT - 128;
        cache.insert(1, pixels.clone());
        cache.insert(2, pixels.clone());
        assert!(Arc::ptr_eq(&cache.get(1).unwrap(), &pixels));
        cache.insert(3, pixels);
        assert!(cache.get(2).is_none());
        assert!(cache.get(1).is_some() && cache.get(3).is_some());
        assert_eq!(cache.bytes, CoverPixels::LIMIT);
    }

    #[test]
    fn invalid_art_is_a_failed_fetch() {
        assert!(prepared_cover(b"temporary failure".to_vec(), 128).is_none());
    }

    #[test]
    fn backdrop_texels_cover_the_window() {
        assert_eq!(super::backdrop_texels((1200., 760.)), (200, 127));
        assert_eq!(super::backdrop_texels((1., 1.)), (2, 2));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn mac_album_drift_matches_the_wash_bake() {
        assert_eq!(super::ALBUM_FRAME_MAC, super::WASH_REBAKE);
    }

    #[test]
    fn a_stale_epoch_is_not_current() {
        assert!(is_current(3, 3));
        assert!(!is_current(2, 3));
    }

    #[test]
    fn wheel_notch_is_five_percent_whatever_the_lines_setting() {
        // Windows reports one notch as 3 lines by default.
        assert_eq!(volume_step(ScrollDelta::Lines(point(0., 3.))), 0.05);
        assert_eq!(volume_step(ScrollDelta::Lines(point(0., -1.))), -0.05);
        assert_eq!(volume_step(ScrollDelta::Lines(point(2., 0.))), 0.);
        assert_eq!(
            volume_step(ScrollDelta::Pixels(point(px(0.), px(-40.)))),
            -0.1
        );
    }
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;

    #[test]
    #[cfg(target_os = "macos")]
    fn mac_transport_defaults_respect_overrides() {
        let mut settings = Settings::default();
        for (id, key) in [
            ("next", "cmd-right"),
            ("previous", "cmd-left"),
            ("play-pause", "space"),
        ] {
            let shortcut = SHORTCUTS.iter().find(|s| s.id == id).unwrap();
            assert_eq!(shortcut_key(&settings, shortcut), key);
            settings.shortcuts.insert(id.into(), "alt-t".into());
            assert_eq!(shortcut_key(&settings, shortcut), "alt-t");
        }
    }

    #[test]
    fn every_default_shortcut_is_a_key_and_reads_well() {
        for s in &SHORTCUTS {
            gpui::Keystroke::parse(s.default).unwrap_or_else(|e| panic!("{}: {e}", s.id));
        }
        assert_eq!(key_label("ctrl-shift-b"), "Ctrl+Shift+B");
        assert_eq!(key_label("space"), "Space");
        assert_eq!(key_label("right"), "\u{2192}");
        assert_eq!(key_label(""), "None");
        let ids: std::collections::HashSet<_> = SHORTCUTS.iter().map(|s| s.id).collect();
        assert_eq!(ids.len(), SHORTCUTS.len(), "ids are unique");
    }
}

#[cfg(all(windows, test))]
mod screenshots;

#[cfg(windows)]
#[test]
#[ignore = "opens an isolated GPUI window; run via scripts/bench-render.ps1"]
fn render_benchmark() {
    assert!(std::env::var_os("LARPLAYER_CONFIG_DIR").is_some());
    assert!(std::env::var_os("LARPLAYER_RENDER_BENCH").is_some());
    run();
}

#[cfg(test)]
mod round_cover_tests {
    use super::*;

    #[test]
    fn bubbles_over_a_round_picture_stay_in_its_circle_and_what_shows() {
        let square = |y, h| Bounds::new(point(px(10.), px(y)), size(px(100.), px(h)));
        // Half scrolled away: only the lower half shows.
        let cover = ShownCover {
            shown: square(50., 50.),
            full: square(0., 100.),
            image: Arc::new(Image::from_bytes(gpui::ImageFormat::Png, Vec::new())),
            round: true,
            drawn: false,
        };
        let rows = cover.clips();
        assert_eq!(rows.len(), 50);
        for row in &rows {
            let (x, y) = (f32::from(row.origin.x) - 60., f32::from(row.origin.y) + 0.5 - 50.);
            assert!(y > 0. && x.hypot(y) <= 50.01, "a row starts on the circle, not the square's corner");
        }
        let heart = ShownCover {
            shown: Bounds::new(point(px(10.), px(20.)), size(px(30.), px(30.))),
            full: Bounds::new(point(px(10.), px(20.)), size(px(30.), px(30.))),
            image: Control::Hearted.picture(Theme::Aero, 90, gpui::red()),
            round: false,
            drawn: true,
        };
        let rows = heart.clips();
        let width = |y: f32| rows.iter().filter(|r| r.origin.y == px(y)).map(|r| f32::from(r.size.width)).sum::<f32>();
        assert!(width(30.) > 20. && width(43.) < 14. && width(20.) == 0., "film follows the heart, not its box");
        let mut pixels = image::RgbaImage::from_pixel(40, 20, image::Rgba([9, 9, 9, 255]));
        clear_outside_circle(&mut pixels);
        assert_eq!([pixels.get_pixel(20, 10).0[3], pixels.get_pixel(10, 0).0[3], pixels.get_pixel(0, 10).0[3]], [255, 0, 0]);
    }
}

#[cfg(test)]
mod memory_cache_tests {
    use super::*;

    fn test_cover(bytes: Vec<u8>) -> Cover {
        Cover {
            image: Arc::new(Image::from_bytes(gpui::ImageFormat::Png, bytes)),
            colors: None,
        }
    }

    #[test]
    fn cover_pixels_remove_and_clear_reclaim_bytes() {
        COVER_PIXELS.with_borrow_mut(|cache| {
            cache.clear();
            let px_a = Arc::new(image::RgbaImage::new(16, 16));
            let px_b = Arc::new(image::RgbaImage::new(16, 16));
            cache.insert(10, px_a.clone());
            cache.insert(11, px_b);
            assert_eq!(cache.bytes, 2 * 16 * 16 * 4);
            // `remove` drops both the regular id (`10`) and circle-masked twin (`10 ^ 1 == 11`).
            cache.remove(10);
            assert_eq!(cache.bytes, 0);
            assert!(cache.entries.is_empty());

            cache.insert(20, px_a);
            cache.clear();
            assert_eq!(cache.bytes, 0);
        });
    }

    #[test]
    fn cover_cache_lru_and_retain_release_unused_assets() {
        let mut cache = CoverCache::default();
        let src_a = SourceId::from("a");
        let src_b = SourceId::from("b");
        let k1 = CoverKey::new(src_a.clone(), "1");
        let k2 = CoverKey::new(src_a, "2");
        let k3 = CoverKey::new(src_b, "3");
        let c1 = test_cover(vec![1]);
        let c2 = test_cover(vec![2]);
        let c1_dup = test_cover(vec![1]);
        let id1 = c1.image.id;
        let id2 = c2.image.id;

        let mut released = Vec::new();
        cache.insert_with((k1.clone(), 128), CoverState::Ready(c1), 2, |c| released.push(c.image.id));
        cache.insert_with((k2.clone(), 128), CoverState::Ready(c2), 2, |c| released.push(c.image.id));
        // Touch k1 so k2 is oldest, then insert k3 exceeding limit 2.
        assert!(cache.touch_state(&(k1.clone(), 128)).is_some());
        cache.insert_with((k3.clone(), 128), CoverState::Ready(c1_dup), 2, |c| {
            released.push(c.image.id);
        });
        assert_eq!(released, vec![id2]);

        // k1 and k3 share identical image bytes (id1); keeping k1 must not release id1 yet.
        released.clear();
        cache.insert_with((k2.clone(), 128), CoverState::Loading, 4, |c| released.push(c.image.id));
        cache.retain_ready_with(&[k1.clone(), k2.clone()], |c| released.push(c.image.id));
        assert!(released.is_empty());
        assert!(cache.peek(&(k1, 128)).is_some());
        assert!(cache.peek(&(k2, 128)).is_none(), "Loading slots must not be retained across switches");

        cache.retain_ready_with(&[], |c| released.push(c.image.id));
        assert_eq!(released, vec![id1]);
    }

    #[test]
    fn home_and_lyrics_caches_enforce_bounds() {
        let mut homes = HomeCache::default();
        for name in ["a", "b", "c"] {
            homes.insert(SourceId::from(name), crate::provider::HomeFeed::default());
        }
        assert!(homes.peek(&SourceId::from("a")).is_none());
        assert!(homes.peek(&SourceId::from("b")).is_some());
        assert!(homes.peek(&SourceId::from("c")).is_some());

        let mut lyrics = LyricsCache::default();
        let src = SourceId::from("s");
        for i in 0..40 {
            lyrics.insert(TrackId::new(src.clone(), format!("{i}")), Some(None));
        }
        assert!(lyrics.entries.len() <= LyricsCache::LIMIT);
        assert!(lyrics.get(&TrackId::new(src.clone(), "0")).is_none());
        assert!(lyrics.get(&TrackId::new(src, "39")).is_some());
    }

    #[test]
    fn active_font_uses_os_default_for_stereo98() {
        let mut settings = Settings::default();
        assert_eq!(active_font(&settings), DEFAULT_FONT);

        settings.theme = Theme::Stereo98;
        #[cfg(target_os = "windows")]
        assert_eq!(active_font(&settings), "MS Gothic");
        #[cfg(not(target_os = "windows"))]
        assert_eq!(active_font(&settings), "DotGothic16");

        settings.font = "Custom Font".into();
        assert_eq!(active_font(&settings), "Custom Font");
    }
}
