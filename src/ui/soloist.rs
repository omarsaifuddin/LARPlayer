//! Songs played by Spotify's own player, Soloist, and the screen that sets it up.
use super::*;
use crate::soloist::{self, Player, Stage, State};

/// How long before a song's end Soloist hears what follows it. It can't be made to forget a
/// song, so this leaves the queue time to change.
const FOLLOW_MS: u64 = 10_000;

/// Spotify's player, running for one account.
pub(super) struct Soloist {
    source: SourceId,
    player: Player,
}

impl Soloist {
    pub(super) fn player(&self) -> &Player {
        &self.player
    }

    fn failed(&self) -> bool {
        matches!(self.player.stage(), Stage::Failed(_))
    }
}

/// The screen that sets it up for an account.
pub(super) struct SoloistSetup {
    source: SourceId,
    key: Entity<TextInput>,
    error: Option<SharedString>,
    /// Once it's been started from here, how far it had got when this was last drawn.
    stage: Option<Stage>,
}

/// What the program is doing, or needs done, before it can play.
fn waiting(stage: &Stage) -> Option<&'static str> {
    match stage {
        Stage::Starting => Some("Starting Spotify's player…"),
        Stage::Downloading => Some("Downloading Spotify's player…"),
        Stage::SigningIn => Some("Signing in to Spotify's player…"),
        Stage::Choose => Some("Pick LARPlayer from the devices in your Spotify app, on this network"),
        Stage::Ready | Stage::Failed(_) => None,
    }
}

impl Main {
    // ---- Playing ----

    /// Spotify's player for an account that's set up to use it, started if it isn't running.
    pub(super) fn soloist_for(&mut self, source: &SourceId) -> Option<&Player> {
        let running = self.soloist.as_ref().filter(|it| it.source == *source && !it.failed());
        // The first time, it's signed in a moment before that's been written down.
        let signed_in = running.is_some_and(|it| it.player.stage() == Stage::Ready);
        if !signed_in && !soloist::ready(source) {
            return None;
        }
        if running.is_none() && !self.start_soloist(source, None) {
            return None;
        }
        self.soloist.as_ref().map(Soloist::player)
    }

    fn start_soloist(&mut self, source: &SourceId, key: Option<String>) -> bool {
        let Some(provider) = self.sources.provider(source) else { return false };
        let sign_in = Arc::new(move |port| provider.sign_in_player(port));
        let player = Player::start(source, key, sign_in, self.settings.volume);
        self.soloist = Some(Soloist { source: source.clone(), player });
        true
    }

    /// Follows the song Spotify's player is on.
    pub(super) fn tick_soloist(&mut self, cx: &mut Context<Self>) {
        let (Some(it), Some(song)) = (&self.soloist, self.queue.current().cloned()) else {
            self.remote = false;
            return;
        };
        match it.player.state() {
            None | Some(State::Loading) => self.listening.last = None,
            Some(State::Started) => {
                if self.loading.take().is_some() {
                    return self.track_started(song, cx);
                }
                let (at, playing) = it.player.position();
                if !playing {
                    self.listening.last = None;
                    return;
                }
                self.record_progress(&song, at, cx);
                if song.duration > 0 {
                    let remaining = (song.duration as u64 * 1000).saturating_sub(at.as_millis() as u64);
                    if remaining < PREFETCH_MS {
                        self.prefetch_next(cx);
                    }
                    if remaining < FOLLOW_MS && let Some(it) = &self.soloist {
                        let next = self.queue.peek_next(true).filter(|next| *next.id.source() == it.source);
                        it.player.follow(next.map(|next| (next.id.as_str(), length(next))));
                    }
                } else if at.as_millis() >= 5_000 {
                    self.prefetch_next(cx);
                }
            }
            Some(State::Next(id)) => match self.queue.next(true) {
                Some(next) if next.id.as_str() == id && next.id.source() == song.id.source() => {
                    self.track_started(next, cx)
                }
                other => self.play_song(other, cx), // the queue changed after it was told
            },
            Some(State::Over) => {
                let next = self.queue.next(true);
                self.play_or_next_album(next, Some(song.album_id.clone()), cx);
            }
            Some(State::Failed(why)) => {
                // If it's the program that failed rather than the song, a new key may help.
                self.soloist_offer = it.failed().then(|| it.source.clone());
                self.remote = false;
                self.loading = None;
                self.play_error = Some(why.into());
                cx.notify();
            }
        }
    }

