//! Spotify's own player, Soloist, for accounts Spotify won't give song keys to.
//!
//! Soloist is a program Spotify publishes that plays through the speakers by itself and takes
//! commands over a local WebSocket. LARPlayer doesn't come with it: once someone asks for it and
//! pastes the key Spotify gave them, it's downloaded from Spotify, signed in as their account
//! and run for as long as LARPlayer is. What it does that its documentation leaves out (its
//! volume jumping as a song starts, what a resume needs) was learnt from Sonora's `soloist` crate.

use std::collections::VecDeque;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail, ensure};
use futures::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

use crate::config;
use crate::provider::SourceId;

/// Where Spotify gives an account its key.
pub const KEY_PAGE: &str = "https://developer.spotify.com/dashboard/soloist";
/// The terms Spotify offers the program under.
pub const TERMS: &str = "https://www.spotify.com/legal/end-user-agreement/";
/// What Spotify's apps list this player as.
pub const DEVICE: &str = "LARPlayer";

const DOWNLOADS: &str = "https://soloist-builds.spotifycdn.com";
/// Several times the size of any build so far.
const ARCHIVE_LIMIT: u64 = 100 << 20;
/// A build stops working 90 days after it was made, so one this old is replaced.
const OLD: Duration = Duration::from_secs(60 * 24 * 60 * 60);
/// How long the program may take to start.
const START: Duration = Duration::from_secs(20);
/// How long it may take to bring back its own sign-in before it's given a new one.
const RESTORE: Duration = Duration::from_secs(8);
/// How long it may stay signed out before someone's asked to pick it in a Spotify app.
const SIGN_IN: Duration = Duration::from_secs(45);
/// How long a song may take to start.
const PATIENCE: Duration = Duration::from_secs(15);
/// How far from its end a song can be when Soloist moves on: it can leave a few seconds early.
const ENDING: Duration = Duration::from_secs(6);
/// How long after a song starts what Soloist says can still be about the one before, and its
/// volume can still jump to full.
const SETTLING: Duration = Duration::from_secs(5);
/// How long after it's told to stop it can still start the song it was loading.
const HUSH: Duration = Duration::from_secs(10);
/// How far past its end a song runs before it's called over with nothing said.
const OVERRUN: Duration = Duration::from_secs(10);
/// The clock ticks twice a second, so after a gap like this the computer was asleep.
const ASLEEP: Duration = Duration::from_secs(5);
/// How long before it's worth looking for a newer build again.
const LOOK_AGAIN: Duration = Duration::from_secs(24 * 60 * 60);

const TRACK: &str = "spotify:track:";
const GONE: &str = "Spotify's player stopped";

/// How far the program has got.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Stage {
    #[default]
    Starting,
    Downloading,
    SigningIn,
    /// It couldn't be signed in from here, so it waits to be picked in a Spotify app.
    Choose,
    Ready,
    Failed(String),
}

/// How far the song has got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Loading,
    Started,
    /// Soloist went on to the song queued after it, whose id this is. Said once.
    Next(String),
    Over,
    Failed(String),
}

/// Signs the player listening on a local port in as the account.
pub type SignIn = Arc<dyn Fn(u16) -> Result<()> + Send + Sync>;

/// Held while the program runs. Two can't share an account's folder, so a new one waits for
/// the last to end.
static RUNNING: Mutex<()> = Mutex::new(());

/// Whether Spotify makes the program for this computer.
pub fn supported() -> bool {
    archive().is_some()
}

/// Whether the account has been set up to play through it.
pub fn ready(source: &SourceId) -> bool {
    account(source).join("ready").is_file()
}

/// A pasted key, if it can be one: Soloist takes up to 4096 printable characters.
pub fn key(text: &str) -> Option<String> {
    let key = text.trim();
    let fits = (1..=4096).contains(&key.len()) && key.bytes().all(|byte| byte.is_ascii_graphic());
    fits.then(|| key.to_owned())
}

/// Deletes an account's key and sign-in, and the program along with the last account's, in the
/// background. Its player has to be dropped too.
pub fn forget(source: &SourceId) {
    let (home, account) = (home(), account(source));
    if !account.exists() {
        return;
    }
    std::thread::spawn(move || {
        // The program could write to the folder until it has ended. Another account's can run
        // on, so this doesn't wait for good.
        let _ended = (0..100).find_map(|_| {
            let ended = RUNNING.try_lock().ok();
            if ended.is_none() {
                std::thread::sleep(Duration::from_millis(100));
            }
            ended
        });
        if let Err(error) = forget_in(&home, &account) {
            eprintln!("spotify's player: cannot delete {}: {error}", account.display());
        }
    });
}

fn forget_in(home: &Path, account: &Path) -> io::Result<()> {
    let program = [home.join("program"), home.join("new")];
    let mut entries = std::fs::read_dir(home)?.flatten().map(|entry| entry.path());
    let others = entries.any(|entry| entry != account && !program.contains(&entry));
    gone(if others { account } else { home })
}

/// The running program. Dropping this ends it.
pub struct Player {
    shared: Arc<Shared>,
}

struct Shared {
    deck: Mutex<Deck>,
    wake: Notify,
    pid: std::sync::atomic::AtomicU32,
}

impl Shared {
    fn deck(&self) -> MutexGuard<'_, Deck> {
        self.deck.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Player {
    /// Starts the program for an account in the background, downloading it first if need be.
    /// A `key` replaces the one it kept from last time.
    pub fn start(source: &SourceId, key: Option<String>, sign_in: SignIn, volume: f32) -> Self {
        let deck = Deck { volume: percent(volume), ..Deck::default() };
        let shared = Arc::new(Shared {
            deck: Mutex::new(deck),
            wake: Notify::new(),
            pid: std::sync::atomic::AtomicU32::new(0),
        });
        let (theirs, data) = (shared.clone(), account(source));
        let thread = std::thread::Builder::new().name("soloist".into()).spawn(move || {
            if let Err(error) = run(&theirs, &data, key, sign_in) {
                theirs.deck().broke(format!("{error:#}"));
            }
        });
        if let Err(error) = thread {
            shared.deck().broke(error.to_string());
        }
        Self { shared }
    }

    fn order<R>(&self, give: impl FnOnce(&mut Deck, Instant) -> R) -> R {
        let answer = give(&mut self.shared.deck(), Instant::now());
        self.shared.wake.notify_one();
        answer
    }

    /// Plays a song by its Spotify id, in place of whatever's playing.
    pub fn play(&self, id: &str, length: Duration) {
        self.order(|deck, now| deck.play(format!("{TRACK}{id}"), length, now));
    }

    /// Has a song follow the current one without a gap, in place of any other asked for before.
    pub fn follow(&self, next: Option<(&str, Duration)>) {
        self.order(|deck, _| deck.follow(next.map(|(id, length)| (format!("{TRACK}{id}"), length))));
    }

    pub fn pause(&self) {
        self.order(Deck::pause);
    }

    pub fn resume(&self) {
        self.order(Deck::resume);
    }

    pub fn seek(&self, to: Duration) {
        self.order(|deck, now| deck.seek(to, now));
    }

    pub fn stop(&self) {
        self.order(Deck::stop);
    }

    /// `level` is the volume slider's.
    pub fn set_volume(&self, level: f32) {
        self.order(|deck, _| deck.volume = percent(level));
    }

    pub fn stage(&self) -> Stage {
        self.shared.deck().stage.clone()
    }

    /// How the current song is doing, or `None` with no song.
    pub fn state(&self) -> Option<State> {
        self.shared.deck().state()
    }

    /// Where the song is, and whether it's playing.
    pub fn position(&self) -> (Duration, bool) {
        self.shared.deck().position(Instant::now())
    }

    /// Running child process id of Spotify's player, if any.
    pub fn pid(&self) -> Option<u32> {
        let id = self.shared.pid.load(std::sync::atomic::Ordering::Relaxed);
        (id != 0).then_some(id)
    }

    /// Current Soloist volume percent (`0..=100`).
    pub fn volume_percent(&self) -> u8 {
        let deck = self.shared.deck();
        deck.volume_actual.unwrap_or(deck.volume)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.order(|deck, _| deck.closed = true);
    }
}

/// The volume at which Soloist is as loud as LARPlayer's own player with its slider at `level`.
/// LARPlayer's loudness is the cube of the level. Soloist's, as measured, falls by half a
/// decibel with each percent.
fn percent(level: f32) -> u8 {
    if level <= 0. {
        return 0;
    }
    ((1. + 1.2 * level.min(1.).log10()) * 100.).round().max(1.) as u8
}

// ---- What Soloist is asked, and what its answers mean ----

/// What Soloist says it's doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Idle,
    Playing,
    Paused,
    Buffering,
}

