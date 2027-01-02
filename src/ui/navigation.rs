//! Full and compact navigation share destinations, ordering and click handlers.
use super::*;
use crate::icons::Nav;
use crate::provider::{HomeFeed, Shelf, ShelfItem};

impl View {
    fn entry(self) -> (&'static str, Nav) {
        match self {
            Self::Home => ("Home", Nav::Home),
            Self::Search => ("Search", Nav::Search),
            Self::History => ("History", Nav::History),
            Self::NowPlaying => ("Now playing", Nav::Now),
            Self::Loved => ("Liked songs", Nav::Liked),
            Self::Albums(AlbumList::All) => ("Albums", Nav::Albums),
            Self::Artists => ("Artists", Nav::Artists),
            Self::Playlists => ("Playlists", Nav::Playlists),
            Self::Moods => ("Moods & genres", Nav::Moods),
            Self::Genres => ("Genres", Nav::Moods),
            Self::Years => ("Years", Nav::Years),
            Self::Albums(AlbumList::Recent) => ("Recently played", Nav::Recent),
            Self::Albums(AlbumList::Newest) => ("Recently added", Nav::New),
            Self::Albums(AlbumList::Frequent) => ("Popular", Nav::Popular),
            Self::Albums(AlbumList::Random) => ("Random albums", Nav::Random),
        }
    }

    pub(super) fn label(self) -> &'static str {
        self.entry().0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlist_pins_survive_restart_and_are_scoped_to_the_account() {
        let mut settings = Settings::default();
        settings.playlist_pins.push(config::PlaylistPin {
            source: "tidal-one".into(),
            id: "p".into(),
            name: "Pinned mix".into(),
        });
        let saved = serde_json::to_vec(&settings).unwrap();
        let loaded: Settings = serde_json::from_slice(&saved).unwrap();
        let pin = &loaded.playlist_pins[0];
        assert!(pin.matches(&PlaylistId::new("tidal-one".into(), "p")));
        assert!(!pin.matches(&PlaylistId::new("tidal-two".into(), "p")));
        assert_eq!(pin.name, "Pinned mix");
    }

    #[test]
    fn hidden_sidebar_settings_migrate_to_the_rail() {
        let settings: Settings = serde_json::from_str(
            r#"{"sidebar":"Hidden","sidebar_shown":"Full","sidebar_width":227}"#,
        )
        .unwrap();
        assert_eq!(settings.sidebar, SidebarMode::Rail);
        assert_eq!(settings.sidebar_width, 227.);
    }

    #[test]
    fn every_source_shares_the_library_order_without_dead_links() {
        for (catalog, playlists, moods) in [
            (true, false, false), // local
            (true, true, false),  // Subsonic
            (false, true, false), // TIDAL
            (false, true, true),  // YouTube Music and Spotify
        ] {
            let views = library_views(catalog, playlists, moods, false);
            assert!(views.starts_with(&[View::Loved, View::Albums(AlbumList::All), View::Artists]));
            assert_eq!(views.get(3) == Some(&View::Playlists), playlists);
            assert_eq!(views.contains(&View::Moods), moods);
            assert_eq!(views.contains(&View::Genres), catalog);
            assert!(!views.contains(&View::Albums(AlbumList::Newest)));
        }
    }

    #[test]
    fn history_keeps_the_latest_playlist_even_after_other_tracks_start() {
        let mut history = History::default();
        for id in ["mix", "album-radio", "mix"] {
            history.opened(&Playlist {
                id: PlaylistId::new("youtube".into(), id),
                ..Default::default()
            });
        }
        history.played(&Track::default());
        assert_eq!(history.playlists.len(), 2);
        assert_eq!(history.playlists[0].id.as_str(), "mix");
        assert_eq!(history.shelves().len(), 2);
    }
}

pub(super) fn playlist_info(p: &Playlist) -> String {
    match (p.song_count, p.duration) {
        (0, 0) => "Playlist".to_owned(),
        (n, 0) => songs(n as usize),
        (n, duration) => format!("{} · {}", songs(n as usize), length(duration)),
    }
}

