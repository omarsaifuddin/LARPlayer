//! Playback order, following Lollypop's player (https://gitlab.gnome.org/World/lollypop):
//! the user queue wins, then the playlist in linear or shuffled order,
//! and a track played from the queue doesn't move the playlist position.

use crate::provider::{Album, AlbumId, Playlist, Track, TrackId};
use std::collections::VecDeque;

/// A play counts once half the track, or 4 minutes, has been heard.
pub fn counts_as_played(duration_s: u32, heard_s: u32) -> bool {
    heard_s * 2 >= duration_s || heard_s >= 240
}

/// Last.fm's rule, which Lollypop applies to every scrobbler.
pub fn should_scrobble(duration_s: u32) -> bool {
    duration_s >= 30
}

/// Back within this many ms restarts the track instead.
pub const PREVIOUS_THRESHOLD_MS: u64 = 4000;

#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Repeat {
    #[default]
    None,
    All,
    Track,
}

impl Repeat {
    pub fn cycle(self) -> Self {
        match self {
            Repeat::None => Repeat::All,
            Repeat::All => Repeat::Track,
            Repeat::Track => Repeat::None,
        }
    }
}

/// Off, shuffle the tracks, or play each album in order and then a random other one.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
pub enum Shuffle {
    #[default]
    Off,
    Tracks,
    Albums,
}

impl Shuffle {
    pub fn cycle(self) -> Self {
        match self {
            Shuffle::Off => Shuffle::Tracks,
            Shuffle::Tracks => Shuffle::Albums,
            Shuffle::Albums => Shuffle::Off,
        }
    }
}

/// Settings from before album shuffle stored `true`/`false`.
impl<'de> serde::Deserialize<'de> for Shuffle {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        enum Mode {
            Off,
            Tracks,
            Albums,
        }
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Stored {
            Old(bool),
            Mode(Mode),
        }
        Ok(match Stored::deserialize(d)? {
            Stored::Old(true) | Stored::Mode(Mode::Tracks) => Shuffle::Tracks,
            Stored::Old(false) | Stored::Mode(Mode::Off) => Shuffle::Off,
            Stored::Mode(Mode::Albums) => Shuffle::Albums,
        })
    }
}

/// A random album other than `after`, for album shuffle. `None` when there's no other.
pub fn pick_album<'a>(albums: &'a [Album], after: &AlbumId, rng: &mut fastrand::Rng) -> Option<&'a Album> {
    let others: Vec<&Album> = albums.iter().filter(|a| a.id != *after).collect();
    (!others.is_empty()).then(|| others[rng.usize(..others.len())])
}

enum Step {
    Same,
    UpNext,
    To(usize),
    End,
}

#[derive(Default)]
pub struct Queue {
    tracks: Vec<Track>,
    /// The original playlist survives shuffle, skips and temporary play-next tracks.
    origin: Option<Playlist>,
    /// Indexes into `tracks`, shuffled or not.
    order: Vec<usize>,
    /// Position in `order` of the playlist's current track.
    pos: usize,
    /// "Play next" list, drained before the playlist continues.
    up_next: VecDeque<Track>,
    /// What's actually playing: a playlist track or one from `up_next`.
    now: Option<Track>,
    pub repeat: Repeat,
    shuffle: Shuffle,
    rng: fastrand::Rng,
    /// The radio station this playlist is, if it is one: it's topped up as it runs low and
    /// never runs out. Anything else played in its place ends it.
    pub radio: Option<RadioState>,
}

/// A radio station in play: what it started from, where the service goes on from, and
/// whether more is on its way.
#[derive(Clone, Debug)]
pub struct RadioState {
    pub seed: crate::provider::RadioSeed,
    pub from: Option<String>,
    pub fetching: bool,
}

impl Queue {
    pub fn current(&self) -> Option<&Track> {
        self.now.as_ref()
    }

    /// Keeps the queue's copies of a song in step with its heart.
    pub fn set_starred(&mut self, id: &TrackId, on: bool) {
        for track in self.tracks.iter_mut().chain(&mut self.up_next).chain(&mut self.now) {
            if track.id == *id {
                track.starred = on.then(String::new);
            }
        }
    }

    pub fn shuffle(&self) -> Shuffle {
        self.shuffle
    }

    /// Repeat-all, unless album shuffle moves on to another album instead.
    fn wraps(&self) -> bool {
        self.repeat == Repeat::All && self.shuffle != Shuffle::Albums
    }

    pub fn up_next(&self) -> &VecDeque<Track> {
        &self.up_next
    }