impl Status {
    fn read(status: &Value) -> Option<Self> {
        match status.as_str()? {
            "idle" => Some(Self::Idle),
            "playing" => Some(Self::Playing),
            "paused" => Some(Self::Paused),
            "buffering" => Some(Self::Buffering),
            _ => None,
        }
    }

    /// Playing, or about to.
    fn going(self) -> bool {
        matches!(self, Self::Playing | Self::Buffering)
    }
}

/// The commands whose answers matter.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sent {
    Start,
    Seek,
    Other,
}

struct Song {
    uri: String,
    /// What Soloist calls it: the copy it plays in the account's country can have another uri.
    heard: String,
    state: State,
    /// Whether it should be playing rather than paused, and what Soloist says it's doing.
    wanted: bool,
    status: Status,
    /// Soloist is on something else, so what it says isn't about this song. If the song's still
    /// wanted, that's because it's skipping to the one that follows.
    away: bool,
    length: Duration,
    /// Where it's to start.
    from: Duration,
    /// Where it was at `since`, and how fast it goes on from there while it's playing.
    position: Duration,
    since: Instant,
    speed: f64,
    /// When Soloist was asked for it, whether it agreed, and whether it has named a song since
    /// that can be this one.
    asked: Option<Instant>,
    agreed: bool,
    named: bool,
    began: Instant,
    /// Soloist has moved to another place in it, so it's surely on it.
    sought: bool,
}

impl Song {
    fn new(uri: String, length: Duration, from: Duration, now: Instant) -> Self {
        Self {
            heard: uri.clone(),
            uri,
            state: State::Loading,
            wanted: true,
            status: Status::Idle,
            away: false,
            length,
            from,
            position: from,
            since: now,
            speed: 1.,
            asked: None,
            agreed: false,
            named: false,
            began: now,
            sought: false,
        }
    }

    fn at(&self, now: Instant) -> Duration {
        let speed = if self.status == Status::Playing { self.speed } else { 0. };
        self.position + now.duration_since(self.since).mul_f64(speed)
    }

    fn place(&mut self, at: Duration, now: Instant) {
        (self.position, self.since) = (at, now);
    }

    /// Its clock goes by the status, so it's read before that changes.
    fn turn(&mut self, status: Status, now: Instant) {
        self.place(self.at(now), now);
        self.status = status;
    }

    /// Soloist is on it.
    fn here(&self) -> bool {
        self.state == State::Started && !self.away
    }

    /// Past the first moments, when what's known about it can still be the song before's.
    fn settled(&self, now: Instant) -> bool {
        self.sought || now.duration_since(self.began) >= SETTLING.min(self.length / 2)
    }

    fn ending(&self, now: Instant) -> bool {
        self.state == State::Started && self.settled(now) && self.at(now) + ENDING >= self.length
    }
}

#[derive(Default)]
struct Deck {
    stage: Stage,
    closed: bool,
    signed_in: bool,
    /// Whether the account is playing on this player rather than on another device.
    active: bool,
    song: Option<Song>,
    /// The song waiting in Soloist's queue to follow this one, and its length.
    next: Option<(String, Duration)>,
    /// Songs still in its queue that aren't wanted any more. They can't be taken out, so
    /// they're skipped as they come up.
    stale: usize,
    /// It has gone on to `song` by itself, and nobody's been told.
    went_on: bool,
    /// The last song it named, and that one's length.
    last: Option<(String, Option<Duration>)>,
    /// From 0 to 100: what the volume should be, and what it is as far as anyone knows.
    volume: u8,
    volume_there: Option<u8>,
    volume_actual: Option<u8>,
    out: Vec<Value>,
    /// The commands it hasn't answered. An answer doesn't say which it's for, but they come in
    /// order.
    sent: VecDeque<Sent>,
    /// When it was last told to be quiet.
    hushed: Option<Instant>,
    ticked: Option<Instant>,
}

impl Deck {
    fn state(&mut self) -> Option<State> {
        let song = self.song.as_ref()?;
        if std::mem::take(&mut self.went_on) {
            return Some(State::Next(song.uri.trim_start_matches(TRACK).to_owned()));
        }
        Some(song.state.clone())
    }

    fn position(&self, now: Instant) -> (Duration, bool) {
        self.song.as_ref().map_or((Duration::ZERO, false), |song| {
            (song.at(now).min(song.length), song.state == State::Started && song.wanted)
        })
    }

    // ---- What LARPlayer wants ----

    fn play(&mut self, uri: String, length: Duration, now: Instant) {
        self.drop_next();
        self.went_on = false;
        self.song = Some(Song::new(uri, length, Duration::ZERO, now));
        if let Stage::Failed(why) = &self.stage {
            return self.fail(why.clone(), now);
        }
        self.ask(now);
    }

    fn follow(&mut self, next: Option<(String, Duration)>) {
        let here = self.song.as_ref().filter(|song| song.here());
        let next = next.filter(|(uri, _)| here.is_some_and(|song| song.uri != *uri));
        if self.next == next {
            return;
        }
        self.drop_next();
        if let Some((uri, _)) = &next {
            self.send(Sent::Other, json!({"command": "add_to_queue", "uri": uri}));
        }
        self.next = next;
    }

    fn pause(&mut self, now: Instant) {
        if let Some(song) = self.song.as_mut().filter(|song| song.here()) {
            song.wanted = false;
            song.turn(Status::Paused, now);
            self.send(Sent::Other, json!({"command": "pause"}));
        }
    }

    fn resume(&mut self, now: Instant) {
        let Some(song) = self.song.as_mut().filter(|song| song.state == State::Started) else { return };
        let at = song.at(now);
        if song.away {
            // Something else has played on it since, so it's asked for the song again.
            self.song = Some(Song::new(song.uri.clone(), song.length, at, now));
            return self.ask(now);
        }
        song.wanted = true;
        // It'd first play what was left in its output when it paused. A seek clears that.
        self.seek(at, now);
        self.send(Sent::Other, json!({"command": "play"}));
    }

    fn seek(&mut self, to: Duration, now: Instant) {
        let Some(song) = self.song.as_mut().filter(|song| song.state == State::Started) else { return };
        song.place(to, now);
        if song.here() {
            self.send(Sent::Seek, json!({"command": "seek", "position_ms": to.as_millis() as u64}));
        }
    }

    fn stop(&mut self, now: Instant) {
        self.drop_next();
        self.went_on = false;
        let playing = self.song.take().is_some_and(|song| match song.state {
            State::Loading => song.asked.is_some(),
            // If it's lost to another device, that one plays on.
            State::Started => song.here() || song.wanted,
            _ => false,
        });
        if playing {
            self.quiet(now);
        }
    }

    /// The commands to send.
    fn commands(&mut self) -> Vec<Value> {
        if self.signed_in && self.volume_there != Some(self.volume) {
            self.volume_there = Some(self.volume);
            self.send(Sent::Other, json!({"command": "set_volume", "volume": self.volume}));
        }
        std::mem::take(&mut self.out)
    }

    fn send(&mut self, sent: Sent, mut command: Value) {
        if self.signed_in {
            command["type"] = "command".into();
            self.sent.push_back(sent);
            self.out.push(command);
        }
    }

    /// Asks for the song, or leaves it until Soloist is signed in.
    fn ask(&mut self, now: Instant) {
        if let Some(song) = self.song.as_mut().filter(|_| self.signed_in) {
            (song.asked, song.agreed, song.named) = (Some(now), false, false);
            let uri = song.uri.clone();
            self.send(Sent::Start, json!({"command": "play", "uri": uri}));
        }
    }

    fn drop_next(&mut self) {
        self.stale += usize::from(self.next.take().is_some());
    }

    fn quiet(&mut self, now: Instant) {
        self.hushed = Some(now);
        self.send(Sent::Other, json!({"command": "pause"}));
    }

    /// Has it say where it is and how it's doing. That's its only answer.
    fn look(&mut self) {
        if self.signed_in {
            self.out.push(json!({"type": "command", "command": "get_state"}));
        }
    }

    // ---- What Soloist says ----

    fn message(&mut self, text: &str, now: Instant) {
        let Ok(event) = serde_json::from_str::<Value>(text) else { return };
        let was = self.active;
        self.active = event["is_active"].as_bool().unwrap_or(was);
        if was && !self.active {
            self.lose(now);
        } else if !was && self.active {
            self.starts(now);
        }
        match event["type"].as_str().unwrap_or_default() {
            "auth_state" => self.signed(event["logged_in"] == true, now),
            "command_result" => self.answered(None, now),
            "error" => self.answered(Some(event["message"].as_str().unwrap_or("no reason given")), now),
            "volume_changed" => self.heard_volume(&event["volume"], now),
            // While another device plays, it says what that one's doing.
            _ if !self.active && !self.asked() => {}
            "track_changed" => self.track(&event["item"], true, now),
            "playback_state" => {
                self.track(&event["item"], false, now);
                self.place(&event["position"], now);
                self.status(&event["status"], now);
                self.options(&event["options"]);
                self.heard_volume(&event["volume"], now);
            }
            "playback_changed" => self.status(&event["status"], now),
            "position_sync" => self.place(&event["position"], now),
            "options_changed" => self.options(&event["options"]),
            _ => {}
        }
    }