fn library_views(catalog: bool, playlists: bool, moods: bool, show_new: bool) -> Vec<View> {
    use View::*;
    let mut views = vec![Loved, Albums(AlbumList::All), Artists];
    if playlists {
        views.push(Playlists);
    }
    if moods {
        views.push(Moods);
    }
    if catalog {
        views.extend([Genres, Years]);
        if show_new {
            views.push(Albums(AlbumList::Newest));
        }
        views.extend([Albums(AlbumList::Recent), Albums(AlbumList::Frequent)]);
    }
    views.push(Albums(AlbumList::Random));
    views
}

/// Local and Subsonic libraries can build Home from their existing album indexes.
pub(super) fn catalog_home(
    provider: &dyn Provider,
    sink: &mut dyn FnMut(HomeFeed),
    show_new: bool,
) -> Result<()> {
    let mut feed = HomeFeed::default();
    for which in [
        AlbumList::Recent,
        AlbumList::Newest,
        AlbumList::Frequent,
        AlbumList::Random,
    ] {
        if which == AlbumList::Newest && !show_new {
            continue;
        }
        let items: Vec<_> = provider
            .albums(which)?
            .into_iter()
            .take(12)
            .map(ShelfItem::Album)
            .collect();
        if !items.is_empty() {
            feed.shelves.push(Shelf {
                title: View::Albums(which).label().into(),
                items,
            });
            sink(feed.clone());
        }
    }
    if feed.shelves.is_empty() {
        sink(feed);
    }
    Ok(())
}

/// Session-only and scoped to one source. A playlist is useful here even if it
/// was discovered on Home and never saved to the account.
#[derive(Default)]
pub(super) struct History {
    playlists: Vec<Playlist>,
    tracks: Vec<Track>,
}

impl History {
    pub(super) fn opened(&mut self, playlist: &Playlist) {
        self.playlists.retain(|p| p.id != playlist.id);
        self.playlists.insert(0, playlist.clone());
        self.playlists.truncate(20);
    }

    pub(super) fn played(&mut self, track: &Track) {
        self.tracks.retain(|t| t.id != track.id);
        self.tracks.insert(0, track.clone());
        self.tracks.truncate(50);
    }

    fn shelves(&self) -> Vec<Shelf> {
        let mut shelves = Vec::new();
        if !self.playlists.is_empty() {
            shelves.push(Shelf {
                title: "Recently opened playlists".into(),
                items: self
                    .playlists
                    .iter()
                    .cloned()
                    .map(ShelfItem::Playlist)
                    .collect(),
            });
        }
        if !self.tracks.is_empty() {
            shelves.push(Shelf {
                title: "Recently played songs".into(),
                items: self.tracks.iter().cloned().map(ShelfItem::Track).collect(),
            });
        }
        shelves
    }
}

struct Tip(SharedString);
impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .rounded_md()
            .bg(panel())
            .border_1()
            .border_color(glass_hover())
            .px_2()
            .py_1()
            .shadow_md()
            .text_xs()
            .text_color(text())
            .child(self.0.clone())
    }
}

pub(super) fn tip(
    label: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let label = label.into();
    move |_, cx| cx.new(|_| Tip(label.clone())).into()
}

/// One of the main view's icons. Aero's bubbles go over it as they do over the heart: their
/// film only, unbent.
pub(super) fn icon(nav: Nav, theme: Theme, side: f32) -> impl IntoElement {
    div()
        .relative()
        .flex_none()
        .child(plain_icon(nav, theme, side))
        .when(theme == Theme::Aero, |d| d.child(mark(nav.picture(), false, true)))
}

pub(super) fn plain_icon(nav: Nav, theme: Theme, side: f32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let pixels = (side * window.scale_factor()).round().max(1.) as u32;
            icons::paint(bounds, nav.image(theme, pixels), window);
        },
    )
    .size(px(side))
    .flex_none()
}

impl Main {
    fn library_views(&self) -> Vec<View> {
        let active = self.sources.active();
        library_views(
            self.offers_catalog_views(),
            active.as_ref().is_some_and(|p| p.has_playlists()),
            active.as_ref().is_some_and(|p| p.has_moods()),
            self.settings.show_recently_added,
        )
    }

    pub(super) fn view_offered(&self, view: View) -> bool {
        // Search and Now Playing have separate entry points, with no list to reload.
        matches!(view, View::Home | View::History) || self.library_views().contains(&view)
    }

    pub(super) fn remove_source_pins(&mut self, source: &SourceId, cx: &mut Context<Self>) {
        let pins = &mut self.settings.playlist_pins;
        let count = pins.len();
        pins.retain(|p| &p.source != source);
        if pins.len() != count {
            self.save_settings(cx);
        }
    }

