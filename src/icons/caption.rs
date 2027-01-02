//! Windows caption buttons share one SVG sheet. Each cell includes its own
//! hover background so the Aero glass can stop short of the full hit area.
use super::{Key, cached, light_icons, padded, turned};
use crate::config::{Settings, Theme};
use gpui::RenderImage;
use resvg::{tiny_skia, usvg};
use std::sync::{Arc, LazyLock};

// Columns and row pairs in window-controls.svg, in sheet order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Button {
    Minimize,
    Maximize,
    Restore,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Style {
    Standard,
    StandardLight,
    Ribbon,
    Flat,
    Aero(u16),
    Stereo98,
}

impl Style {
    pub fn from_settings(settings: &Settings, aero_hue: Option<f32>) -> Self {
        if !settings.themed_window_controls {
            return if light_icons() { Self::StandardLight } else { Self::Standard };
        }
        if let Some(hue) = aero_hue {
            // The wallpaper has already resolved the album, sliders and colour swap.
            return Self::Aero((hue * 360.).round() as u16 % 360);
        }
        match settings.theme {
            Theme::Xrb if settings.xrb.flat_icons => Self::Flat,
            Theme::Xrb => Self::Ribbon,
            Theme::Stereo98 => Self::Stereo98,
            _ if light_icons() => Self::StandardLight,
            _ => Self::Standard,
        }
    }

    /// Logical width of `button` for this style. Aero uses authentic Windows Vista/7
    /// proportions (28 / 28 / 47) while other styles keep the uniform 46 px Windows 10/11 cell.
    pub fn width(self, button: Button) -> f32 {
        match (self, button) {
            (Self::Aero(_), Button::Close) => 47.,
            (Self::Aero(_), _) => 28.,
            (Self::Stereo98, _) => 26.,
            _ => 46.,
        }
    }

    fn cell(self, button: Button, hovered: bool) -> (u32, u32, u32, u32) {
        if self == Self::Stereo98 {
            return (2 + 28 * button as u32, 2 + 34 * u32::from(hovered), 26, 32);
        }
        let row = match self {
            Self::Standard | Self::StandardLight => 0,
            Self::Ribbon => 1,
            Self::Flat => 2,
            Self::Aero(_) => 3,
            Self::Stereo98 => unreachable!(),
        };
        let y = 2 + 36 * (2 * row + u32::from(hovered));
        match self {
            Self::Aero(_) => {
                let (x, w) = match button {
                    Button::Minimize => (2, 28),
                    Button::Maximize => (34, 28),
                    Button::Restore => (66, 28),
                    Button::Close => (98, 47),
                };
                (x, y, w, 32)
            }
            _ => (2 + 50 * button as u32, y, 46, 32),
        }
    }