    /// Replace the playlist and start at `start` (Lollypop's "play this track of these albums").
    pub fn play(&mut self, tracks: Vec<Track>, start: usize) -> Option<Track> {
        if tracks.is_empty() {
            return None;
        }
        self.radio = None;
        self.origin = None;
        self.tracks = tracks;
        self.order = (0..self.tracks.len()).collect();
        self.pos = start.min(self.tracks.len().saturating_sub(1));
        if self.shuffle == Shuffle::Tracks {
            self.reshuffle();
        }
        self.now = self.order.get(self.pos).map(|&i| self.tracks[i].clone());
        self.now.clone()
    }

    pub fn play_playlist(
        &mut self,
        playlist: Playlist,
        tracks: Vec<Track>,
        start: usize,
    ) -> Option<Track> {
        let first = self.play(tracks, start);
        if first.is_some() {
            self.origin = Some(playlist);
        }
        first
    }

    pub fn origin(&self) -> Option<(&Playlist, &[Track])> {
        Some((self.origin.as_ref()?, &self.tracks))
    }

    pub fn rename_origin(&mut self, id: &crate::provider::PlaylistId, name: &str) {
        if let Some(origin) = &mut self.origin
            && origin.id == *id
        {
            origin.name = name.to_owned();
        }
    }

    pub fn clear_origin(&mut self, id: &crate::provider::PlaylistId) {
        if self.origin.as_ref().is_some_and(|p| p.id == *id) {
            self.origin = None;
        }
    }

    /// Use the original row, including when a playlist contains a song twice.
    pub fn origin_index(&self) -> Option<usize> {
        self.origin.as_ref()?;
        self.order.get(self.pos).copied()
    }

    /// Keep the surviving tracks in both their original and shuffled order.
    pub fn remove_source(&mut self, source: &crate::provider::SourceId) {
        self.up_next.retain(|t| t.id.source() != source);
        if self.now.as_ref().is_some_and(|t| t.id.source() == source) {
            self.now = None;
        }
        if self.origin.as_ref().is_some_and(|p| p.id.source() == source) {
            self.origin = None;
        }
        if !self.tracks.iter().any(|t| t.id.source() == source) {
            return;
        }
        self.radio = None;
        let mut remap = Vec::with_capacity(self.tracks.len());
        let mut next = 0;
        self.tracks.retain(|track| {
            let keep = track.id.source() != source;
            remap.push(keep.then_some(next));
            next += usize::from(keep);
            keep
        });
        let kept = self.order.iter().take(self.pos + 1).filter(|&&i| remap[i].is_some()).count();
        self.order = self.order.iter().filter_map(|&i| remap[i]).collect();
        self.pos = kept.saturating_sub(1);
        if kept == 0 && !self.order.is_empty() {
            // Next normally skips the current row. There is no current row left.
            self.up_next.push_back(self.tracks[self.order[0]].clone());
        }
    }

    pub fn enqueue(&mut self, song: Track) {
        self.up_next.push_back(song);
    }

    /// Adds `tracks` after the playlist's end, in their order, leaving out any it already has.
    pub fn extend(&mut self, tracks: Vec<Track>) {
        for track in tracks {
            if self.tracks.iter().any(|t| t.id == track.id) {
                continue;
            }
            self.order.push(self.tracks.len());
            self.tracks.push(track);
        }
    }

    /// How many songs are left after the current one, before the playlist ends.
    pub fn remaining(&self) -> usize {
        self.up_next.len() + self.order.len().saturating_sub(self.pos + 1)
    }

    /// The playlist's last song.
    pub fn last(&self) -> Option<&Track> {
        self.order.last().map(|&i| &self.tracks[i])
    }

    /// `finished`: the track ended by itself, so Repeat::Track replays it.
    /// A user pressing "next" always moves on.
    pub fn next(&mut self, finished: bool) -> Option<Track> {
        match self.step(finished) {
            Step::Same => {}
            Step::UpNext => self.now = self.up_next.pop_front(),
            Step::To(pos) => {
                let wrapped = pos == 0 && self.pos + 1 >= self.order.len();
                self.pos = pos;
                self.now = Some(self.tracks[self.order[pos]].clone());
                if wrapped && self.shuffle == Shuffle::Tracks && self.order.len() > 2 {
                    self.reshuffle();
                }
            }
            Step::End => self.now = None,
        }
        self.now.clone()
    }

