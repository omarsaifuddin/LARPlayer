//! Multi-source "bucket" playlists owned by LARPlayer itself.
//!
//! A bucket playlist can hold tracks from any combination of configured sources
//! (Local, Subsonic, Spotify, Tidal, YouTube Music) alongside optional dynamic source
//! feeds, persisted atomically in `<config_dir>/buckets.json`. Because `Queue`,
//! `open_track`, `soloist_for`, artwork, and scrobbling already route every track by
//! `track.id.source()`, bucket playlists play across sources seamlessly.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::config::replace;
use crate::provider::{
    AlbumId, CoverKey, Playlist, PlaylistId, SourceId, Track, TrackId,
};
use crate::sources::Sources;

/// Synthetic `SourceId` carried by `PlaylistId`s for multi-source bucket playlists.
pub const BUCKET_SOURCE_ID: &str = "larplayer-buckets";

pub fn is_bucket(id: &PlaylistId) -> bool {
    id.source().as_str() == BUCKET_SOURCE_ID
}

pub fn bucket_playlist_id(id: impl Into<String>) -> PlaylistId {
    PlaylistId::new(SourceId::new(BUCKET_SOURCE_ID), id)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct BucketsStore {
    pub version: u32,
    pub buckets: Vec<BucketPlaylist>,
}

impl Default for BucketsStore {
    fn default() -> Self {
        Self {
            version: 1,
            buckets: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BucketPlaylist {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Sources enabled for this bucket (scopes federated search & dynamic feeds;
    /// empty = any configured source allowed).
    pub sources: Vec<SourceId>,
    /// Explicitly added tracks from any source, in user order.
    pub entries: Vec<BucketEntry>,
    /// Optional dynamic feeds pulled from participating sources on open/play.
    pub feeds: Vec<BucketFeed>,
    /// Ordering strategy when resolving entries + feeds for playback.
    pub mix: MixMode,
    /// Remote playlists this bucket has been pushed to (for future sync/push).
    pub remote_links: Vec<RemoteLink>,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BucketEntry {
    /// Unique occurrence ID (allows the same track twice in a bucket).
    pub entry_id: String,
    pub source: SourceId,
    pub track_id: String,
    pub snapshot: TrackSnapshot,
    pub added_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrackSnapshot {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: u32,
    pub album_id: String,
    pub cover_key: Option<String>,
    pub location: Option<String>,
    pub format: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BucketFeed {
    /// All tracks from a source's starred/liked list.
    Starred { source: SourceId },
    /// Live mirror of a playlist on a specific source.
    Playlist {
        source: SourceId,
        playlist_id: String,
        label: String,
    },
    /// Random sample of albums/tracks from a source.
    RandomSample { source: SourceId, count: usize },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MixMode {
    /// Exact user order (`entries`, followed by resolved `feeds`).
    #[default]
    Manual,
    /// Round-robin across participating sources so no single source dominates.
    Interleaved,
    /// Uniform shuffle across the merged pool.
    Shuffled,
}

impl MixMode {
    pub fn cycle(self) -> Self {
        match self {
            MixMode::Manual => MixMode::Interleaved,
            MixMode::Interleaved => MixMode::Shuffled,
            MixMode::Shuffled => MixMode::Manual,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            MixMode::Manual => "Order",
            MixMode::Interleaved => "Interleave",
            MixMode::Shuffled => "Shuffle",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteLink {
    pub source: SourceId,
    pub playlist_id: String,
    pub playlist_name: String,
    pub last_pushed_at: u64,
}

impl BucketEntry {
    pub fn from_track(track: &Track) -> Self {
        Self {
            entry_id: new_id(),
            source: track.id.source().clone(),
            track_id: track.id.id.clone(),
            snapshot: TrackSnapshot {
                title: track.title.clone(),
                artist: track.artist.clone(),
                album: track.album.clone(),
                duration: track.duration,
                album_id: track.album_id.id.clone(),
                cover_key: track.cover.as_ref().map(|c| c.id.clone()),
                location: track.location.clone(),
                format: track.format.clone(),
            },
            added_at: now(),
        }
    }

    pub fn to_track(&self) -> Track {
        Track {
            credits: Vec::new(),
            id: TrackId::new(self.source.clone(), self.track_id.clone()),
            title: self.snapshot.title.clone(),
            artist: self.snapshot.artist.clone(),
            album: self.snapshot.album.clone(),
            track: None,
            disc_number: None,
            duration: self.snapshot.duration,
            cover: self
                .snapshot
                .cover_key
                .as_ref()
                .map(|c| CoverKey::new(self.source.clone(), c.clone())),
            album_id: AlbumId::new(self.source.clone(), self.snapshot.album_id.clone()),
            starred: None,
            location: self.snapshot.location.clone(),
            playlist_entry: Some(self.entry_id.clone()),
            format: self.snapshot.format.clone(),
        }
    }
}

impl BucketPlaylist {
    pub fn as_playlist(&self) -> Playlist {
        let duration = self.entries.iter().map(|e| e.snapshot.duration).sum();
        Playlist {
            id: bucket_playlist_id(self.id.clone()),
            name: self.name.clone(),
            song_count: self.entries.len() as u32,
            duration,
            cover: None,
            editable: true,
        }
    }

    /// Four covers from tracks with distinct album names for a 2×2 collage, or `None` when
    /// fewer than four unique album names have artwork.
    pub fn collage_covers(&self) -> Option<[CoverKey; 4]> {
        let mut seen_albums = HashSet::new();
        let mut covers = Vec::with_capacity(4);
        for entry in &self.entries {
            let album = entry.snapshot.album.trim().to_lowercase();
            if album.is_empty() {
                continue;
            }
            let Some(key) = entry.snapshot.cover_key.as_ref().filter(|k| !k.is_empty()) else {
                continue;
            };
            if seen_albums.insert(album) {
                covers.push(CoverKey::new(entry.source.clone(), key.clone()));
                if covers.len() == 4 {
                    return covers.try_into().ok();
                }
            }
        }
        None
    }

    /// Converts all curated entries into neutral tracks in the bucket's mix order.
    /// `self.sources` scopes search and dynamic feeds, not the tracks already in the bucket.
    #[allow(dead_code)]
    pub fn tracks(&self) -> Vec<Track> {
        let tracks: Vec<Track> = self.entries.iter().map(BucketEntry::to_track).collect();
        apply_mix(tracks, self.mix)
    }

    /// Synchronous resolution when `feeds` is empty (zero background task latency or UI flash).
    pub fn resolve_entries(&self) -> (Playlist, Vec<Track>) {
        let mixed = self.tracks();
        let mut card = self.as_playlist();
        card.song_count = mixed.len() as u32;
        card.duration = mixed.iter().map(|t| t.duration).sum();
        (card, mixed)
    }

    /// Resolves curated entries + dynamic feeds against live configured sources.
    /// Blocking when `feeds` is non-empty; call from a background task.
    pub fn resolve(&self, sources: &Sources) -> (Playlist, Vec<Track>) {
        let mut tracks: Vec<Track> = self.entries.iter().map(BucketEntry::to_track).collect();
        let mut seen: HashSet<TrackId> = tracks.iter().map(|t| t.id.clone()).collect();
        for feed in &self.feeds {
            if !self.sources.is_empty() && !self.sources.contains(feed.source()) {
                continue;
            }
            let Some(provider) = sources.provider(feed.source()) else {
                continue;
            };
            let fetched = match feed {
                BucketFeed::Starred { .. } => provider.starred().map(|r| r.tracks).unwrap_or_default(),
                BucketFeed::Playlist { playlist_id, .. } => provider
                    .playlist(&PlaylistId::new(feed.source().clone(), playlist_id.clone()))
                    .map(|(_, t)| t)
                    .unwrap_or_default(),
                BucketFeed::RandomSample { count, .. } => {
                    let mut collected = Vec::new();
                    if let Ok(albums) = provider.albums(crate::provider::AlbumList::Random) {
                        for album in albums {
                            if collected.len() >= *count {
                                break;
                            }
                            if let Ok((_, mut album_tracks)) = provider.album(&album.id) {
                                collected.append(&mut album_tracks);
                            }
                        }
                    }
                    collected.truncate(*count);
                    collected
                }
            };
            for track in fetched {
                if seen.insert(track.id.clone()) {
                    tracks.push(track);
                }
            }
        }
        let mixed = apply_mix(tracks, self.mix);
        let mut card = self.as_playlist();
        card.song_count = mixed.len() as u32;
        card.duration = mixed.iter().map(|t| t.duration).sum();
        (card, mixed)
    }
}

impl BucketFeed {
    pub fn source(&self) -> &SourceId {
        match self {
            BucketFeed::Starred { source }
            | BucketFeed::Playlist { source, .. }
            | BucketFeed::RandomSample { source, .. } => source,
        }
    }
}

fn apply_mix(mut tracks: Vec<Track>, mode: MixMode) -> Vec<Track> {
    match mode {
        MixMode::Manual => tracks,
        MixMode::Shuffled => {
            fastrand::shuffle(&mut tracks);
            tracks
        }
        MixMode::Interleaved => {
            let mut groups: BTreeMap<SourceId, std::collections::VecDeque<Track>> = BTreeMap::new();
            let mut order: Vec<SourceId> = Vec::new();
            for track in tracks {
                let source = track.id.source().clone();
                if !groups.contains_key(&source) {
                    order.push(source.clone());
                }
                groups.entry(source).or_default().push_back(track);
            }
            let mut out = Vec::new();
            loop {
                let mut progressed = false;
                for source in &order {
                    if let Some(track) = groups.get_mut(source).and_then(|q| q.pop_front()) {
                        out.push(track);
                        progressed = true;
                    }
                }
                if !progressed {
                    break;
                }
            }
            out
        }
    }
}

pub fn store_path() -> PathBuf {
    crate::config::dir().join("buckets.json")
}

impl BucketsStore {
    pub fn load() -> Self {
        Self::load_from(&store_path())
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(bytes) = std::fs::read(path) else {
            return Self::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&store_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self).context("serializing bucket playlists")?;
        replace(path, &bytes).context("writing bucket playlists")
    }

    pub fn playlists(&self) -> Vec<Playlist> {
        self.buckets.iter().map(BucketPlaylist::as_playlist).collect()
    }

    pub fn get(&self, id: &str) -> Option<&BucketPlaylist> {
        self.buckets.iter().find(|b| b.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut BucketPlaylist> {
        self.buckets.iter_mut().find(|b| b.id == id)
    }

    pub fn create(
        &mut self,
        name: &str,
        tracks: &[Track],
        sources: Vec<SourceId>,
    ) -> Result<&BucketPlaylist> {
        let name = name.trim();
        ensure!(!name.is_empty(), "Bucket name cannot be empty");
        let id = loop {
            let candidate = new_id();
            if !self.buckets.iter().any(|b| b.id == candidate) {
                break candidate;
            }
        };
        let ts = now();
        let entries: Vec<BucketEntry> = tracks.iter().map(BucketEntry::from_track).collect();
        self.buckets.push(BucketPlaylist {
            id,
            name: name.to_owned(),
            description: String::new(),
            sources,
            entries,
            feeds: Vec::new(),
            mix: MixMode::Manual,
            remote_links: Vec::new(),
            created_at: ts,
            updated_at: ts,
        });
        Ok(self.buckets.last().unwrap())
    }

    pub fn rename(&mut self, id: &str, name: &str) -> Result<()> {
        let name = name.trim();
        ensure!(!name.is_empty(), "Bucket name cannot be empty");
        let bucket = self.get_mut(id).context("Bucket playlist not found")?;
        bucket.name = name.to_owned();
        bucket.updated_at = now();
        Ok(())
    }

    pub fn add_tracks(&mut self, id: &str, tracks: &[Track]) -> Result<usize> {
        let bucket = self.get_mut(id).context("Bucket playlist not found")?;
        let added = tracks.len();
        for track in tracks {
            bucket.entries.push(BucketEntry::from_track(track));
        }
        bucket.updated_at = now();
        Ok(added)
    }

    pub fn remove_entry(&mut self, id: &str, entry_id: Option<&str>, index: usize) -> Result<()> {
        let bucket = self.get_mut(id).context("Bucket playlist not found")?;
        if let Some(eid) = entry_id
            && let Some(pos) = bucket.entries.iter().position(|e| e.entry_id == eid)
        {
            bucket.entries.remove(pos);
            bucket.updated_at = now();
            return Ok(());
        }
        ensure!(index < bucket.entries.len(), "Bucket entry index out of bounds");
        bucket.entries.remove(index);
        bucket.updated_at = now();
        Ok(())
    }

    #[allow(dead_code)]
    pub fn reorder(&mut self, id: &str, from: usize, to: usize) -> Result<()> {
        let bucket = self.get_mut(id).context("Bucket playlist not found")?;
        ensure!(
            from < bucket.entries.len() && to < bucket.entries.len(),
            "Bucket reorder index out of bounds"
        );
        if from != to {
            let item = bucket.entries.remove(from);
            bucket.entries.insert(to, item);
            bucket.updated_at = now();
        }
        Ok(())
    }

    pub fn toggle_source(
        &mut self,
        id: &str,
        source: SourceId,
        all_sources: &[SourceId],
    ) -> Result<()> {
        let bucket = self.get_mut(id).context("Bucket playlist not found")?;
        if bucket.sources.is_empty() {
            if all_sources.len() > 1 {
                bucket.sources.push(source);
            }
        } else if let Some(pos) = bucket.sources.iter().position(|s| s == &source) {
            bucket.sources.remove(pos);
        } else {
            bucket.sources.push(source);
            if !all_sources.is_empty() && all_sources.iter().all(|s| bucket.sources.contains(s)) {
                bucket.sources.clear();
            }
        }
        bucket.updated_at = now();
        Ok(())
    }

    pub fn cycle_mix(&mut self, id: &str) -> Result<MixMode> {
        let bucket = self.get_mut(id).context("Bucket playlist not found")?;
        bucket.mix = bucket.mix.cycle();
        bucket.updated_at = now();
        Ok(bucket.mix)
    }

    pub fn delete(&mut self, id: &str) -> Result<String> {
        let pos = self
            .buckets
            .iter()
            .position(|b| b.id == id)
            .context("Bucket playlist not found")?;
        Ok(self.buckets.remove(pos).name)
    }
}

fn new_id() -> String {
    format!("{:016x}", fastrand::u64(..))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::PlaylistRemoval;

    fn sample_track(source: &str, id: &str, title: &str) -> Track {
        Track {
            id: TrackId::new(SourceId::new(source), id),
            title: title.into(),
            artist: format!("{source} artist"),
            album: "Album".into(),
            duration: 180,
            cover: Some(CoverKey::new(SourceId::new(source), format!("cov-{id}"))),
            album_id: AlbumId::new(SourceId::new(source), format!("alb-{id}")),
            ..Default::default()
        }
    }

    #[test]
    fn bucket_crud_persistence_and_interleaving() {
        let dir = std::env::temp_dir().join(format!("larplayer-buckets-{}", fastrand::u64(..)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("buckets.json");

        let mut store = BucketsStore::default();
        let t1 = sample_track("local-1", "a.flac", "Local A");
        let t2 = sample_track("local-1", "b.flac", "Local B");
        let t3 = sample_track("youtube-1", "vid1", "YT One");
        let t4 = sample_track("spotify-1", "sp1", "Spotify One");

        let id = store
            .create("Roadtrip", &[t1.clone(), t2.clone(), t3.clone()], vec![])
            .unwrap()
            .id
            .clone();
        store.add_tracks(&id, &[t4.clone()]).unwrap();
        store.save_to(&path).unwrap();

        let mut loaded = BucketsStore::load_from(&path);
        assert_eq!(loaded.buckets.len(), 1);
        let bucket = loaded.get(&id).unwrap();
        assert_eq!(bucket.name, "Roadtrip");
        assert_eq!(bucket.entries.len(), 4);

        // Interleave round-robins across local-1, youtube-1, spotify-1.
        loaded.cycle_mix(&id).unwrap();
        let interleaved = loaded.get(&id).unwrap().tracks();
        let sources: Vec<&str> = interleaved.iter().map(|t| t.id.source().as_str()).collect();
        assert_eq!(sources, ["local-1", "youtube-1", "spotify-1", "local-1"]);

        // PlaylistRemoval works on mixed-source buckets.
        let manual_tracks = {
            loaded.get_mut(&id).unwrap().mix = MixMode::Manual;
            loaded.get(&id).unwrap().tracks()
        };
        let pid = bucket_playlist_id(id.clone());
        let removal = PlaylistRemoval::new(&pid, &manual_tracks, 1).unwrap();
        loaded
            .remove_entry(&id, removal.entry.as_deref(), removal.index)
            .unwrap();
        assert_eq!(loaded.get(&id).unwrap().entries.len(), 3);

        // Reorder and rename.
        loaded.reorder(&id, 2, 0).unwrap();
        assert_eq!(loaded.get(&id).unwrap().entries[0].source.as_str(), "spotify-1");
        loaded.rename(&id, "Late Night").unwrap();
        assert_eq!(loaded.get(&id).unwrap().name, "Late Night");

        // Toggle source filter (scopes search/feeds; curated entries remain visible).
        let all = [
            SourceId::new("local-1"),
            SourceId::new("youtube-1"),
            SourceId::new("spotify-1"),
        ];
        loaded.toggle_source(&id, SourceId::new("local-1"), &all).unwrap();
        assert_eq!(loaded.get(&id).unwrap().sources, [SourceId::new("local-1")]);
        assert_eq!(loaded.get(&id).unwrap().tracks().len(), 3);
        loaded.toggle_source(&id, SourceId::new("local-1"), &all).unwrap();
        assert!(loaded.get(&id).unwrap().sources.is_empty());

        // Collage requires 4+ tracks with unique album names.
        assert!(loaded.get(&id).unwrap().collage_covers().is_none());
        let mut a1 = sample_track("local-1", "c1", "T1");
        a1.album = "Alpha".into();
        let mut a2 = sample_track("local-1", "c2", "T2");
        a2.album = "Beta".into();
        let mut a3 = sample_track("youtube-1", "c3", "T3");
        a3.album = "Gamma".into();
        loaded.add_tracks(&id, &[a1, a2, a3]).unwrap();
        let collage = loaded.get(&id).unwrap().collage_covers().unwrap();
        assert_eq!(collage.len(), 4);

        // Delete.
        assert_eq!(loaded.delete(&id).unwrap(), "Late Night");
        assert!(loaded.buckets.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }
}