    /// What the song is waiting for, while Spotify's player can't play it yet.
    pub(super) fn soloist_note(&self) -> Option<&'static str> {
        let it = self.soloist.as_ref().filter(|_| self.remote && self.loading.is_some())?;
        waiting(&it.player.stage())
    }

    // ---- Setting it up ----

    pub(super) fn show_soloist_setup(&mut self, source: SourceId, window: &mut Window, cx: &mut Context<Self>) {
        let key = cx.new(|cx| TextInput::new("", true, cx));
        cx.subscribe(&key, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Submit) {
                this.connect_soloist(cx);
            }
        })
        .detach();
        window.focus(&key.focus_handle(cx), cx);
        self.soloist_setup = Some(SoloistSetup { source, key, error: None, stage: None });
        cx.notify();
    }

    fn connect_soloist(&mut self, cx: &mut Context<Self>) {
        let Some(setup) = &mut self.soloist_setup else { return };
        if setup.stage.is_some() {
            return;
        }
        let key = soloist::key(setup.key.read(cx).text());
        setup.error = match &key {
            Some(_) => None,
            None => Some("Paste the whole key from Spotify's page. It has no spaces.".into()),
        };
        if key.is_some() {
            setup.key.update(cx, |input, cx| input.set_text("", cx));
            setup.stage = Some(Stage::Starting);
            let source = setup.source.clone();
            if self.remote {
                self.stop(cx);
            }
            self.start_soloist(&source, key);
        }
        cx.notify();
    }

    /// Follows the program while the set-up screen waits for it.
    pub(super) fn tick_soloist_setup(&mut self, cx: &mut Context<Self>) {
        let (Some(setup), Some(it)) = (&mut self.soloist_setup, &self.soloist) else { return };
        let stage = it.player.stage();
        if setup.stage.as_ref().is_none_or(|shown| *shown == stage) {
            return;
        }
        match stage {
            Stage::Ready => {
                self.soloist_setup = None;
                // The song Spotify wouldn't let play before.
                let refused = self.queue.current().filter(|song| *song.id.source() == it.source).cloned();
                if refused.is_some() && self.play_error.is_some() {
                    self.play_song(refused, cx);
                }
            }
            Stage::Failed(why) => {
                setup.stage = None;
                setup.error = Some(format!("{why}. Check the key and your connection, then try again.").into());
            }
            stage => setup.stage = Some(stage),
        }
        cx.notify();
    }

    fn close_soloist_setup(&mut self, cx: &mut Context<Self>) {
        // Half done, what it has kept is no use.
        if let Some(setup) = self.soloist_setup.take()
            && !soloist::ready(&setup.source)
        {
            self.forget_soloist(&setup.source, cx);
        }
        cx.notify();
    }

    /// Ends the program and deletes what it kept for an account.
    fn forget_soloist(&mut self, source: &SourceId, cx: &mut Context<Self>) {
        self.drop_soloist(source, cx);
        soloist::forget(source);
    }

    /// Ends the program if it's running for this account.
    pub(super) fn drop_soloist(&mut self, source: &SourceId, cx: &mut Context<Self>) {
        if self.soloist.as_ref().is_some_and(|it| it.source == *source) {
            if self.remote {
                self.stop(cx);
            }
            self.soloist = None;
        }
    }

    pub(super) fn soloist_setup_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(setup) = &self.soloist_setup else {
            return div().into_any_element();
        };
        let ready = soloist::ready(&setup.source);
        let accent = self.accent;
        let link = |id: &'static str, label: &'static str, url: &'static str| {
            div()
                .id(id)
                .text_xs()
                .text_color(dim())
                .underline()
                .cursor_pointer()
                .hover(move |s| s.text_color(accent))
                .child(label)
                .on_click(move |_, _, cx| cx.open_url(url))
        };
        let panel = div()
            .w(px(460.))
            .p_6()
            .rounded_lg()
            .bg(panel())
            .border_1()
            .border_color(glass_hover())
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_2xl().font_weight(weight(FontWeight::BOLD, true)).child("Spotify's own player"));
        let panel = if let Some(stage) = &setup.stage {
            panel.child(div().text_color(dim()).children(waiting(stage))).child(div().flex().child(button(
                "soloist-cancel",
                "Cancel",
                cx.listener(|this, _, _, cx| this.close_soloist_setup(cx)),
            )))
        } else {
            panel
                .child(div().text_color(dim()).child(if ready {
                    "This account's songs play through Soloist, Spotify's own background player. If Spotify \
                     turned your key down, paste a new one here."
                } else {
                    "Spotify doesn't let every account play songs in other apps. If yours can't, Soloist, \
                     Spotify's own background player, can play them while you go on using LARPlayer. It \
                     needs Spotify Premium."
                }))
                .child(div().flex().flex_col().items_start().gap_1().child(
                    div().text_xs().text_color(dim()).child("1. Get a key from Spotify. It's yours alone, so don't share it."),
                ).child(button(
                    "soloist-key-page",
                    "Open Spotify's key page",
                    |_, _, cx| cx.open_url(soloist::KEY_PAGE),
                )))
                .child(field("2. Paste it here", setup.key.clone()))
                .when_some(setup.error.clone(), |d, error| d.child(div().text_color(accent).child(error)))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(button(
                            "soloist-connect",
                            if ready { "Use this key" } else { "Download and connect" },
                            cx.listener(|this, _, _, cx| this.connect_soloist(cx)),
                        ))
                        .when(ready, |d| {
                            d.child(button(
                                "soloist-forget",
                                "Stop using Soloist",
                                cx.listener(|this, _, _, cx| {
                                    if let Some(setup) = this.soloist_setup.take() {
                                        this.forget_soloist(&setup.source, cx);
                                    }
                                    cx.notify();
                                }),
                            ))
                        })
                        .child(button(
                            "soloist-cancel",
                            if ready { "Back" } else { "Cancel" },
                            cx.listener(|this, _, _, cx| this.close_soloist_setup(cx)),
                        )),
                )
                .child(div().text_xs().text_color(dim()).child(
                    "LARPlayer downloads Soloist from Spotify and hands it your key. While LARPlayer is \
                     open, your Spotify apps list it as a device. If you're asked whether Soloist may use \
                     the network, that's only for picking LARPlayer from another device.",
                ))
                .child(div().flex().child(link("soloist-terms", "Spotify's terms", soloist::TERMS)))
        };
        div().flex_1().flex().items_center().justify_center().child(panel).into_any_element()
    }
}

pub(super) fn length(song: &Track) -> Duration {
    Duration::from_secs(song.duration.into())
}