    /// The next `n` songs pressing Next would play: the user queue, then the playlist
    /// (round again with repeat-all, stopping before the current track comes back).
    pub fn upcoming(&self, n: usize) -> Vec<&Track> {
        let mut out: Vec<&Track> = self.up_next.iter().take(n).collect();
        let mut pos = self.pos;
        while out.len() < n {
            pos = match pos + 1 {
                next if next < self.order.len() => next,
                _ if self.wraps() && !self.order.is_empty() => 0,
                _ => break,
            };
            if pos == self.pos {
                break;
            }
            out.push(&self.tracks[self.order[pos]]);
        }
        out
    }

    /// What `next(finished)` would return, without moving.
    pub fn peek_next(&self, finished: bool) -> Option<&Track> {
        match self.step(finished) {
            Step::Same => self.now.as_ref(),
            Step::UpNext => self.up_next.front(),
            Step::To(pos) => Some(&self.tracks[self.order[pos]]),
            Step::End => None,
        }
    }

    fn step(&self, finished: bool) -> Step {
        if finished && self.repeat == Repeat::Track && self.now.is_some() {
            return Step::Same;
        }
        if !self.up_next.is_empty() {
            return Step::UpNext;
        }
        // Coming back from the user queue resumes after the playlist track
        // that was playing before it, like Lollypop's queue "divergence".
        if self.pos + 1 < self.order.len() {
            Step::To(self.pos + 1)
        } else if self.wraps() && !self.order.is_empty() {
            Step::To(0)
        } else {
            Step::End
        }
    }

    pub fn prev(&mut self) -> Option<Track> {
        if self.order.is_empty() {
            return None;
        }
        if self.pos > 0 {
            self.pos -= 1;
        } else if self.wraps() {
            self.pos = self.order.len() - 1;
        } else {
            return None;
        }
        self.now = Some(self.tracks[self.order[self.pos]].clone());
        self.now.clone()
    }

    /// Shuffling keeps the current track first so playback doesn't jump.
    pub fn set_shuffle(&mut self, mode: Shuffle) {
        let was = self.shuffle == Shuffle::Tracks;
        self.shuffle = mode;
        let on = mode == Shuffle::Tracks;
        if self.order.is_empty() || on == was {
            return;
        }
        let current = self.order[self.pos];
        if on {
            self.reshuffle();
        } else {
            self.order = (0..self.tracks.len()).collect();
            self.pos = current;
        }
    }

    fn reshuffle(&mut self) {
        let current = self.order[self.pos];
        self.rng.shuffle(&mut self.order);
        let at = self.order.iter().position(|&i| i == current).unwrap();
        self.order.swap(0, at);
        self.pos = 0;
    }