    /// Whether it has been asked for a song it hasn't started.
    fn asked(&self) -> bool {
        self.song.as_ref().is_some_and(|song| song.state == State::Loading && song.asked.is_some())
    }

    fn signed(&mut self, signed_in: bool, now: Instant) {
        if signed_in == self.signed_in {
            return;
        }
        self.signed_in = signed_in;
        self.sent.clear();
        self.stage = if signed_in { Stage::Ready } else { Stage::SigningIn };
        self.volume_there = None;
        let loading = self.song.as_mut().filter(|song| song.state == State::Loading);
        match (signed_in, loading) {
            (true, Some(_)) => self.ask(now),
            (true, None) => {}
            // It's asked for again once Soloist is back.
            (false, Some(song)) => song.asked = None,
            (false, None) => self.lose(now),
        }
    }

    fn answered(&mut self, error: Option<&str>, now: Instant) {
        match (self.sent.pop_front(), error) {
            // Another song has been asked for since.
            (Some(Sent::Start), _) if self.sent.contains(&Sent::Start) => {}
            (Some(Sent::Start), Some(error)) => self.fail(format!("Spotify's player says: {error}"), now),
            (Some(Sent::Start), None) => {
                if let Some(song) = &mut self.song {
                    song.agreed = true;
                }
                self.starts(now);
                // It doesn't name the song again if that's the one it already had.
                if self.asked() {
                    self.look();
                }
            }
            (Some(Sent::Seek), None) => {
                if let Some(song) = self.song.as_mut().filter(|song| song.here()) {
                    song.sought = true;
                }
            }
            // Where it is now is anyone's guess.
            (Some(Sent::Seek), Some(_)) => self.look(),
            _ => {}
        }
    }

    /// Reads which song it's on. `moved` when it says so because that has just changed.
    fn track(&mut self, item: &Value, moved: bool, now: Instant) {
        let Some(uri) = item["uri"].as_str().filter(|uri| !uri.is_empty()) else { return };
        let length = item["decorations"]["playback"]["duration_ms"].as_f64().map(millis);
        let new = self.last.as_ref().is_none_or(|(last, _)| last != uri);
        self.last = Some((uri.to_owned(), length));
        let Some(song) = &mut self.song else { return };
        match song.state {
            State::Loading => {
                song.named |= song.asked.is_some() && (moved || uri == song.uri);
                self.starts(now);
            }
            State::Started if self.next.as_ref().is_some_and(|(next, _)| next == uri) => {
                let (next, known) = self.next.take().unwrap_or_default();
                self.went_on = true;
                self.song = Some(Song::new(next, known, Duration::ZERO, now));
                self.begin(now);
            }
            State::Started if song.away && !song.wanted => {}
            State::Started if uri == song.heard && !(moved && song.ending(now)) => {
                song.length = length.unwrap_or(song.length);
            }
            // It has said so already: a change comes with a full report.
            State::Started if !new && !moved => {}
            State::Started if !song.settled(now) => self.begin(now),
            State::Started if song.ending(now) => self.over(now),
            // Someone picked another song for this player in a Spotify app. That one plays on.
            State::Started => self.lose(now),
            _ => {}
        }
    }

    /// Takes the song it named as the one it was asked for, whatever it calls that. Until it
    /// has agreed to play it, it can still be on about the one before.
    fn starts(&mut self, now: Instant) {
        if self.active && self.asked() && self.song.as_ref().is_some_and(|song| song.agreed && song.named) {
            self.begin(now);
        }
    }

    /// The song it named last is the one it was asked for, and it's playing it now.
    fn begin(&mut self, now: Instant) {
        let (Some(song), Some((heard, length))) = (&mut self.song, &self.last) else { return };
        (song.state, song.began) = (State::Started, now);
        song.heard.clone_from(heard);
        song.length = length.unwrap_or(song.length);
        let from = song.from;
        song.place(from, now);
        if !from.is_zero() {
            self.seek(from, now);
        }
        self.look();
    }

    /// Reads where it is in the song.
    fn place(&mut self, position: &Value, now: Instant) {
        // Before it has made a seek, it'd say where the song was.
        if self.sent.contains(&Sent::Seek) {
            return;
        }
        let Some(song) = self.song.as_mut().filter(|song| song.here()) else { return };
        let Some(mut at) = position["position_ms"].as_f64().map(millis) else { return };
        let speed = position["speed"].as_f64().unwrap_or(1.).clamp(0., 4.);
        // That's where it was at a given time, by the same clock as ours.
        if let Some(then) = position["timestamp_ms"].as_f64().map(millis)
            && let Some(ago) = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().checked_sub(then)
            && ago < Duration::from_secs(60)
        {
            at += ago.mul_f64(speed);
        }
        // With nothing to follow it, a song that ends goes back to its start and waits there.
        if song.wanted && song.ending(now) && at < Duration::from_secs(1) {
            return self.over(now);
        }
        song.place(at, now);
        song.speed = speed;
    }

    fn status(&mut self, status: &Value, now: Instant) {
        let Some(status) = Status::read(status) else { return };
        match &mut self.song {
            Some(song) if song.here() => {
                let before = song.status;
                if status == before {
                    return;
                }
                song.turn(status, now);
                if status.going() {
                    // Resumed from a Spotify app, or as LARPlayer asked.
                    song.wanted = true;
                    if song.speed == 0. {
                        song.speed = 1.;
                    }
                } else if before.going() {
                    let ended = song.ending(now) || status == Status::Idle && song.settled(now);
                    // If it hasn't ended, it was paused from a Spotify app.
                    if std::mem::take(&mut song.wanted) && ended {
                        self.over(now);
                    }
                }
            }
            Some(song) if matches!(song.state, State::Loading | State::Started) => {}
            _ => {
                let told = self.hushed.is_some_and(|at| now.duration_since(at) < HUSH);
                if status.going() && self.active && told {
                    self.send(Sent::Other, json!({"command": "pause"}));
                }
            }
        }
    }

    fn options(&mut self, options: &Value) {
        // On repeat, a song would never end.
        if options["repeat"].as_str().is_some_and(|repeat| repeat != "off") {
            for command in ["set_repeat_track", "set_repeat_context"] {
                self.send(Sent::Other, json!({"command": command, "enabled": false}));
            }
        }
    }

    fn heard_volume(&mut self, volume: &Value, now: Instant) {
        if let Some(v) = volume.as_f64() {
            self.volume_actual = Some(v.round().clamp(0., 100.) as u8);
        }
        // It goes to full by itself as a song starts, so it's sent LARPlayer's again. Later on,
        // someone has turned it up or down in a Spotify app. One off is only rounding.
        let starting = self.song.as_ref().is_some_and(|song| now.duration_since(song.began) < SETTLING);
        let other = volume.as_f64().is_some_and(|volume| (volume - f64::from(self.volume)).abs() > 1.);
        if starting && other {
            self.volume_there = None;
        }
    }

    /// The song has ended, and it's going on to something nobody asked for.
    fn over(&mut self, now: Instant) {
        let Some(song) = &mut self.song else { return };
        if self.next.is_some() && self.stale > 0 {
            song.away = true;
            self.stale -= 1;
            return self.send(Sent::Other, json!({"command": "skip_next"}));
        }
        song.turn(Status::Paused, now);
        song.state = State::Over;
        self.stale = self.stale.saturating_sub(1);
        self.drop_next();
        self.quiet(now);
    }

    /// Soloist isn't playing the song any more, but could take it up again.
    fn lose(&mut self, now: Instant) {
        if let Some(song) = self.song.as_mut().filter(|song| song.here()) {
            song.turn(Status::Paused, now);
            (song.away, song.wanted) = (true, false);
            self.drop_next();
        }
    }

    fn fail(&mut self, why: String, now: Instant) {
        if let Some(song) = &mut self.song {
            song.state = State::Failed(why);
            self.quiet(now);
        }
    }

    /// The program is gone.
    fn broke(&mut self, why: String) {
        self.signed_in = false;
        self.stage = Stage::Failed(why.clone());
        if let Some(song) = self.song.as_mut().filter(|song| matches!(song.state, State::Loading | State::Started)) {
            song.state = State::Failed(why);
        }
    }

