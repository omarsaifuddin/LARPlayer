//! Shared 24-point navigation paths laid out in VectorCraft, and Ribbon's own set of solid
//! shapes (`assets/icons/ribbon`). Rasterize once per size and theme, independent of
//! the continuously changing backdrop colour.
use super::{Key, cached, flat_ribbon, padded, ribbon_svg};
use crate::config::Theme;
use gpui::RenderImage;
use resvg::{tiny_skia, usvg};
use std::sync::Arc;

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

    /// Ribbon's: a solid shape with its details cut out, not line work.
    fn ribbon(self) -> &'static str {
        macro_rules! svg {
            ($name:literal) => {
                include_str!(concat!("../../assets/icons/ribbon/", $name, ".svg"))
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

    pub fn image(self, theme: Theme, side: u32) -> Arc<RenderImage> {
        let flat = theme == Theme::Xrb && flat_ribbon();
        cached(Key::Navigation(self, theme, side, flat), || {
            let path = self.path();
            let (stroke, width, rim) = match theme {
                Theme::Aero => (
                    "url(#glass)",
                    1.95,
                    format!(r##"<path stroke="#2396d3" stroke-width="3.6" d="{path}"/>"##),
                ),
                _ => ("#e5e4f1", 1.85, String::new()),
            };
            let lines = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">
                <defs>
                    <linearGradient id="glass" x2="0" y2="1">
                        <stop stop-color="#fff"/><stop offset=".55" stop-color="#dcffff"/>
                        <stop offset="1" stop-color="#70deff"/>
                    </linearGradient>
                </defs>
                <g fill="none" stroke-linecap="round" stroke-linejoin="round">
                    {rim}<path stroke="{stroke}" stroke-width="{width}" d="{path}"/>
                </g></svg>"##
            );
            let svg = if theme == Theme::Xrb { ribbon_svg(self.ribbon(), flat) } else { lines };
            let tree =
                usvg::Tree::from_str(&svg, &usvg::Options::default()).expect("navigation SVG");
            let mut pixels = tiny_skia::Pixmap::new(side, side).unwrap();
            let scale = side as f32 / 24.;
            resvg::render(
                &tree,
                tiny_skia::Transform::from_scale(scale, scale),
                &mut pixels.as_mut(),
            );
            padded(side, side, |x, y| {
                let p = pixels.pixel(x, y).unwrap().demultiply();
                image::Rgba([p.blue(), p.green(), p.red(), p.alpha()])
            })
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
            for theme in [Theme::Album, Theme::Xrb, Theme::Aero] {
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
        }
    }
}