    pub(super) fn unpin(&mut self, id: &PlaylistId, cx: &mut Context<Self>) {
        self.settings.playlist_pins.retain(|pin| !pin.matches(id));
        self.save_settings(cx);
        cx.notify();
    }

    pub(super) fn pin_button(&self, playlist: &Playlist, cx: &mut Context<Self>) -> Stateful<Div> {
        let id = playlist.id.clone();
        let name = playlist.name.clone();
        let pinned = self.settings.playlist_pins.iter().any(|p| p.matches(&id));
        div()
            .id("pin-playlist")
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .text_color(dim())
            .child("PLAYLIST")
            .child(icon(Nav::Pin, self.settings.theme, 15.))
            .child(if pinned { "Unpin" } else { "Pin to sidebar" })
            .cursor_pointer()
            .hover(|s| s.text_color(self.accent))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.settings.playlist_pins.iter().any(|p| p.matches(&id)) {
                    this.unpin(&id, cx);
                } else {
                    this.settings.playlist_pins.push(config::PlaylistPin {
                        source: id.source().clone(),
                        id: id.as_str().to_owned(),
                        name: name.clone(),
                    });
                    this.save_settings(cx);
                    cx.notify();
                }
            }))
    }

    fn pins(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let rail = self.settings.sidebar == SidebarMode::Rail;
        let mut rows = Vec::new();
        for (ix, pin) in self
            .settings
            .playlist_pins
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                Some(&p.source) == self.sources.active_id()
                    || (p.source.as_str() == crate::buckets::BUCKET_SOURCE_ID
                        && self.buckets.get(&p.id).is_some())
            })
        {
            if rows.is_empty() {
                rows.push(
                    div()
                        .my_2()
                        .mx_2()
                        .h(px(1.))
                        .flex_none()
                        .bg(glass_hover())
                        .into_any_element(),
                );
                if !rail {
                    rows.push(
                        div()
                            .px_2()
                            .pb_1()
                            .text_xs()
                            .text_color(dim())
                            .child("Pinned")
                            .into_any_element(),
                    );
                }
            }
            let id = PlaylistId::new(pin.source.clone(), pin.id.clone());
            let remove = id.clone();
            let glyph = pin
                .name
                .chars()
                .find(|c| !c.is_whitespace())
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "P".into());
            rows.push(
                div()
                    .id(("pinned-playlist", ix))
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(34.))
                    .flex_none()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|d| d.bg(glass_hover()))
                    .when(rail, |d| {
                        d.justify_center().child(
                            div()
                                .size(px(24.))
                                .rounded_md()
                                .bg(glass())
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .child(glyph),
                        )
                    })
                    .when(!rail, |d| {
                        d.px_2()
                            .child(icon(Nav::Playlists, self.settings.theme, 18.))
                            .child(div().text_sm().truncate().child(pin.name.clone()))
                    })
                    .tooltip(tip(format!("{} · Right-click to unpin", pin.name)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _, _, cx| this.unpin(&remove, cx)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select(View::Playlists, cx);
                        this.open(Open::Playlist(id.clone()), cx);
                    }))
                    .into_any_element(),
            );
        }
        rows
    }

    pub(super) fn show_history(&mut self, cx: &mut Context<Self>) {
        self.list_seq += 1;
        let shelves = self
            .sources
            .active_id()
            .and_then(|id| self.history.get(id))
            .map(History::shelves)
            .unwrap_or_default();
        self.status = if shelves.is_empty() {
            "Play a song or open a playlist to see it here".into()
        } else {
            "This session".into()
        };
        self.list_title = "History".into();
        self.list = List::Shelves(shelves);
        self.home_scroll = gpui::ScrollHandle::new();
        self.shelf_scrolls.clear();
        cx.notify();
    }

    /// Reuse the ordered queue, even for transient mixes. Edits by position must
    /// use a fresh copy opened from the library, never a playback snapshot.
    pub(super) fn return_to_playlist(&mut self, cx: &mut Context<Self>) {
        let Some((playlist, tracks)) = self.queue.origin() else {
            return;
        };
        let mut playlist = playlist.clone();
        let is_bucket = crate::buckets::is_bucket(&playlist.id);
        let tracks = tracks.to_vec();
        if !is_bucket && !self.use_source(playlist.id.source(), cx) {
            return;
        }
        let index = self.queue.origin_index();
        self.select(View::Playlists, cx);
        if is_bucket {
            self.album_page = true;
            self.delete_armed = None;
            if let Some(bucket) = self.buckets.get(playlist.id.as_str()).cloned() {
                let (live_playlist, live_tracks) = bucket.resolve_entries();
                self.detail = Detail::playlist(live_playlist, live_tracks);
            } else {
                playlist.editable = false;
                self.detail = Detail::playlist(playlist, tracks);
            }
        } else {
            playlist.editable = false;
            self.album_page = true;
            self.delete_armed = None;
            self.detail = Detail::playlist(playlist, tracks);
        }
        if let Some(index) = index {
            self.track_scroll.scroll_to_item(index, gpui::ScrollStrategy::Center);
        }
        cx.notify();
    }

    fn nav_button(
        &self,
        id: impl Into<gpui::ElementId>,
        glyph: Nav,
        label: impl Into<SharedString>,
        selected: bool,
    ) -> Stateful<Div> {
        let label = label.into();
        let rail = self.settings.sidebar == SidebarMode::Rail;
        let active = selected && self.settings_pane.is_none();
        let is_s98 = self.settings.theme == Theme::Stereo98;
        div()
            .id(id)
            .relative()
            .h(px(if is_s98 && rail { 38. } else { 34. }))
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .when(!is_s98, |d| d.rounded_md())
            .text_sm()
            .text_color(text())
            .cursor_pointer()
            .when(!is_s98, |d| d.hover(|s| s.bg(glass_hover())))
            .when(is_s98 && !active, |d| d.hover(|s| s.bg(rgb(super::stereo98::FACE_HOVER))))
            .when(rail, |d| d.justify_center())
            .when(active && !is_s98, |d| {
                d.bg(glass()).child(
                    div()
                        .absolute()
                        .left_0()
                        .w(px(3.))
                        .h(px(16.))
                        .rounded_full()
                        .bg(self.accent),
                )
            })
            .when(active && is_s98, |d| {
                d.bg(rgb(super::stereo98::LIGHT))
                    .font_weight(FontWeight::BOLD)
                    .child(super::stereo98::bevel_overlay(true))
                    .child(super::stereo98::focus_rect_inset(3.))
            })
            .child(icon(
                glyph,
                self.settings.theme,
                if rail { if is_s98 { 24. } else { 20. } } else { if is_s98 { 20. } else { 18. } },
            ))
            .when(!rail, |d| {
                d.child(div().flex_1().min_w(px(0.)).truncate().child(label.clone()))
            })
    }

    fn nav_view(&self, view: View, cx: &mut Context<Self>) -> Stateful<Div> {
        let (label, glyph) = view.entry();
        self.nav_button(label, glyph, label, self.view == view)
            .tooltip(tip(label))
            .on_click(cx.listener(move |this, _, window, cx| match view {
                View::NowPlaying => this.show_now_playing(cx),
                View::Search => this.on_focus_search(&FocusSearch, window, cx),
                _ => this.select(view, cx),
            }))
    }

    pub(super) fn sidebar(&self, cx: &mut Context<Self>) -> Div {
        let rail = self.settings.sidebar == SidebarMode::Rail;
        let provider = self.sources.active();
        let source = self
            .sources
            .active_label(self.settings.show_source_name)
            .unwrap_or_else(|| "Sources".into());
        let radio = self.queue.current().filter(|t| {
            provider
                .as_ref()
                .is_some_and(|p| p.has_radio() && p.id() == t.id.source())
        });
        let origin = self
            .queue
            .origin()
            .map(|(p, _)| p)
            .filter(|p| {
                self.sources.provider(p.id.source()).is_some()
                    || (crate::buckets::is_bucket(&p.id)
                        && self.buckets.get(p.id.as_str()).is_some())
            });
        let nav = div()
            .id("sidebar-pages")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .track_scroll(&self.sidebar_scroll)
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(self.nav_view(View::Home, cx))
            .when(rail, |d| d.child(self.nav_view(View::Search, cx)))
            .child(self.nav_view(View::History, cx))
            .child(self.nav_view(View::NowPlaying, cx))
            .when_some(origin, |d, playlist| {
                d.child(
                    self.nav_button(
                        "playing-playlist",
                        Nav::Origin,
                        playlist.name.clone(),
                        false,
                    )
                    .tooltip(tip(format!("Return to playlist · {}", playlist.name)))
                    .on_click(cx.listener(|this, _, _, cx| this.return_to_playlist(cx))),
                )
            })
            .child(if stereo98() {
                div().my_2().mx_1().flex_none().child(super::stereo98::groove())
            } else {
                div().my_2().mx_2().h(px(1.)).flex_none().bg(glass_hover())
            })
            .when(!rail, |d| {
                d.child(
                    div()
                        .px_2()
                        .pb_1()
                        .text_xs()
                        .text_color(dim())
                        .child("Library"),
                )
            })
            .children(
                self.library_views()
                    .into_iter()
                    .map(|view| self.nav_view(view, cx)),
            )
            .when_some(radio, |d, track| {
                let seed = crate::provider::RadioSeed::Track(track.id.clone());
                d.child(
                    self.nav_button("track-radio", Nav::Radio, "Start radio", false)
                        .tooltip(tip(format!("Start radio from {}", track.title)))
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.start_radio(seed.clone(), cx)),
                        ),
                )
            })
            .children(self.pins(cx));
        let sources = self
            .nav_button(
                "source",
                Nav::Sources,
                source.clone(),
                self.source_menu_open,
            )
            .tooltip(tip(format!("Switch source · {source}")))
            .when(!rail, |d| d.child(div().text_color(dim()).child("▾")))
            .on_hover(cx.listener(|this, hovered: &bool, _, _| this.on_source_button = *hovered))
            .on_click(cx.listener(|this, _, _, cx| {
                if this.source_menu_open {
                    this.close_source_menu();
                } else {
                    this.source_menu_open = true;
                }
                cx.notify();
            }));
        div()
            .relative()
            .w(px(self.sidebar_width()))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .p_2()
            .gap_1()
            .when(stereo98(), |d| {
                let toggle = if rail { Nav::Expand } else { Nav::Collapse };
                let label = if rail { "Expand sidebar" } else { "Collapse sidebar" };
                d.bg(rgb(super::stereo98::FACE))
                    .m(px(4.))
                    .h(gpui::relative(1.))
                    .child(super::stereo98::bevel_overlay(false))
                    .child(
                        self.nav_button("stereo98-sidebar-toggle", toggle, label, false)
                            .tooltip(tip(label))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
                    )
                    .child(div().my_1().mx_1().flex_none().child(super::stereo98::groove()))
            })
            .when(aero(), |d| d.bg(surface(SIDEBAR)))
            .when(!rail, |d| d.child(div().pb_1().child(self.search.clone())))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .child(nav)
                    .child(self.scrollbar_overlay(
                        "sidebar-sb",
                        self.sidebar_scroll.clone(),
                        cx,
                    )),
            )
            .child(if stereo98() {
                div().my_1().mx_1().flex_none().child(super::stereo98::groove())
            } else {
                div().h(px(1.)).mx_2().flex_none().bg(glass_hover())
            })
            .when_some(self.update.as_ref(), |d, release| {
                let label = if self.updating {
                    "Downloading…".to_owned()
                } else {
                    format!("Update to {}", release.version)
                };
                d.child(
                    self.nav_button("update", Nav::New, label.clone(), false)
                        .text_color(self.accent)
                        .tooltip(tip(label))
                        .on_click(cx.listener(|this, _, _, cx| this.install_update(cx))),
                )
                .when(!rail && !self.update_note.is_empty(), |d| {
                    d.child(div().px_2().text_xs().text_color(dim()).child(self.update_note.clone()))
                })
            })
            .child(
                self.nav_button("settings", Nav::Settings, "Settings", false)
                    .tooltip(tip("Settings"))
                    .when(self.settings_pane.is_some(), |d| d.bg(glass()))
                    .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx))),
            )
            .child(
                div()
                    .relative()
                    .flex_none()
                    .child(sources)
                    .when(self.source_menu_open, |d| {
                        d.child(
                            deferred(
                                anchored()
                                    .offset(point(px(0.), px(34.)))
                                    .snap_to_window_with_margin(px(8.))
                                    .child(self.source_menu(cx)),
                            )
                            .with_priority(1),
                        )
                    }),
            )
    }
}