    pub fn image(self, button: Button, hovered: bool, w: u32, h: u32) -> Arc<RenderImage> {
        static SHEET: LazyLock<usvg::Tree> = LazyLock::new(|| {
            usvg::Tree::from_str(
                include_str!("../../assets/icons/window-controls.svg"),
                &usvg::Options::default(),
            )
            .expect("window control SVG")
        });
        static STEREO98_SHEET: LazyLock<usvg::Tree> = LazyLock::new(|| {
            usvg::Tree::from_str(
                include_str!("../../assets/icons/stereo98-window-controls.svg"),
                &usvg::Options::default(),
            )
            .expect("stereo98 window control SVG")
        });
        // Close keeps its red glass and shares one cache entry across albums.
        let style = match (self, button) {
            (Self::Aero(_), Button::Close) => Self::Aero(0),
            _ => self,
        };
        cached(Key::Caption(style, button, hovered, w, h), || {
            let (x, y, cw, ch) = style.cell(button, hovered);
            let transform = tiny_skia::Transform::from_scale(w as f32 / cw as f32, h as f32 / ch as f32)
                .pre_translate(-(x as f32), -(y as f32));
            let mut pixels = tiny_skia::Pixmap::new(w, h).unwrap();
            let sheet = if style == Self::Stereo98 { &STEREO98_SHEET } else { &SHEET };
            resvg::render(sheet, transform, &mut pixels.as_mut());
            padded(w, h, |x, y| {
                let p = pixels.pixel(x, y).unwrap().demultiply();
                let rgb = [p.red(), p.green(), p.blue()];
                let [r, g, b] = match style {
                    Self::Aero(hue) if button != Button::Close => turned(rgb, hue),
                    // On light backgrounds, draw dark Min/Max/Restore glyphs and dark hover tint.
                    // Keep the Close button's red hover fill with a crisp white X.
                    Self::StandardLight if !(hovered && button == Button::Close) => {
                        let dark = if hovered { 0x18u8 } else { 0x18u8 };
                        if p.alpha() < 200 {
                            [0x00, 0x00, 0x00]
                        } else {
                            [dark, dark, 0x1b]
                        }
                    }
                    _ => rgb,
                };
                image::Rgba([b, g, r, p.alpha()])
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captions_follow_existing_settings_and_remember_the_opt_out() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(Style::from_settings(&settings, None), Style::Standard);
        settings.theme = Theme::Xrb;
        settings.xrb.flat_icons = false;
        assert_eq!(Style::from_settings(&settings, None), Style::Ribbon);
        settings.xrb.flat_icons = true;
        assert_eq!(Style::from_settings(&settings, None), Style::Flat);
        settings.theme = Theme::Aero;
        assert_eq!(Style::from_settings(&settings, Some(0.5)), Style::Aero(180));
        settings.themed_window_controls = false;
        let mut saved: Settings =
            serde_json::from_value(serde_json::to_value(settings).unwrap()).unwrap();
        for theme in [Theme::Album, Theme::Xrb, Theme::Aero] {
            saved.theme = theme;
            assert_eq!(
                Style::from_settings(&saved, (theme == Theme::Aero).then_some(0.5)),
                Style::Standard
            );
        }
    }

    #[test]
    fn aero_glass_tracks_album_hue_except_for_close() {
        use crate::config::AeroStyle;
        let mut settings = Settings::default();
        settings.theme = Theme::Aero;
        settings.aero.album = true;
        for wallpaper in [AeroStyle::Aurora, AeroStyle::Skyline] {
            settings.aero.style = wallpaper;
            let album = |hue| {
                let paint = crate::aero::Paint::new(settings.aero, Some(hue));
                Style::from_settings(&settings, Some(paint.back))
            };
            for hover in [false, true] {
                for button in [
                    Button::Minimize,
                    Button::Maximize,
                    Button::Restore,
                    Button::Close,
                ] {
                    let glass = |hue| {
                        let style = album(hue);
                        let w = style.width(button) as u32;
                        let image = style.image(button, hover, w, 32);
                        // Sample the glass left of the glyph, allowing for the padded border.
                        let stride = (w + 2) as usize;
                        let offset = 4 * (stride * 13 + 5);
                        let pixel = &image.as_bytes(0).unwrap()[offset..offset + 4];
                        [pixel[2], pixel[1], pixel[0]]
                    };
                    let green = glass(1. / 3.);
                    let blue = glass(2. / 3.);
                    if button == Button::Close {
                        assert_eq!(green, blue);
                        assert!(green[0] > green[1]);
                    } else {
                        assert!(green[1] > green[2] && blue[2] > blue[1]);
                    }
                }
            }
        }
    }

    #[test]
    fn caption_faces_are_distinct_at_common_windows_scales() {
        use Button::*;
        use Style::*;
        for style in [Standard, Ribbon, Flat, Aero(173), Aero(216), Stereo98] {
            for (w, h) in [(46, 32), (58, 40), (69, 48), (92, 64)] {
                let mut faces = std::collections::HashSet::new();
                for button in [Minimize, Maximize, Restore, Close] {
                    for hover in [false, true] {
                        let face = style.image(button, hover, w, h);
                        let bytes = face.as_bytes(0).unwrap();
                        let visible = bytes.chunks_exact(4).any(|p| p[3] > 150);
                        assert!(
                            visible && faces.insert(bytes.to_vec()),
                            "{style:?} {button:?} {hover} {w}"
                        );
                    }
                }
            }
        }
    }
}