    fn tick(&mut self, now: Instant) {
        let last = self.ticked.replace(now).unwrap_or(now);
        let Some(song) = &mut self.song else { return };
        if now.duration_since(last) > ASLEEP {
            // The song slept too.
            song.place(song.at(last), now);
            song.asked = song.asked.map(|_| now);
            return self.look();
        }
        match song.state {
            State::Loading if song.asked.is_some_and(|at| now.duration_since(at) > PATIENCE) => {
                self.fail("Spotify's player didn't start the song".into(), now);
            }
            State::Started if song.here() && song.at(now) > song.length + OVERRUN => self.over(now),
            _ => {}
        }
    }
}

fn millis(ms: f64) -> Duration {
    Duration::from_millis(ms.max(0.) as u64)
}

// ---- Running the program ----

/// Gets the program ready and keeps it going until it ends or the player's dropped.
fn run(shared: &Shared, data: &Path, key: Option<String>, sign_in: SignIn) -> Result<()> {
    let _running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    ensure!(!shared.deck().closed, "cancelled");
    std::fs::create_dir_all(data).with_context(|| format!("cannot create {}", data.display()))?;
    #[cfg(unix)]
    std::fs::set_permissions(data, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    let program = program(shared)?;
    if let Some(key) = key {
        save_key(&program, data, &key)?;
    }
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let ended = runtime.block_on(drive(shared, &program, data, sign_in));
    // A sign-in that's still going finishes by itself.
    runtime.shutdown_background();
    ended
}

async fn drive(shared: &Shared, program: &Path, data: &Path, sign_in: SignIn) -> Result<()> {
    // Left behind by a run that was cut short, these name a port nobody's on.
    for name in ["ws.port", "ws.addr"] {
        std::fs::remove_file(data.join(name)).ok();
    }
    let volume = shared.deck().volume;
    let mut child = launch(program, data, volume)?;
    shared
        .pid
        .store(child.id().unwrap_or(0), std::sync::atomic::Ordering::Relaxed);
    struct ClearPid<'a>(&'a Shared);
    impl Drop for ClearPid<'_> {
        fn drop(&mut self) {
            self.0.pid.store(0, std::sync::atomic::Ordering::Relaxed);
        }
    }
    let _clear_pid = ClearPid(shared);
    #[cfg(windows)]
    let _leash = leash(&child).inspect_err(|error| eprintln!("spotify's player: {error:#}"));
    // Held here: waiting for the program would close it, which ends the program.
    #[cfg(unix)]
    let _leash = child.stdin.take();
    let log = listen(child.stdout.take().context(GONE)?, child.stderr.take().context(GONE)?);
    let opened = tokio::select! {
        opened = tokio::time::timeout(START, open(data)) => opened,
        status = child.wait() => bail!("Spotify's player stopped as it started ({})", status?),
        () = closed(shared) => {
            #[cfg(unix)]
            stop(_leash, &mut child).await;
            return Ok(());
        }
    };
    let ended = match opened.context("Spotify's player took too long to start") {
        Ok(Ok(socket)) => talk(shared, socket, log, data, sign_in).await,
        Ok(Err(error)) | Err(error) => Err(error),
    };
    #[cfg(unix)]
    stop(_leash, &mut child).await;
    ended
}

/// Closes the leash and gives Soloist a moment to exit cleanly and release its lock.
#[cfg(unix)]
async fn stop(leash: Option<tokio::process::ChildStdin>, child: &mut Child) {
    drop(leash);
    tokio::time::timeout(Duration::from_secs(2), child.wait()).await.ok();
}

/// Waits until LARPlayer has no more use for the program.
async fn closed(shared: &Shared) {
    while !shared.deck().closed {
        shared.wake.notified().await;
    }
}

/// Connects once the program has written down where it's listening.
async fn open(data: &Path) -> Result<WebSocketStream<TcpStream>> {
    loop {
        if let Ok(port) = std::fs::read_to_string(data.join("ws.port"))
            && let Ok(port) = port.trim().parse::<u16>()
            && let Ok(stream) = TcpStream::connect(("127.0.0.1", port)).await
        {
            let url = format!("ws://127.0.0.1:{port}");
            return Ok(tokio_tungstenite::client_async(url, stream).await?.0);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Passes on what the deck wants and what Soloist says, and signs it in when it's signed out.
async fn talk(
    shared: &Shared,
    mut socket: WebSocketStream<TcpStream>,
    mut log: mpsc::UnboundedReceiver<Said>,
    data: &Path,
    sign_in: SignIn,
) -> Result<()> {
    shared.deck().stage = Stage::SigningIn;
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut port = None;
    // Since when it's been signed out, whether it said it can't mend that by itself, and the
    // sign-in it was offered.
    let mut out = Some(Instant::now());
    let mut stuck = false;
    let mut offer: Option<tokio::task::JoinHandle<Result<()>>> = None;
    let mut offered = false;
    loop {
        tokio::select! {
            () = shared.wake.notified() => {}
            _ = tick.tick() => shared.deck().tick(Instant::now()),
            message = socket.next() => match message {
                Some(Ok(Message::Text(text))) => shared.deck().message(&text, Instant::now()),
                Some(Ok(Message::Close(_)) | Err(_)) | None => bail!(GONE),
                Some(Ok(_)) => {}
            },
            said = log.recv() => match said {
                Some(Said::Port(listening)) => port = Some(listening),
                Some(Said::NoSession) => stuck = true,
                Some(Said::Refused) => bail!("Spotify's player couldn't sign in"),
                None => bail!(GONE),
            },
            result = async { offer.as_mut().expect("only polled with one").await }, if offer.is_some() => {
                offer = None;
                if let Err(error) = result? {
                    eprintln!("spotify's player: {error:#}");
                    shared.deck().stage = Stage::Choose;
                }
            }
        }
        if shared.deck().signed_in {
            if out.take().is_some() {
                (stuck, offered) = (false, false);
                std::fs::write(data.join("ready"), [])?;
            }
        } else {
            let since = out.get_or_insert_with(Instant::now).elapsed();
            if let Some(port) = port.filter(|_| !offered && (stuck || since > RESTORE)) {
                offered = true;
                let sign_in = sign_in.clone();
                offer = Some(tokio::task::spawn_blocking(move || sign_in(port)));
            }
            if since > SIGN_IN {
                shared.deck().stage = Stage::Choose;
            }
        }
        let commands = {
            let mut deck = shared.deck();
            if deck.closed {
                return Ok(());
            }
            deck.commands()
        };
        for command in commands {
            socket.send(Message::text(command.to_string())).await.context(GONE)?;
        }
    }
}

/// The lines of the program's log that matter here.
#[derive(Debug, PartialEq, Eq)]
enum Said {
    /// Where it can be signed in from.
    Port(u16),
    /// It has no sign-in of its own.
    NoSession,
    /// Spotify turned its key or its sign-in down.
    Refused,
}

impl Said {
    fn read(line: &str) -> Option<Self> {
        if let Some((_, rest)) = line.split_once("Started ZeroConf service on port ") {
            return rest.split_whitespace().next()?.parse().ok().map(Self::Port);
        }
        if line.contains("No session to restore") {
            return Some(Self::NoSession);
        }
        line.contains("login failed").then_some(Self::Refused)
    }
}

/// Reads the program's logs from both stdout and stderr, which it'd wait on if nobody did.
/// Nothing else in them is kept: they list the computer's network addresses.
fn listen(
    stdout: impl AsyncRead + Send + Unpin + 'static,
    stderr: impl AsyncRead + Send + Unpin + 'static,
) -> mpsc::UnboundedReceiver<Said> {
    let (tell, said) = mpsc::unbounded_channel();
    drain(stdout, tell.clone());
    drain(stderr, tell);
    said
}

fn drain(log: impl AsyncRead + Send + Unpin + 'static, tell: mpsc::UnboundedSender<Said>) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(log).split(b'\n');
        while let Ok(Some(line)) = lines.next_segment().await {
            if let Some(news) = Said::read(&String::from_utf8_lossy(&line)) {
                tell.send(news).ok();
            }
        }
    });
}

fn launch(program: &Path, data: &Path, volume: u8) -> Result<Child> {
    let mut command = leashed(program);
    command
        .args(["--device-name", DEVICE, "--ws", "127.0.0.1:0", "--verbose"])
        // Spotify asks to be told which app its player is used in.
        .args(["--integrator-name", "LARPlayer"])
        // LARPlayer plays every source as loud as it comes.
        .args(["--volume-normalization", "off", "--cache-size", "512"])
        .arg("--initial-volume")
        .arg(volume.to_string())
        .arg("--data-dir")
        .arg(data)
        .arg("--cache-dir")
        .arg(data.join("cache"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Command::from(command)
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("cannot start {}", program.display()))
}

/// The program, run so that it ends with LARPlayer even when that crashes: a shell ends it when
/// our end of the pipe closes.
#[cfg(unix)]
fn leashed(program: &Path) -> std::process::Command {
    const LEASH: &str = r#"exec 3<&0
"$@" </dev/null 3<&- & player=$!
(read -r _ <&3; kill $player) >/dev/null 2>&1 & watch=$!
wait $player; code=$?
kill $watch 2>/dev/null
exit $code"#;
    let mut command = std::process::Command::new("sh");
    command.args(["-c", LEASH, "sh"]).arg(program).stdin(Stdio::piped());
    command
}

#[cfg(windows)]
fn leashed(program: &Path) -> std::process::Command {
    hidden(program)
}

/// Windows ends the program when this is closed, which it does itself if LARPlayer crashes.
#[cfg(windows)]
fn leash(child: &Child) -> Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    let process = child.raw_handle().context(GONE)?;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: the job's handle is owned from the moment it's made, and `limits` is what that
    // class of information takes, with its own size.
    unsafe {
        let job = OwnedHandle::from_raw_handle(CreateJobObjectW(None, None)?.0);
        SetInformationJobObject(
            HANDLE(job.as_raw_handle()),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )?;
        AssignProcessToJobObject(HANDLE(job.as_raw_handle()), HANDLE(process))?;
        Ok(job)
    }
}

/// A command that opens no console window.
#[cfg(windows)]
fn hidden(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = std::process::Command::new(program);
    std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    command
}

#[cfg(not(windows))]
fn hidden(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    std::process::Command::new(program)
}

/// Has the program keep the key, through its input: other programs can read a command line.
fn save_key(program: &Path, data: &Path, key: &str) -> Result<()> {
    let mut child = hidden(program)
        .arg("setup-api-key")
        .arg("--data-dir")
        .arg(data)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("cannot start {}", program.display()))?;
    let mut input = child.stdin.take().context(GONE)?;
    input.write_all(format!("{key}\n").as_bytes())?;
    drop(input);
    ensure!(child.wait()?.success(), "Spotify's player couldn't save the key");
    Ok(())
}

