//! Default's 24-point navigation paths laid out in VectorCraft, Aero's set of tinted glass
//! (`assets/icons/aero`) and Ribbon's of solid shapes (`assets/icons/ribbon`). Rasterize once per size and theme, independent of
//! the continuously changing backdrop colour.
use super::{AERO_HUE, Key, cached, flat_ribbon, light_icons, padded, ribbon_svg, turned};
use crate::config::Theme;
use gpui::{Image, ImageFormat, RenderImage};
use resvg::{tiny_skia, usvg};
use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{Arc, atomic::Ordering},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Nav {
    Pin,
    Radio,
    Recent,
    Home,
    Search,
    Now,
    History,
    Liked,
    Albums,
    Artists,
    Playlists,
    Origin,
    Moods,
    New,
    Popular,
    Random,
    Years,
    Settings,
    Sources,
    Expand,
    Collapse,
}

impl Nav {
    fn path(self) -> &'static str {
        match self {
            Self::Radio => {
                "M14 12C14 14.7 10 14.7 10 12C10 9.3 14 9.3 14 12ZM8 7.5C5 10 5 14 8 16.5M16 7.5C19 10 19 14 16 16.5M5 4.5C0 8.5 0 15.5 5 19.5M19 4.5C24 8.5 24 15.5 19 19.5"
            }
            Self::Recent => "M3 7L3 20L18 20L18 18M7 3L21 3L21 16L7 16ZM12 7L16 9.5L12 12Z",
            Self::Pin => "M11 3L21 13M13 5L7 10L4 10L14 20L14 17L19 11M9 15L3 21",
            Self::Home => {
                "M2.5 10.5L12 2.8L21.5 10.5M5 9L5 20.5L9.5 20.5L9.5 14L14.5 14L14.5 20.5L19 20.5L19 9"
            }
            Self::Search => "M17 10C17 19.4 3 19.4 3 10C3 0.6 17 0.6 17 10ZM15.3 15.3L21 21",
            Self::Now => "M3 10L3 14M7.5 6L7.5 18M12 3L12 21M16.5 8L16.5 16M21 10L21 14",
            Self::History => {
                "M3 5L3 10L8 10M3.2 10C5 1 18 0.5 20.5 9C24 21 8 26 3.8 16M12 7.5L12 12L15.5 14"
            }
            Self::Liked => {
                "M12 20.5C10 18.5 2.5 13.4 2.5 8.5C2.5 2.7 9 1.6 12 6.6C15 1.6 21.5 2.7 21.5 8.5C21.5 13.4 14 18.5 12 20.5Z"
            }
            Self::Albums => {
                "M21 12C21 24 3 24 3 12C3 0 21 0 21 12ZM14.4 12C14.4 15.2 9.6 15.2 9.6 12C9.6 8.8 14.4 8.8 14.4 12ZM6.7 11C7 9 8.5 7.3 10.5 6.8"
            }
            Self::Artists => {
                "M14 8C14 13.4 6 13.4 6 8C6 2.6 14 2.6 14 8ZM2.7 20C3.7 12.2 16.3 12.2 17.3 20M17.4 5C20.5 6 20.5 10.6 17.4 11.5M18.4 14.7C20.4 15.6 21.5 17.6 21.5 20"
            }
            Self::Playlists => {
                "M3 5L15 5M3 10.5L12 10.5M3 16L8 16M18 18L18 8.5L21 10.5M18 18C18 21.5 11.7 22 11.7 18.7C11.7 15.6 18 14.6 18 18Z"
            }
            Self::Origin => "M3 5L20 5M3 11L11 11M3 17L9 17M15 11L21 15.5L15 20Z",
            Self::Moods => {
                "M3 4L10 4L10 11L3 11ZM14 14L21 14L21 21L14 21ZM21 7C21 11.7 14 11.7 14 7C14 2.3 21 2.3 21 7ZM10 17.5C10 22.2 3 22.2 3 17.5C3 12.8 10 12.8 10 17.5Z"
            }
            Self::New => {
                "M19 10L19 5C19 4 18 3 17 3L5 3C4 3 3 4 3 5L3 17C3 18 4 19 5 19L10 19M7 7L14 7M13 17L21 17M17 13L17 21"
            }
            Self::Popular => {
                "M12 2.5L15 8.6L21.5 9.5L16.7 14.2L17.8 21L12 17.8L6.2 21L7.3 14.2L2.5 9.5L9 8.6Z"
            }
            Self::Random => {
                "M3 6L5 6C11 6 13 18 18 18L21 18M3 18L5 18C7 18 8 16 9.2 14.5M14 9C15.5 7 16 6 18 6L21 6M18 3L21 6L18 9M18 15L21 18L18 21"
            }
            Self::Years => "M3 6L21 6L21 20L3 20ZM7 3L7 8M17 3L17 8M3 11L21 11M7 15.5L10 15.5",
            Self::Settings => {
                "M3 7L6 7M12 7L21 7M3 17L12 17M18 17L21 17M12 7C12 11 6 11 6 7C6 3 12 3 12 7ZM18 17C18 21 12 21 12 17C12 13 18 13 18 17Z"
            }
            Self::Sources => "M2 8L12 3L22 8L12 13ZM3 12.5L12 17L21 12.5M3 17L12 21.5L21 17",
            Self::Expand => "M3 4L21 4L21 20L3 20ZM9 4L9 20M13.5 9L16.5 12L13.5 15",
            Self::Collapse => "M3 4L21 4L21 20L3 20ZM9 4L9 20M16.5 9L13.5 12L16.5 15",
        }
    }

    /// The drawn sets: Aero's glass, Ribbon's solid shapes, and Stereo 98's pixel-art SVGs.
    fn drawn(self, theme: Theme) -> &'static str {
        macro_rules! svg {
            ($name:literal) => {
                match theme {
                    Theme::Aero => include_str!(concat!("../../assets/icons/aero/", $name, ".svg")),
                    Theme::Stereo98 => include_str!(concat!("../../assets/icons/stereo98/", $name, ".svg")),
                    _ => include_str!(concat!("../../assets/icons/ribbon/", $name, ".svg")),
                }
            };
        }
        match self {
            Self::Pin => svg!("pin"),
            Self::Radio => svg!("radio"),
            Self::Recent => svg!("recent"),
            Self::Home => svg!("home"),
            Self::Search => svg!("search"),
            Self::Now => svg!("now"),
            Self::History => svg!("history"),
            Self::Liked => svg!("liked"),
            Self::Albums => svg!("albums"),
            Self::Artists => svg!("artists"),
            Self::Playlists => svg!("playlists"),
            Self::Origin => svg!("origin"),
            Self::Moods => svg!("moods"),
            Self::New => svg!("new"),
            Self::Popular => svg!("popular"),
            Self::Random => svg!("random"),
            Self::Years => svg!("years"),
            Self::Settings => svg!("settings"),
            Self::Sources => svg!("sources"),
            Self::Expand => svg!("expand"),
            Self::Collapse => svg!("collapse"),
        }
    }

    /// The icon `side` device pixels square. Aero's takes the hue of `AERO_HUE`.
    pub fn image(self, theme: Theme, side: u32) -> Arc<RenderImage> {
        let look = match theme {
            // In steps too small to see, so every album doesn't leave a set of its own behind.
            Theme::Aero => AERO_HUE.load(Ordering::Relaxed) / 4 * 4,
            Theme::Xrb => flat_ribbon() as u16,
            Theme::Album => light_icons() as u16,
            Theme::Stereo98 => 0,
        };
        cached(Key::Navigation(self, theme, side, look), || {
            let pixels = self.pixels(theme, side, look);
            padded(side, side, |x, y| {
                let [r, g, b, a] = pixels.get_pixel(x, y).0;
                image::Rgba([b, g, r, a])
            })
        })
    }

    /// Aero's icon as a picture, whose shape the bubbles' film goes over.
    pub fn picture(self) -> Arc<Image> {
        thread_local!(static PICTURES: RefCell<HashMap<Nav, Arc<Image>>> = RefCell::default());
        PICTURES.with_borrow_mut(|pictures| {
            pictures
                .entry(self)
                .or_insert_with(|| {
                    let mut png = std::io::Cursor::new(Vec::new());
                    self.pixels(Theme::Aero, 40, 0).write_to(&mut png, image::ImageFormat::Png).expect("PNG in memory");
                    Arc::new(Image::from_bytes(ImageFormat::Png, png.into_inner()))
                })
                .clone()
        })
    }

    fn pixels(self, theme: Theme, side: u32, look: u16) -> image::RgbaImage {
        let svg = match theme {
            Theme::Aero => self.drawn(Theme::Aero).into(),
            Theme::Stereo98 => self.drawn(Theme::Stereo98).into(),
            Theme::Xrb => ribbon_svg(self.drawn(Theme::Xrb), look == 1),
            Theme::Album => format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">
                <path fill="none" stroke-linecap="round" stroke-linejoin="round" stroke="{}" stroke-width="1.85" d="{}"/></svg>"##,
                if look == 1 { "#1c1c20" } else { "#e5e4f1" },
                self.path()
            ),
        };
        let tree = usvg::Tree::from_str(&svg, &usvg::Options::default()).expect("navigation SVG");
        let mut pixels = tiny_skia::Pixmap::new(side, side).unwrap();
        let scale = side as f32 / 24.;
        resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixels.as_mut());
        image::RgbaImage::from_fn(side, side, |x, y| {
            let p = pixels.pixel(x, y).unwrap().demultiply();
            let rgb = [p.red(), p.green(), p.blue()];
            let [r, g, b] = if theme == Theme::Aero { turned(rgb, look) } else { rgb };
            image::Rgba([r, g, b, p.alpha()])
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_icons_render_in_every_theme() {
        for icon in [
            Nav::Pin,
            Nav::Radio,
            Nav::Recent,
            Nav::Home,
            Nav::Search,
            Nav::Now,
            Nav::History,
            Nav::Liked,
            Nav::Albums,
            Nav::Artists,
            Nav::Playlists,
            Nav::Origin,
            Nav::Moods,
            Nav::New,
            Nav::Popular,
            Nav::Random,
            Nav::Years,
            Nav::Settings,
            Nav::Sources,
            Nav::Expand,
            Nav::Collapse,
        ] {
            for theme in [Theme::Album, Theme::Xrb, Theme::Aero, Theme::Stereo98] {
                let image = icon.image(theme, 20);
                assert!(
                    image
                        .as_bytes(0)
                        .unwrap()
                        .chunks_exact(4)
                        .any(|p| p[3] > 150),
                    "{icon:?} {theme:?}"
                );
            }
            let solid = |hue| -> [u32; 3] {
                let pixels = icon.pixels(Theme::Aero, 40, hue);
                [0, 1, 2].map(|c| pixels.pixels().filter(|p| p.0[3] > 96).map(|p| u32::from(p.0[c])).sum())
            };
            let (red, green) = (solid(0), solid(120));
            assert!(red[0] > red[1] && green[1] > green[0], "{icon:?} takes the theme's hue");
        }
    }
}
