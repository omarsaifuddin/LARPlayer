//! The hearts and the shelves' arrows, drawn in VectorCraft (`assets/icons`), a set for each
//! theme: the sidebar's line work for Default, coloured glass for Aero, solid shapes
//! for Ribbon. Shuffle and repeat are Default's only: the other two themes have `Glyph`s.
use super::{Key, cached, flat_ribbon, light_icons, padded, ribbon_svg, turned};
use crate::config::Theme;
use gpui::{Hsla, Image, ImageFormat, RenderImage, Rgba};
use resvg::{tiny_skia, usvg};
use std::{cell::RefCell, collections::HashMap, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Control {
    Back,
    On,
    Heart,
    /// The heart of something liked.
    Hearted,
    Shuffle,
    /// Shuffling whole albums: a record among the arrows.
    ShuffleAlbums,
    Repeat,
    RepeatOne,
}

impl Control {
    /// Drawn all in the colour it's given.
    fn one_colour(self) -> bool {
        !matches!(self, Self::Back | Self::On | Self::Heart)
    }

    fn svg(self, theme: Theme) -> &'static str {
        macro_rules! set {
            ($name:literal) => {
                match self {
                    Self::Back | Self::On => include_str!(concat!("../../assets/icons/", $name, "-arrow.svg")),
                    Self::Heart => include_str!(concat!("../../assets/icons/", $name, "-heart.svg")),
                    Self::Hearted => include_str!(concat!("../../assets/icons/", $name, "-heart-on.svg")),
                    Self::Shuffle => include_str!("../../assets/icons/album-shuffle.svg"),
                    Self::ShuffleAlbums => include_str!("../../assets/icons/album-shuffle-albums.svg"),
                    Self::Repeat => include_str!("../../assets/icons/album-repeat.svg"),
                    Self::RepeatOne => include_str!("../../assets/icons/album-repeat-one.svg"),
                }
            };
        }
        match theme {
            Theme::Album => set!("album"),
            Theme::Aero => set!("aero"),
            Theme::Xrb => set!("ribbon"),
            Theme::Stereo98 => set!("stereo98"),
        }
    }

    /// The icon `side` device pixels square. `tint` is the theme's colour: Aero's glass takes
    /// its hue, as the sliders do, and in Default a liked heart, shuffle and repeat are all of it. Ribbon's
    /// have a finish of their own (`ribbon_svg`).
    pub fn image(self, theme: Theme, side: u32, tint: Hsla) -> Arc<RenderImage> {
        let colour = self.colour(theme, tint);
        cached(Key::Control(self, theme, side, colour), || {
            let pixels = self.pixels(theme, side, colour);
            padded(side, side, |x, y| {
                let [r, g, b, a] = pixels.get_pixel(x, y).0;
                image::Rgba([b, g, r, a])
            })
        })
    }

    /// The same as a picture, whose shape the bubbles' film goes over.
    pub fn picture(self, theme: Theme, side: u32, tint: Hsla) -> Arc<Image> {
        const MAX_PICTURES: usize = 128;
        thread_local!(static PICTURES: RefCell<(u64, HashMap<(Control, Theme, u32, [u16; 3]), (u64, Arc<Image>)>)> = RefCell::default());
        let colour = self.colour(theme, tint);
        PICTURES.with_borrow_mut(|(tick, pictures)| {
            *tick += 1;
            let now = *tick;
            let key = (self, theme, side, colour);
            if let Some((used, pic)) = pictures.get_mut(&key) {
                *used = now;
                return pic.clone();
            }
            if pictures.len() >= MAX_PICTURES
                && let Some(evict) = pictures.iter().min_by_key(|(_, (used, _))| *used).map(|(k, _)| *k)
            {
                pictures.remove(&evict);
            }
            let mut png = std::io::Cursor::new(Vec::new());
            self.pixels(theme, side, colour).write_to(&mut png, image::ImageFormat::Png).expect("PNG in memory");
            let pic = Arc::new(Image::from_bytes(ImageFormat::Png, png.into_inner()));
            pictures.insert(key, (now, pic.clone()));
            pic
        })
    }

    /// Only what changes the icon of `tint`, or Ribbon's finish, so each is drawn once.
    fn colour(self, theme: Theme, tint: Hsla) -> [u16; 3] {
        match (theme, self) {
            (Theme::Aero, _) => [(tint.h * 360.).round() as u16, 0, 0],
            (Theme::Album, _) if self.one_colour() => {
                let c = Rgba::from(tint);
                [c.r, c.g, c.b].map(|v| (v * 255.).round() as u16)
            }
            (Theme::Album, _) => [light_icons() as u16, 0, 0],
            (Theme::Xrb, _) => [flat_ribbon() as u16, 0, 0],
            (Theme::Stereo98, _) => [0, 0, 0],
        }
    }

    fn pixels(self, theme: Theme, side: u32, colour: [u16; 3]) -> image::RgbaImage {
        let svg = match theme {
            Theme::Xrb => ribbon_svg(self.svg(theme), colour[0] == 1),
            _ => self.svg(theme).into(),
        };
        let tree = usvg::Tree::from_str(&svg, &usvg::Options::default()).expect("control SVG");
        let mut pixels = tiny_skia::Pixmap::new(side, side).unwrap();
        let scale = side as f32 / 24.;
        resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixels.as_mut());
        image::RgbaImage::from_fn(side, side, |x, y| {
            let x = if self == Self::On { side - 1 - x } else { x };
            let p = pixels.pixel(x, y).unwrap().demultiply();
            let [r, g, b] = match (theme, self) {
                (Theme::Aero, _) => turned([p.red(), p.green(), p.blue()], colour[0]),
                (Theme::Album, _) if self.one_colour() => colour.map(|v| v as u8),
                (Theme::Album, _) if colour[0] == 1 => [0x1c, 0x1c, 0x20],
                _ => [p.red(), p.green(), p.blue()],
            };
            image::Rgba([r, g, b, p.alpha()])
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_take_their_themes_colour() {
        // The average colour (RGB) of what's solid.
        let look = |kind: Control, theme, hue: f32| {
            let image = kind.image(theme, 48, gpui::hsla(hue, 0.8, 0.6, 1.));
            let solid: Vec<_> = image.as_bytes(0).unwrap().chunks_exact(4).filter(|p| p[3] > 200).collect();
            assert!(solid.len() > 100, "{kind:?} {theme:?}");
            [2, 1, 0].map(|c| solid.iter().map(|p| u32::from(p[c])).sum::<u32>() / solid.len() as u32)
        };
        for theme in [Theme::Album, Theme::Aero, Theme::Xrb, Theme::Stereo98] {
            for kind in [Control::Back, Control::On, Control::Heart, Control::Hearted] {
                look(kind, theme, 0.);
            }
        }
        for theme in [Theme::Album, Theme::Aero] {
            let (red, green) = (look(Control::Hearted, theme, 0.), look(Control::Hearted, theme, 1. / 3.));
            assert!(red[0] > red[1] + 30 && green[1] > green[0] + 30, "{theme:?} {red:?} {green:?}");
        }
        for kind in [Control::Shuffle, Control::ShuffleAlbums, Control::Repeat, Control::RepeatOne] {
            let [r, g, _] = look(kind, Theme::Album, 0.);
            assert!(r > g + 30, "{kind:?} takes the accent when on: {r} {g}");
        }
        let [r, _, b] = look(Control::Hearted, Theme::Xrb, 0.);
        assert!((150..225).contains(&r), "the player buttons' greys: {r}");
        crate::icons::FLAT_RIBBON.store(true, std::sync::atomic::Ordering::Relaxed);
        let [flat, ..] = look(Control::Hearted, Theme::Xrb, 0.);
        crate::icons::FLAT_RIBBON.store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(flat > 245, "flat white: {flat}");
        assert!(r.abs_diff(b) < 12, "Ribbon's stays grey");
    }
}