// ---- Getting the program ----

/// What Spotify's build for this computer is called, if it makes one.
fn archive() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("soloist_release_windows_x86_64.zip"),
        ("macos", "aarch64") => Some("soloist_release_osx_arm64.tar.gz"),
        ("linux", "x86_64") => Some("soloist_release_x86_64.tar.gz"),
        ("linux", "aarch64") => Some("soloist_release_arm64.tar.gz"),
        _ => None,
    }
}

/// On this computer only: the settings folder can follow someone from one to another.
fn home() -> PathBuf {
    let local = dirs::data_local_dir().map(|local| local.join("LARPlayer"));
    match std::env::var_os("LARPLAYER_CONFIG_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => local.unwrap_or_else(config::dir),
    }
    .join("soloist")
}

/// Where an account's key and sign-in are kept, by Soloist itself.
fn account(source: &SourceId) -> PathBuf {
    home().join(format!("{:x}", md5::compute(source.as_str())))
}

/// The program, downloaded if it's missing or old.
fn program(shared: &Shared) -> Result<PathBuf> {
    // Always in the same place, or Windows' firewall would ask about it again after each update.
    let folder = home().join("program");
    let program = folder.join(format!("soloist{}", std::env::consts::EXE_SUFFIX));
    let age = age(&program);
    let looked = std::fs::metadata(&folder).and_then(|folder| folder.modified());
    let looked = looked.is_ok_and(|at| at.elapsed().is_ok_and(|ago| ago < LOOK_AGAIN));
    if age.as_ref().is_ok_and(|age| *age < OLD || looked) {
        return Ok(program);
    }
    shared.deck().stage = Stage::Downloading;
    let fetched = download(shared, &folder).and_then(|()| self::age(&program));
    shared.deck().stage = Stage::Starting;
    // An old one that still runs will do until there's a connection.
    if fetched.is_err() && age.is_ok() && program.is_file() {
        return Ok(program);
    }
    fetched.map(|_| program)
}

/// How long ago the build was made, by what it says itself. Fails for one that doesn't run.
fn age(program: &Path) -> Result<Duration> {
    let output = hidden(program)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("cannot start {}", program.display()))?;
    ensure!(output.status.success(), "Spotify's player doesn't run here ({})", output.status);
    let text = String::from_utf8_lossy(&output.stdout);
    let made = text.split_whitespace().skip_while(|word| *word != "build").nth(1);
    let made = made.and_then(|made| made.parse().ok()).context("Spotify's player doesn't say how old it is")?;
    Ok(SystemTime::now().duration_since(UNIX_EPOCH + Duration::from_secs(made)).unwrap_or_default())
}

/// Puts Spotify's current build in `folder`.
fn download(shared: &Shared, folder: &Path) -> Result<()> {
    let name = archive().context("Spotify makes no player for this computer")?;
    let new = home().join("new");
    gone(&new)?;
    std::fs::create_dir_all(&new)?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .into();
    let answer = agent
        .get(format!("{DOWNLOADS}/{name}"))
        .call()
        .context("cannot download Spotify's player")?;
    ensure!(answer.status() == 200, "Spotify's download server answered {}", answer.status());
    let mut body = answer.into_body().into_with_config().limit(ARCHIVE_LIMIT).reader();
    let packed = new.join(name);
    let mut file = std::fs::File::create(&packed)?;
    let mut chunk = vec![0; 1 << 16];
    loop {
        ensure!(!shared.deck().closed, "cancelled");
        match body.read(&mut chunk).context("cannot download Spotify's player")? {
            0 => break,
            read => file.write_all(&chunk[..read])?,
        }
    }
    drop(file);
    // Every system Spotify builds for comes with a `tar` that opens these, Windows' .zip too.
    let system = std::env::var_os("SystemRoot").filter(|_| cfg!(windows));
    let tar = system.map_or("tar".into(), |root| Path::new(&root).join(r"System32\tar.exe"));
    let unpacked = hidden(tar).arg("-xf").arg(&packed).arg("-C").arg(&new).stdin(Stdio::null()).status();
    ensure!(unpacked.context("cannot run tar")?.success(), "cannot unpack Spotify's player");
    std::fs::remove_file(&packed)?;
    gone(folder)?;
    patiently(|| std::fs::rename(&new, folder)).context("cannot replace Spotify's player")
}

/// Deletes a folder, if it's there.
fn gone(folder: &Path) -> io::Result<()> {
    patiently(|| match std::fs::remove_dir_all(folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        done => done,
    })
}