    #[cfg(test)]
    fn seeded(seed: u64) -> Self {
        Self {
            rng: fastrand::Rng::with_seed(seed),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{Album, AlbumId, SourceId, TrackId};

    fn track(source: &str, id: impl Into<String>) -> Track {
        Track {
            id: TrackId::new(SourceId::new(source), id),
            ..Default::default()
        }
    }

    #[test]
    fn a_radio_grows_without_repeats_and_ends_when_something_else_plays() {
        let mut q = Queue::default();
        q.play(tracks(3), 0);
        q.radio = Some(RadioState {
            seed: crate::provider::RadioSeed::Track(track("test", "0").id),
            from: None,
            fetching: false,
        });
        assert_eq!(q.remaining(), 2);
        // The next stretch repeats a song already queued: it's left out.
        q.extend(vec![track("test", "2"), track("test", "3"), track("test", "4")]);
        assert_eq!(q.remaining(), 4);
        assert_eq!(q.last().map(|t| t.id.as_str()), Some("4"));
        q.next(true);
        assert_eq!(q.remaining(), 3);
        q.play(tracks(2), 0);
        assert!(q.radio.is_none(), "playing something else ends the station");
    }

    fn tracks(n: usize) -> Vec<Track> {
        (0..n).map(|i| track("test", i.to_string())).collect()
    }

    fn id(s: Option<Track>) -> Option<String> {
        s.map(|s| s.id.id)
    }

    #[test]
    fn origin_survives_shuffle_and_queued_tracks_until_playback_is_replaced() {
        let mut q = Queue::seeded(1);
        let playlist = Playlist { name: "Mix".into(), ..Default::default() };
        let original = tracks(6);
        q.play_playlist(playlist.clone(), original.clone(), 2);
        q.set_shuffle(Shuffle::Tracks);
        assert_eq!(q.origin_index(), Some(2));
        q.enqueue(track("other", "priority"));
        assert_eq!(id(q.next(false)).as_deref(), Some("priority"));
        assert_eq!(q.origin_index(), Some(2));
        q.next(false);
        assert_eq!(q.origin(), Some((&playlist, original.as_slice())));
        q.play(tracks(2), 0);
        assert!(q.origin().is_none());
    }

    #[test]
    fn empty_selection_preserves_playback_in_every_shuffle_mode() {
        for mode in [Shuffle::Off, Shuffle::Tracks, Shuffle::Albums] {
            let mut q = Queue::default();
            q.set_shuffle(mode);
            assert!(q.play_playlist(Playlist::default(), vec![], 0).is_none());
            let current = q.play(tracks(2), 1);
            assert_eq!(q.play(vec![], 0), None);
            assert_eq!(q.current(), current.as_ref());
        }
    }

    #[test]
    fn removing_a_source_keeps_other_music_and_queue_order() {
        let mut q = Queue::default();
        q.play(vec![track("a", "1"), track("b", "2"), track("a", "3")], 0);
        q.enqueue(track("b", "4"));
        q.enqueue(track("a", "5"));
        q.remove_source(&"b".into());
        assert_eq!(q.current().unwrap().id.id, "1");
        assert_eq!(id(q.next(false)).as_deref(), Some("5"));
        assert_eq!(id(q.next(false)).as_deref(), Some("3"));
        q.remove_source(&"a".into());
        assert!(q.current().is_none() && q.next(false).is_none());
    }

    #[test]
    fn linear_with_and_without_repeat() {
        let mut q = Queue::seeded(1);
        assert_eq!(id(q.play(tracks(3), 1)), Some("1".into()));
        assert_eq!(id(q.next(true)), Some("2".into()));
        assert_eq!(q.next(true), None, "end of playlist stops");
        q.play(tracks(3), 2);
        q.repeat = Repeat::All;
        assert_eq!(id(q.next(true)), Some("0".into()), "repeat all wraps");
        assert_eq!(id(q.prev()), Some("2".into()), "and wraps backwards");
        q.repeat = Repeat::None;
        q.play(tracks(3), 0);
        assert_eq!(q.prev(), None);
    }

    #[test]
    fn repeat_track_only_when_finished() {
        let mut q = Queue::seeded(1);
        q.play(tracks(3), 0);
        q.repeat = Repeat::Track;
        assert_eq!(id(q.next(true)), Some("0".into()));
        assert_eq!(
            id(q.next(false)),
            Some("1".into()),
            "next button still advances"
        );
    }

    #[test]
    fn user_queue_first_then_resume_playlist() {
        let mut q = Queue::seeded(1);
        q.play(tracks(4), 0);
        q.enqueue(track("test", "x"));
        q.enqueue(track("test", "y"));
        assert_eq!(id(q.next(true)), Some("x".into()));
        assert_eq!(id(q.next(true)), Some("y".into()));
        assert_eq!(id(q.next(true)), Some("1".into()), "resumes after track 0");
        assert!(q.up_next().is_empty());
    }

    #[test]
    fn shuffle_plays_everything_once_and_keeps_current() {
        let mut q = Queue::seeded(7);
        q.play(tracks(20), 5);
        q.set_shuffle(Shuffle::Tracks);
        assert_eq!(id(q.current().cloned()), Some("5".into()));
        let mut seen = vec!["5".to_string()];
        while let Some(s) = q.next(true) {
            seen.push(s.id.id);
        }
        let mut sorted = seen.clone();
        sorted.sort_by_key(|s| s.parse::<usize>().unwrap());
        assert_eq!(sorted, (0..20).map(|i| i.to_string()).collect::<Vec<_>>());
        assert_ne!(seen, sorted, "order actually shuffled");
        let last: usize = seen.last().unwrap().parse().unwrap();
        q.set_shuffle(Shuffle::Off);
        let expected = (last + 1 < 20).then(|| (last + 1).to_string());
        assert_eq!(
            id(q.next(false)),
            expected,
            "unshuffling continues linearly"
        );
    }

    #[test]
    fn shuffle_with_repeat_all_reshuffles_on_wrap_and_keeps_peek_consistent() {
        let mut q = Queue::seeded(11);
        q.repeat = Repeat::All;
        q.set_shuffle(Shuffle::Tracks);
        q.play(tracks(12), 0);
        let first_pass: Vec<String> = std::iter::once(q.current().unwrap().id.id.clone())
            .chain((0..11).map(|_| q.next(true).unwrap().id.id))
            .collect();
        let peeked = q.peek_next(true).unwrap().clone();
        assert_eq!(q.next(true).unwrap(), peeked);
        let second_pass: Vec<String> = std::iter::once(peeked.id.id)
            .chain((0..11).map(|_| q.next(true).unwrap().id.id))
            .collect();
        assert_ne!(first_pass, second_pass, "wrapping under repeat-all reshuffles");
    }

    #[test]
    fn album_shuffle_plays_in_order_and_ignores_repeat_all() {
        let mut q = Queue::seeded(3);
        q.set_shuffle(Shuffle::Albums);
        q.repeat = Repeat::All;
        assert_eq!(id(q.play(tracks(3), 0)), Some("0".into()));
        assert_eq!(id(q.next(true)), Some("1".into()));
        assert_eq!(id(q.next(true)), Some("2".into()));
        assert_eq!(q.peek_next(true), None, "nothing to prefetch past the album");
        assert_eq!(q.next(true), None, "the album ends, so the next one can start");
        q.repeat = Repeat::Track;
        q.play(tracks(2), 1);
        assert_eq!(id(q.next(true)), Some("1".into()), "repeat-one still repeats");
    }

    #[test]
    fn next_album_is_never_the_one_just_played() {
        let album = |id: &str| Album { id: AlbumId::new(SourceId::new("test"), id), ..Default::default() };
        let albums = [album("a"), album("b"), album("c")];
        let mut rng = fastrand::Rng::with_seed(9);
        for _ in 0..50 {
            assert_ne!(pick_album(&albums, &albums[1].id, &mut rng).unwrap().id, albums[1].id);
        }
        assert_eq!(pick_album(&albums[..1], &albums[0].id, &mut rng), None, "only one album: stop");
        assert_eq!(pick_album(&[], &albums[0].id, &mut rng), None);
    }

    #[test]
    fn old_shuffle_setting_loads_as_a_mode() {
        let load = |json| serde_json::from_str::<Shuffle>(json).unwrap();
        assert_eq!((load("true"), load("false")), (Shuffle::Tracks, Shuffle::Off));
        assert_eq!(load(&serde_json::to_string(&Shuffle::Albums).unwrap()), Shuffle::Albums);
        assert_eq!(Shuffle::Off.cycle().cycle().cycle(), Shuffle::Off);
    }

    #[test]
    fn peek_always_matches_next() {
        let mut q = Queue::seeded(3);
        q.play(tracks(5), 3);
        q.repeat = Repeat::All;
        q.enqueue(track("test", "x"));
        for finished in [true, true, false, true, true, true] {
            let peeked = q.peek_next(finished).cloned();
            assert_eq!(peeked, q.next(finished));
        }
        q.repeat = Repeat::Track;
        assert_eq!(q.peek_next(true), q.current());
        assert_eq!(Queue::default().peek_next(true), None);
    }

    #[test]
    fn upcoming_lists_what_next_will_play() {
        let mut q = Queue::seeded(5);
        q.play(tracks(4), 1);
        q.enqueue(track("test", "x"));
        q.repeat = Repeat::All;
        let listed: Vec<String> = q
            .upcoming(10)
            .into_iter()
            .map(|s| s.id.id.clone())
            .collect();
        assert_eq!(
            listed,
            ["x", "2", "3", "0"],
            "queue first, then round again, stopping before 1"
        );
        let played: Vec<String> = (0..4)
            .filter_map(|_| q.next(false))
            .map(|s| s.id.id)
            .collect();
        assert_eq!(played, listed);
        // Wrapped round to "0": without repeat, the rest of the playlist and no further.
        q.repeat = Repeat::None;
        let rest: Vec<String> = q
            .upcoming(10)
            .into_iter()
            .map(|s| s.id.id.clone())
            .collect();
        assert_eq!(rest, ["1", "2", "3"]);
    }

    #[test]
    fn queue_keeps_each_tracks_source() {
        let mut q = Queue::seeded(1);
        q.play(vec![track("a", "1"), track("b", "2")], 0);
        q.enqueue(track("c", "3"));
        assert_eq!(q.next(true).unwrap().id.source().as_str(), "c");
        assert_eq!(q.next(true).unwrap().id.source().as_str(), "b");
    }

    #[test]
    fn play_and_scrobble_thresholds() {
        assert!(!counts_as_played(300, 149));
        assert!(counts_as_played(300, 150));
        assert!(
            counts_as_played(3600, 240),
            "4 minutes is enough for long tracks"
        );
        assert!(!should_scrobble(29));
        assert!(should_scrobble(30));
    }
}