/// Windows holds on to a program's files for a moment after it ends, or while they're scanned.
fn patiently(mut attempt: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let started = Instant::now();
    loop {
        match attempt() {
            Err(_) if cfg!(windows) && started.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(100));
            }
            done => return done,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(200);

    /// Soloist and LARPlayer across a table, and the time they play at.
    struct Table {
        deck: Deck,
        now: Instant,
    }

    impl Table {
        /// Signed in, with nothing playing and the volume set.
        fn ready() -> Self {
            let mut table = Self { deck: Deck { volume: 70, ..Deck::default() }, now: Instant::now() };
            table.says(json!({"type": "auth_state", "logged_in": true, "is_active": false}));
            assert_eq!(table.asked(), ["set_volume 70"]);
            table.agrees();
            table
        }

        /// With `a` playing, 200 seconds long.
        fn playing() -> Self {
            let mut table = Self::ready();
            table.play("a");
            assert_eq!(table.asked(), ["play a"]);
            table.agrees();
            table.starts("a");
            assert_eq!(table.state(), Some(State::Started));
            table.asked();
            table
        }

        fn play(&mut self, id: &str) {
            self.deck.play(format!("{TRACK}{id}"), LONG, self.now);
        }

        fn follow(&mut self, id: &str) {
            self.deck.follow(Some((format!("{TRACK}{id}"), LONG)));
        }

        /// Time passes, with the ticks that come with it.
        fn wait(&mut self, seconds: f64) {
            let until = self.now + Duration::from_secs_f64(seconds);
            while self.now < until {
                self.now = until.min(self.now + Duration::from_millis(500));
                self.deck.tick(self.now);
            }
        }

        fn says(&mut self, event: Value) {
            self.deck.message(&event.to_string(), self.now);
        }

        /// Soloist agrees to the oldest command it hasn't answered.
        fn agrees_once(&mut self) {
            self.says(json!({"type": "command_result", "command": "whatever"}));
        }

        fn agrees(&mut self) {
            while !self.deck.sent.is_empty() {
                self.agrees_once();
            }
        }

        fn moves_to(&mut self, id: &str) {
            self.says(json!({"type": "track_changed", "item": item(id)}));
        }

        fn is_at(&mut self, id: &str, status: &str, seconds: f64) {
            let speed = if status == "playing" { 1. } else { 0. };
            self.says(json!({
                "type": "playback_state", "status": status, "is_active": true, "item": item(id),
                "position": {"position_ms": seconds * 1000., "timestamp_ms": 0, "speed": speed},
            }));
        }

        fn starts(&mut self, id: &str) {
            self.moves_to(id);
            self.is_at(id, "playing", 0.);
        }

        /// The commands LARPlayer has given since, in short. Each is still to be answered.
        fn asked(&mut self) -> Vec<String> {
            let commands = self.deck.commands().into_iter();
            commands
                .filter(|command| command["command"] != "get_state")
                .map(|command| {
                    let name = command["command"].as_str().unwrap();
                    let uri = command["uri"].as_str().map(|uri| uri.trim_start_matches(TRACK).to_owned());
                    let what = uri
                        .or_else(|| command["position_ms"].as_u64().map(|ms| ms.to_string()))
                        .or_else(|| command["volume"].as_u64().map(|volume| volume.to_string()))
                        .or_else(|| command["enabled"].as_bool().map(|on| on.to_string()));
                    what.map_or(name.to_owned(), |what| format!("{name} {what}"))
                })
                .collect()
        }

        fn state(&mut self) -> Option<State> {
            self.deck.state()
        }

        /// To the second, and whether it's playing.
        fn position(&self) -> (u64, bool) {
            let (at, playing) = self.deck.position(self.now);
            (at.as_secs_f64().round() as u64, playing)
        }
    }

    fn item(id: &str) -> Value {
        json!({
            "uri": format!("{TRACK}{id}"), "entity_type": "track",
            "decorations": {"playback": {"duration_ms": 200_000}},
        })
    }

    #[test]
    fn a_song_waits_for_the_sign_in_and_then_plays() {
        let mut table = Table { deck: Deck { volume: 70, ..Deck::default() }, now: Instant::now() };
        table.play("a");
        assert!(table.asked().is_empty());
        table.wait(60.);
        assert_eq!(table.state(), Some(State::Loading), "it isn't late until it's been asked for");
        table.says(json!({"type": "auth_state", "logged_in": true, "is_active": false}));
        assert_eq!(table.deck.stage, Stage::Ready);
        assert_eq!(table.asked(), ["play a", "set_volume 70"]);
        table.agrees();
        table.starts("a");
        assert_eq!(table.state(), Some(State::Started));
        table.wait(42.);
        assert_eq!(table.position(), (42, true));
    }

    #[test]
    fn the_next_song_follows_without_a_gap() {
        let mut table = Table::playing();
        table.wait(190.);
        table.follow("b");
        table.follow("b");
        assert_eq!(table.asked(), ["add_to_queue b"]);
        table.agrees();
        // It can go on a few seconds early.
        table.wait(5.);
        table.starts("b");
        assert_eq!(table.state(), Some(State::Next("b".into())));
        assert_eq!(table.state(), Some(State::Started), "said once");
        assert!(table.asked().is_empty());
        table.wait(3.);
        assert_eq!(table.position(), (3, true));
    }

    #[test]
    fn a_song_nobody_asked_for_ends_the_one_before_it() {
        let mut table = Table::playing();
        table.wait(199.);
        table.moves_to("autoplay");
        assert_eq!((table.state(), table.asked()), (Some(State::Over), vec!["pause".to_owned()]));
        table.is_at("autoplay", "playing", 0.);
        assert_eq!(table.asked(), ["pause"], "once more, in case it hadn't got that far");
        // What it says after that is about a song that's no longer anyone's concern.
        table.is_at("autoplay", "paused", 1.);
        assert_eq!((table.state(), table.asked().len()), (Some(State::Over), 0));
    }

    #[test]
    fn a_song_with_nothing_after_it_ends_however_that_shows() {
        let stops: [fn(&mut Table); 5] = [
            |table| table.is_at("a", "paused", 200.),
            |table| table.says(json!({"type": "playback_changed", "status": "idle"})),
            |table| table.is_at("a", "paused", 0.),
            |table| table.says(json!({"type": "position_sync", "position": {"position_ms": 0, "timestamp_ms": 0, "speed": 0.0}})),
            |table| table.moves_to("a"),
        ];
        for stops in stops {
            let mut table = Table::playing();
            table.wait(199.5);
            stops(&mut table);
            assert_eq!(table.state(), Some(State::Over));
        }
        let mut table = Table::playing();
        table.wait(205.);
        assert_eq!(table.state(), Some(State::Started));
        table.wait(6.);
        assert_eq!(table.state(), Some(State::Over), "nothing was said at all");
    }

    #[test]
    fn songs_dropped_from_the_queue_are_skipped() {
        let mut table = Table::playing();
        table.wait(190.);
        for id in ["b", "c", "d"] {
            table.follow(id);
            table.agrees();
        }
        assert_eq!(table.asked(), ["add_to_queue b", "add_to_queue c", "add_to_queue d"]);
        table.wait(10.);
        for id in ["b", "c"] {
            table.starts(id);
            assert_eq!(table.asked(), ["skip_next"]);
            table.agrees();
            assert_eq!(table.position().1, true);
        }
        table.starts("d");
        assert_eq!(table.state(), Some(State::Next("d".into())));
        assert!(table.asked().is_empty());
    }

    #[test]
    fn songs_queued_in_another_app_end_the_song_too() {
        let mut table = Table::playing();
        table.wait(190.);
        table.follow("b");
        table.agrees();
        table.asked();
        table.wait(10.);
        table.moves_to("theirs");
        assert_eq!((table.state(), table.asked()), (Some(State::Over), vec!["pause".to_owned()]));
        // `b` is still in its queue, before the song that follows now.
        table.play("b");
        table.agrees();
        table.starts("b");
        table.wait(195.);
        table.follow("c");
        assert_eq!(table.asked(), ["play b", "add_to_queue c"]);
        table.agrees();
        table.wait(5.);
        table.starts("b");
        assert_eq!(table.asked(), ["skip_next"]);
        table.agrees();
        table.starts("c");
        assert_eq!(table.state(), Some(State::Next("c".into())));
    }

    #[test]
    fn what_it_says_about_the_song_before_is_not_about_this_one() {
        let mut table = Table::playing();
        table.wait(150.);
        table.play("b");
        table.is_at("a", "playing", 150.);
        table.agrees();
        table.is_at("a", "playing", 150.);
        assert_eq!(table.state(), Some(State::Loading));
        table.starts("b");
        assert_eq!((table.state(), table.position()), (Some(State::Started), (0, true)));
    }

    #[test]
    fn a_copy_of_the_song_under_another_address_is_the_song() {
        for early in [false, true] {
            let mut table = Table::ready();
            table.play("a");
            if early {
                table.starts("a-in-canada");
                table.agrees();
            } else {
                table.agrees();
                table.starts("a-in-canada");
            }
            assert_eq!(table.state(), Some(State::Started));
            table.is_at("a-in-canada", "playing", 30.);
            assert_eq!(table.position(), (30, true));
        }
    }

    #[test]
    fn skipping_ahead_quickly_ends_on_the_last_song_asked_for() {
        let mut table = Table::playing();
        table.wait(20.);
        table.play("b");
        table.play("c");
        assert_eq!(table.asked(), ["play b", "play c"]);
        table.agrees_once();
        table.starts("b");
        table.agrees_once();
        table.wait(0.5);
        table.starts("c");
        table.wait(10.);
        assert_eq!((table.state(), table.position()), (Some(State::Started), (10, true)));
        assert!(table.asked().is_empty());
    }

    #[test]
    fn the_same_song_can_be_played_again() {
        let mut table = Table::playing();
        table.wait(200.);
        table.starts("autoplay");
        table.play("a");
        table.is_at("a", "playing", 199.);
        table.agrees();
        table.is_at("a", "playing", 199.);
        table.starts("a");
        table.wait(4.);
        assert_eq!((table.state(), table.position()), (Some(State::Started), (4, true)));
    }

    #[test]
    fn pausing_and_resuming_keeps_the_place() {
        let mut table = Table::playing();
        table.wait(196.);
        table.deck.pause(table.now);
        assert_eq!((table.asked(), table.position()), (vec!["pause".to_owned()], (196, false)));
        table.agrees();
        table.is_at("a", "paused", 196.);
        table.wait(30.);
        assert_eq!((table.state(), table.position()), (Some(State::Started), (196, false)));
        table.deck.resume(table.now);
        assert_eq!(table.asked(), ["seek 196000", "play"]);
        // The seek's own report comes while it's still paused, which isn't the song's end.
        table.is_at("a", "paused", 196.);
        assert_eq!((table.state(), table.position()), (Some(State::Started), (196, true)));
        table.agrees();
        table.is_at("a", "playing", 196.);
        table.wait(2.);
        assert_eq!(table.position(), (198, true));
    }

    #[test]
    fn a_spotify_app_can_pause_and_resume_it() {
        let mut table = Table::playing();
        table.wait(10.);
        table.says(json!({"type": "playback_changed", "status": "paused"}));
        assert_eq!(table.position(), (10, false));
        table.wait(10.);
        table.says(json!({"type": "playback_changed", "status": "playing"}));
        table.wait(1.);
        assert_eq!((table.position(), table.asked().len()), ((11, true), 0));
    }

    #[test]
    fn a_seek_shows_at_once() {
        let mut table = Table::playing();
        table.wait(195.);
        table.deck.seek(Duration::ZERO, table.now);
        assert_eq!((table.asked(), table.position()), (vec!["seek 0".to_owned()], (0, true)));
        table.is_at("a", "playing", 195.);
        assert_eq!(table.position(), (0, true), "that was from before the seek");
        table.agrees();
        table.is_at("a", "playing", 0.);
        table.wait(1.);
        assert_eq!((table.state(), table.position()), (Some(State::Started), (1, true)));
    }

    #[test]
    fn a_new_song_sought_to_its_end_can_end() {
        let mut table = Table::playing();
        table.wait(1.);
        table.deck.seek(Duration::from_secs(198), table.now);
        assert_eq!(table.asked(), ["seek 198000"]);
        table.agrees();
        table.wait(2.);
        table.moves_to("autoplay");
        assert_eq!((table.state(), table.asked()), (Some(State::Over), vec!["pause".to_owned()]));
    }

    #[test]
    fn the_volume_stays_where_it_was_put() {
        let mut table = Table::playing();
        table.says(json!({"type": "volume_changed", "volume": 100}));
        assert_eq!(table.asked(), ["set_volume 70"]);
        table.agrees();
        table.says(json!({"type": "volume_changed", "volume": 69.2}));
        assert!(table.asked().is_empty(), "only rounded");
        table.wait(20.);
        table.says(json!({"type": "volume_changed", "volume": 30}));
        assert!(table.asked().is_empty(), "someone turned it down on their phone");
        table.deck.volume = 50;
        assert_eq!(table.asked(), ["set_volume 50"]);
    }

    #[test]
    fn another_device_can_take_over() {
        let mut table = Table::playing();
        table.wait(197.);
        table.says(json!({"type": "device_changed", "is_active": false}));
        table.moves_to("on-the-phone");
        table.wait(60.);
        assert_eq!((table.state(), table.position()), (Some(State::Started), (197, false)));
        assert!(table.asked().is_empty(), "the phone plays on");
        table.deck.resume(table.now);
        assert_eq!((table.asked(), table.state()), (vec!["play a".to_owned()], Some(State::Loading)));
        table.agrees();
        table.starts("a");
        assert_eq!((table.asked(), table.position()), (vec!["seek 197000".to_owned()], (197, true)));
    }

    #[test]
    fn what_plays_on_another_device_is_not_this_song() {
        let mut table = Table::ready();
        let phone = |id: &str, seconds: f64| {
            json!({
                "type": "playback_state", "status": "playing", "is_active": false, "item": item(id),
                "position": {"position_ms": seconds * 1000., "timestamp_ms": 0, "speed": 1.0},
            })
        };
        table.says(phone("on-the-phone", 50.));
        table.play("a");
        table.says(phone("on-the-phone", 50.));
        table.agrees();
        table.says(phone("on-the-phone", 51.));
        assert_eq!(table.state(), Some(State::Loading));
        table.starts("a");
        assert_eq!((table.state(), table.position()), (Some(State::Started), (0, true)));
        // Then the phone takes it back, and stopping here leaves the phone alone.
        table.wait(60.);
        table.asked();
        table.says(phone("on-the-phone", 51.));
        assert_eq!((table.state(), table.position()), (Some(State::Started), (60, false)));
        table.deck.stop(table.now);
        assert!(table.asked().is_empty());
    }

    #[test]
    fn a_song_it_already_holds_needs_no_change_of_song_to_start() {
        let mut table = Table::ready();
        table.play("a");
        table.agrees();
        table.is_at("a", "playing", 0.);
        assert_eq!((table.state(), table.position()), (Some(State::Started), (0, true)));
    }

    #[test]
    fn the_clock_stands_still_unless_it_says_playing() {
        let mut table = Table::playing();
        table.wait(10.);
        for status in ["buffering", "paused"] {
            table.says(json!({"type": "playback_changed", "status": status}));
            table.says(json!({"type": "position_sync", "position": {"position_ms": 10_000}}));
            table.wait(5.);
            assert_eq!(table.position().0, 10, "{status}");
        }
        table.says(json!({"type": "playback_changed", "status": "playing"}));
        table.wait(5.);
        assert_eq!(table.position(), (15, true));
    }

    #[test]
    fn a_song_that_stops_by_itself_halfway_makes_way_for_the_next() {
        let mut table = Table::playing();
        table.wait(60.);
        table.says(json!({"type": "playback_changed", "status": "idle"}));
        assert_eq!(table.state(), Some(State::Over));
        // Not as it starts, or songs that won't play would race by.
        let mut table = Table::playing();
        table.says(json!({"type": "playback_changed", "status": "idle"}));
        assert_eq!((table.state(), table.position()), (Some(State::Started), (0, false)));
    }

    #[test]
    fn a_song_waits_while_the_computer_sleeps() {
        let mut table = Table::playing();
        table.wait(10.);
        table.now += Duration::from_secs(3600);
        table.deck.tick(table.now);
        assert_eq!((table.state(), table.position()), (Some(State::Started), (10, true)));
        table.wait(1.);
        assert_eq!(table.position(), (11, true));
    }

    #[test]
    fn a_song_picked_for_it_in_a_spotify_app_plays_on() {
        let mut table = Table::playing();
        table.wait(60.);
        table.starts("picked");
        table.wait(5.);
        assert_eq!((table.state(), table.position()), (Some(State::Started), (60, false)));
        assert!(table.asked().is_empty());
    }

    #[test]
    fn stopping_holds_even_for_a_song_still_loading() {
        let mut table = Table::ready();
        table.play("a");
        table.deck.stop(table.now);
        assert_eq!((table.asked(), table.state()), (vec!["play a".to_owned(), "pause".to_owned()], None));
        table.agrees();
        table.starts("a");
        assert_eq!(table.asked(), ["pause"]);
        // Long after that, it's someone using it from a Spotify app.
        table.wait(60.);
        table.starts("picked");
        assert!(table.asked().is_empty());
    }

    #[test]
    fn a_song_that_never_starts_or_is_refused_says_so() {
        let mut table = Table::ready();
        table.play("a");
        table.agrees();
        table.wait(16.);
        assert!(matches!(table.state(), Some(State::Failed(why)) if why.contains("didn't start")));
        assert_eq!(table.asked(), ["play a", "pause"]);
        table.agrees();
        table.play("b");
        table.says(json!({"type": "error", "message": "bad uri"}));
        assert!(matches!(table.state(), Some(State::Failed(why)) if why.contains("bad uri")));
    }

    #[test]
    fn repeat_is_turned_off() {
        let mut table = Table::playing();
        table.says(json!({"type": "options_changed", "options": {"repeat": "context"}}));
        assert_eq!(table.asked(), ["set_repeat_track false", "set_repeat_context false"]);
        table.says(json!({"type": "options_changed", "options": {"repeat": "off"}}));
        assert!(table.asked().is_empty());
    }

    #[test]
    fn signing_out_pauses_and_signing_in_takes_it_up_again() {
        let mut table = Table::playing();
        table.wait(30.);
        table.says(json!({"type": "auth_state", "logged_in": false, "is_active": false}));
        assert_eq!((table.deck.stage.clone(), table.position()), (Stage::SigningIn, (30, false)));
        table.play("b");
        assert!(table.asked().is_empty());
        table.says(json!({"type": "auth_state", "logged_in": true, "is_active": false}));
        assert_eq!(table.asked(), ["play b", "set_volume 70"]);
    }

    #[test]
    fn a_short_song_ends_too() {
        let mut table = Table::ready();
        table.deck.play(format!("{TRACK}skit"), Duration::from_secs(4), table.now);
        table.agrees();
        let short = json!({"uri": format!("{TRACK}skit"), "decorations": {"playback": {"duration_ms": 4000}}});
        table.says(json!({"type": "track_changed", "is_active": true, "item": short}));
        table.says(json!({"type": "playback_changed", "status": "playing"}));
        table.wait(4.);
        table.starts("autoplay");
        assert_eq!(table.state(), Some(State::Over));
    }

    /// A conversation with a stand-in for the program: what LARPlayer has open, the stand-in's end
    /// of the socket, and where it writes its log.
    struct Call {
        shared: Arc<Shared>,
        data: PathBuf,
        socket: WebSocketStream<TcpStream>,
        log: mpsc::UnboundedSender<Said>,
        talk: tokio::task::JoinHandle<Result<()>>,
    }

    impl Call {
        async fn new(sign_in: SignIn) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let data = std::env::temp_dir().join(format!("larplayer-soloist-{}", fastrand::u64(..)));
            std::fs::create_dir_all(&data).unwrap();
            std::fs::write(data.join("ws.port"), format!("{port}\n")).unwrap();
            let theirs = async {
                tokio_tungstenite::accept_async(listener.accept().await.unwrap().0).await.unwrap()
            };
            let (ours, socket) = tokio::join!(open(&data), theirs);
            let deck = Deck { volume: 70, ..Deck::default() };
            let shared = Arc::new(Shared {
                deck: Mutex::new(deck),
                wake: Notify::new(),
                pid: std::sync::atomic::AtomicU32::new(0),
            });
            let (log, said) = mpsc::unbounded_channel();
            let (deck, folder) = (shared.clone(), data.clone());
            let talk = tokio::spawn(async move { talk(&deck, ours.unwrap(), said, &folder, sign_in).await });
            let mut call = Self { shared, data, socket, log, talk };
            call.says(json!({"type": "auth_state", "logged_in": false, "is_active": false})).await;
            call
        }

        async fn says(&mut self, event: Value) {
            self.socket.send(Message::text(event.to_string())).await.unwrap();
        }

        async fn reaches(&self, stage: Stage) {
            let wait = async {
                while self.shared.deck().stage != stage {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::time::timeout(Duration::from_secs(5), wait).await.expect("it got to that stage");
        }

        async fn ends(self) -> Result<()> {
            let ended = tokio::time::timeout(Duration::from_secs(5), self.talk).await.expect("it ended");
            std::fs::remove_dir_all(self.data).unwrap();
            ended.unwrap()
        }
    }

    #[tokio::test]
    async fn a_player_with_no_sign_in_is_given_the_account() {
        let (tell, asked) = std::sync::mpsc::channel();
        // As Spotify's provider does, it waits on a runtime of its own.
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).build().unwrap();
        let runtime = std::mem::ManuallyDrop::new(runtime);
        let mut call = Call::new(Arc::new(move |port| Ok(runtime.block_on(async { tell.send(port) })?))).await;
        call.reaches(Stage::SigningIn).await;
        call.shared.deck().play(format!("{TRACK}a"), LONG, Instant::now());
        assert!(!call.data.join("ready").exists());
        call.log.send(Said::NoSession).unwrap();
        call.log.send(Said::Port(4242)).unwrap();
        let port = tokio::task::spawn_blocking(move || asked.recv_timeout(Duration::from_secs(5)));
        assert_eq!(port.await.unwrap(), Ok(4242));
        call.says(json!({"type": "auth_state", "logged_in": true, "is_active": true})).await;
        call.reaches(Stage::Ready).await;
        let first = call.socket.next().await.unwrap().unwrap().into_text().unwrap();
        let first: Value = serde_json::from_str(&first).unwrap();
        assert_eq!(first, json!({"type": "command", "command": "play", "uri": "spotify:track:a"}));
        assert!(call.data.join("ready").exists());
        call.shared.deck().closed = true;
        call.shared.wake.notify_one();
        assert!(call.ends().await.is_ok());
    }

    #[tokio::test]
    async fn a_player_that_cannot_be_signed_in_waits_to_be_picked() {
        let mut call = Call::new(Arc::new(|_| bail!("Spotify said no"))).await;
        call.log.send(Said::Port(4242)).unwrap();
        call.log.send(Said::NoSession).unwrap();
        call.reaches(Stage::Choose).await;
        call.says(json!({"type": "auth_state", "logged_in": true, "is_active": true})).await;
        call.reaches(Stage::Ready).await;
        call.socket.close(None).await.unwrap();
        assert_eq!(call.ends().await.unwrap_err().to_string(), GONE);
    }

    #[tokio::test]
    async fn a_refused_key_ends_it() {
        let call = Call::new(Arc::new(|_| Ok(()))).await;
        call.log.send(Said::Refused).unwrap();
        assert!(call.ends().await.unwrap_err().to_string().contains("couldn't sign in"));
    }

    #[test]
    fn forgetting_an_account_leaves_the_others() {
        let home = std::env::temp_dir().join(format!("larplayer-soloist-{}", fastrand::u64(..)));
        let [mine, theirs, program] = ["mine", "theirs", "program"].map(|name| home.join(name));
        for folder in [&mine, &theirs, &program] {
            std::fs::create_dir_all(folder).unwrap();
        }
        forget_in(&home, &mine).unwrap();
        assert!(!mine.exists() && theirs.exists() && program.exists());
        forget_in(&home, &theirs).unwrap();
        assert!(!home.exists(), "nobody needs the program now");
    }

    /// Even when it crashes: nothing but its end of the leash is let go here.
    #[tokio::test]
    async fn the_program_ends_with_larplayer() {
        #[cfg(windows)]
        let (mut child, end) = {
            let mut waits = leashed(Path::new("ping"));
            waits.args(["-n", "60", "127.0.0.1"]).stdout(Stdio::null());
            let child = Command::from(waits).spawn().unwrap();
            let end = leash(&child).unwrap();
            (child, end)
        };
        #[cfg(unix)]
        let (mut child, end) = {
            let mut quits = leashed(Path::new("sh"));
            quits.args(["-c", "exit 3"]);
            let mut quits = Command::from(quits).spawn().unwrap();
            // Held while it's waited for, as `drive` holds it.
            let _end = quits.stdin.take();
            let quits = tokio::time::timeout(Duration::from_secs(5), quits.wait());
            assert_eq!(quits.await.unwrap().unwrap().code(), Some(3), "it can end by itself");
            let mut waits = leashed(Path::new("sleep"));
            waits.arg("60");
            let mut child = Command::from(waits).spawn().unwrap();
            let end = child.stdin.take().unwrap();
            (child, end)
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(child.try_wait().unwrap().is_none());
        drop(end);
        assert!(tokio::time::timeout(Duration::from_secs(5), child.wait()).await.is_ok());
    }

    #[test]
    fn its_log_says_where_to_sign_it_in() {
        let read = |line| Said::read(&format!("01:44:32.539 I [/f:52       ] {line}"));
        assert_eq!(read("Started ZeroConf service on port 53875 path /zc"), Some(Said::Port(53875)));
        assert_eq!(read("No session to restore"), Some(Said::NoSession));
        assert_eq!(read("login failed: BadCredentials"), Some(Said::Refused));
        assert_eq!(read("Restoring session from store"), None);
    }

    #[tokio::test]
    async fn listens_to_both_stdout_and_stderr() {
        use tokio::io::AsyncWriteExt as _;

        let (mut out_tx, out_rx) = tokio::io::duplex(256);
        let (mut err_tx, err_rx) = tokio::io::duplex(256);
        let mut said = listen(out_rx, err_rx);
        err_tx.write_all(b"06:46:11.317 I [f:338] No session to restore\n").await.unwrap();
        err_tx
            .write_all(b"06:46:11.317 I [f:52] Started ZeroConf service on port 50359 path /zc\n")
            .await
            .unwrap();
        out_tx.write_all(b"06:46:12.000 E [f:99] login failed: BadCredentials\n").await.unwrap();
        drop(out_tx);
        drop(err_tx);

        let mut seen = Vec::new();
        while let Some(item) = said.recv().await {
            seen.push(item);
        }
        assert!(seen.contains(&Said::NoSession));
        assert!(seen.contains(&Said::Port(50359)));
        assert!(seen.contains(&Said::Refused));
        assert_eq!(seen.len(), 3);
    }

    /// Run with `LARPLAYER_CONFIG_DIR` set to an empty folder.
    #[test]
    #[ignore = "downloads Spotify's player"]
    fn downloads_a_program_that_runs() {
        assert!(std::env::var_os("LARPLAYER_CONFIG_DIR").is_some());
        let shared = Shared {
            deck: Mutex::default(),
            wake: Notify::new(),
            pid: std::sync::atomic::AtomicU32::new(0),
        };
        let program = program(&shared).unwrap();
        assert!(age(&program).unwrap() < OLD);
        assert!(!home().join("new").exists());
    }

    #[test]
    fn the_volume_is_as_loud_as_the_other_sources() {
        assert_eq!([percent(-1.), percent(0.), percent(1.), percent(2.)], [0, 0, 100, 100]);
        assert_eq!(percent(0.01), 1, "quiet, but not silent");
        for level in [0.2_f32, 0.36, 0.5, 0.7, 0.9] {
            let decibels = (f32::from(percent(level)) - 100.) / 2.;
            assert!((decibels - 60. * level.log10()).abs() < 0.3, "{level}: {decibels} dB");
        }
    }

    #[test]
    fn a_key_is_one_word() {
        assert_eq!(key("  abc-123=\n").as_deref(), Some("abc-123="));
        for not in ["", "  ", "two words", "caf\u{e9}", &"x".repeat(4097)] {
            assert_eq!(key(not), None);
        }
    }
}
