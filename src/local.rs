//! A folder of music files on this PC, as a source.
//!
//! The folder is scanned once and the tags saved as an index in the config folder, so a
//! launch never re-reads every file. A rescan re-reads only files whose size or time
//! changed. Favourites, album ratings and play counts live in a separate state file, keyed by
//! path and album id, so they survive rescans.

use crate::config::{SourceConfig, replace};
use crate::provider::{
    Album, AlbumId, AlbumList, Artist, ArtistId, AudioStream, CoverKey, Credit, Genre, GenreId,
    ItemRef, LibraryShape, Playlist, PlaylistId, PlaylistRemoval, Provider, SearchResults,
    SourceId, SourceKind, Track, TrackId,
};
use anyhow::{Context, Result, bail};
use lofty::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

const AUDIO: &[&str] = &["mp3", "flac", "m4a", "mp4", "aac", "ogg", "oga", "opus", "wav", "webm", "mka"];
const COVERS: &[&str] = &["cover", "folder", "front"];

/// One audio file's tags, as last read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct FileEntry<T = Arc<str>, S = String> {
    /// Relative to the library folder, `/`-separated.
    path: S,
    size: u64,
    mtime: u64,
    title: Option<S>,
    artist: Option<T>,
    album: Option<T>,
    album_artist: Option<T>,
    genre: Option<T>,
    year: Option<i32>,
    track: Option<u32>,
    disc: Option<u32>,
    duration: u32,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
struct Plays {
    last: u64,
    count: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct LocalPlaylist {
    id: String,
    name: String,
    /// Relative paths into the library folder (`FileEntry.path`), allowing duplicates.
    tracks: Vec<String>,
    #[serde(default)]
    created_at: u64,
    #[serde(default)]
    updated_at: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct PlaybackState {
    starred: HashMap<String, String>,
    ratings: HashMap<String, u8>,
    plays: HashMap<String, Plays>,
    playlists: Vec<LocalPlaylist>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Index {
    files: Vec<FileEntry>,
    /// Track path or album id → when it was starred.
    starred: HashMap<String, String>,
    ratings: HashMap<String, u8>,
    /// Album id → play history.
    plays: HashMap<String, Plays>,
    playlists: Vec<LocalPlaylist>,
    /// Album id → its files' positions in `files`, in disc and track order.
    #[serde(skip)]
    by_album: HashMap<String, Vec<usize>>,
    #[serde(skip)]
    album_order: Vec<String>,
}

impl Index {
    fn reindex(&mut self) {
        // Intern repeated tags once per scan. Preserve spelling and case for display.
        let mut pool = HashSet::<Arc<str>>::new();
        let mut groups = HashMap::<String, Vec<usize>>::new();
        for (i, file) in self.files.iter_mut().enumerate() {
            for tag in [&mut file.artist, &mut file.album_artist, &mut file.album, &mut file.genre]
                .into_iter().flatten()
            {
                if let Some(shared) = pool.get(tag) {
                    *tag = shared.clone();
                } else {
                    pool.insert(tag.clone());
                }
            }
            groups.entry(album_key(file)).or_default().push(i);
        }
        self.by_album = groups.into_iter().map(|(key, rows)| (album_id(&key), rows)).collect();
        let files = &self.files;
        for positions in self.by_album.values_mut() {
            positions.sort_by(|&a, &b| {
                let (a, b) = (&files[a], &files[b]);
                (a.disc, a.track, &a.path).cmp(&(b.disc, b.track, &b.path))
            });
        }
        self.album_order = self.by_album.keys().cloned().collect();
        self.album_order.sort_by_cached_key(|id| {
            let rows = &self.by_album[id];
            let first = &files[rows[0]];
            let year = rows.iter().filter_map(|&i| files[i].year).max();
            (album_artist(first).to_lowercase(), year, album_name(first).to_lowercase())
        });
    }

    fn album_files(&self, id: &str) -> Option<Vec<&FileEntry>> {
        Some(self.by_album.get(id)?.iter().map(|&i| &self.files[i]).collect())
    }
}

struct Shared {
    root: PathBuf,
    index_path: PathBuf,
    index: RwLock<Index>,
    scanning: AtomicBool,
    removed: AtomicBool,
    partial_scan: AtomicBool,
}

pub struct LocalProvider {
    id: SourceId,
    name: String,
    shared: Arc<Shared>,
}

/// Where a source's index lives.
fn index_path(id: &SourceId) -> PathBuf {
    crate::config::dir().join(format!("{id}.library.v1.bin"))
}

/// Deletes a removed source's index.
pub fn forget(id: &SourceId) {
    let path = index_path(id);
    let state = path.with_extension("state.json");
    for file in [state_backup_path(&state), state, legacy_path(&path), path] {
        std::fs::remove_file(file).ok();
    }
}

impl LocalProvider {
    /// Loads the saved index; with none saved yet (a new source), scans the folder first,
    /// so call it off the UI thread.
    pub fn new(config: &SourceConfig) -> Result<Self> {
        let root = PathBuf::from(&config.server);
        let index_path = index_path(&config.id);
        let index = load(&index_path, &root)?;
        Ok(Self {
            id: config.id.clone(),
            name: config.name(),
            shared: Arc::new(Shared {
                root, index_path, index: RwLock::new(index), scanning: AtomicBool::new(false),
                removed: AtomicBool::new(false), partial_scan: AtomicBool::new(false),
            }),
        })
    }

    fn credit(&self, name: String) -> Credit {
        Credit { id: ArtistId::new(self.id.clone(), hash(&name.to_lowercase())), name }
    }

    fn album_of(&self, id: &str, files: &[&FileEntry], index: &Index) -> Album {
        let first = files[0];
        let id = id.to_owned();
        Album {
            credits: vec![self.credit(album_artist(first))],
            id: AlbumId::new(self.id.clone(), id.clone()),
            name: album_name(first),
            artist: album_artist(first),
            year: files.iter().filter_map(|f| f.year).max(),
            song_count: files.len() as u32,
            duration: files.iter().map(|f| f.duration).sum(),
            cover: Some(CoverKey::new(self.id.clone(), id.clone())),
            starred: index.starred.get(&id).cloned(),
            user_rating: index.ratings.get(&id).copied().unwrap_or(0),
            disc_titles: Vec::new(),
            genre: files.iter().find_map(|f| f.genre.as_deref().map(str::to_owned)),
        }
    }

    fn track_of(&self, file: &FileEntry, index: &Index) -> Track {
        let key = album_key(file);
        let album_id = album_id(&key);
        Track {
            credits: vec![self.credit(track_artist(file))],
            id: TrackId::new(self.id.clone(), file.path.clone()),
            title: file.title.clone().unwrap_or_else(|| file_stem(&file.path)),
            artist: track_artist(file),
            album: album_name(file),
            track: file.track,
            disc_number: file.disc,
            duration: file.duration,
            cover: Some(CoverKey::new(self.id.clone(), album_id.clone())),
            album_id: AlbumId::new(self.id.clone(), album_id),
            starred: index.starred.get(&file.path).cloned(),
            playlist_entry: None,
            location: Some(self.shared.root.join(&file.path).display().to_string()),
            format: extension(&file.path),
        }
    }

    fn grouped<'a>(&self, index: &'a Index) -> impl Iterator<Item = (&'a str, Vec<&'a FileEntry>)> {
        index.album_order.iter().map(|id| (id.as_str(), index.album_files(id).unwrap()))
    }

    fn albums_where(&self, keep: impl Fn(&[&FileEntry]) -> bool) -> Vec<Album> {
        let index = self.shared.index.read().unwrap();
        self.grouped(&index)
            .filter(|(_, files)| keep(files))
            .map(|(key, files)| self.album_of(key, &files, &index))
            .collect()
    }

    fn save(&self, index: &Index) -> Result<()> {
        anyhow::ensure!(!self.shared.removed.load(Ordering::Acquire), "Library was removed");
        save_state(&self.shared.index_path, index)
    }

    fn resolve_playlist(&self, pl: &LocalPlaylist, index: &Index) -> (Playlist, Vec<Track>) {
        let mut tracks = Vec::with_capacity(pl.tracks.len());
        let mut duration = 0u32;
        let mut cover = None;
        for (raw_ix, path) in pl.tracks.iter().enumerate() {
            let Ok(pos) = index.files.binary_search_by(|f| f.path.as_str().cmp(path.as_str())) else {
                continue;
            };
            let mut track = self.track_of(&index.files[pos], index);
            track.playlist_entry = Some(raw_ix.to_string());
            duration = duration.saturating_add(track.duration);
            if cover.is_none() {
                cover = track.cover.clone();
            }
            tracks.push(track);
        }
        let playlist = Playlist {
            id: PlaylistId::new(self.id.clone(), pl.id.clone()),
            name: pl.name.clone(),
            song_count: tracks.len() as u32,
            duration,
            cover,
            editable: true,
        };
        (playlist, tracks)
    }

    /// Exports a local playlist as extended M3U8 with paths relative to the library root.
    #[allow(dead_code)]
    pub fn export_m3u8(&self, id: &PlaylistId) -> Result<String> {
        let (_, tracks) = self.playlist(id)?;
        let mut out = String::from("#EXTM3U\n");
        for track in tracks {
            out.push_str(&format!(
                "#EXTINF:{},{} - {}\n{}\n",
                track.duration, track.artist, track.title, track.id.id
            ));
        }
        Ok(out)
    }

    /// Imports an M3U/M3U8 playlist, matching entries against indexed files in this library.
    #[allow(dead_code)]
    pub fn import_m3u8(&self, name: &str, m3u8: &str) -> Result<PlaylistId> {
        let root_norm = self.shared.root.to_string_lossy().replace('\\', "/");
        let root_prefix = root_norm.trim_end_matches('/');
        let songs: Vec<TrackId> = {
            let index = self.shared.index.read().unwrap();
            let mut matched = Vec::new();
            for raw in m3u8.lines() {
                let line = raw.trim().trim_start_matches('\u{feff}');
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let normalized = line.replace('\\', "/");
                let rel = normalized
                    .strip_prefix(root_prefix)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .unwrap_or(normalized.as_str())
                    .trim_start_matches("./");
                if index.files.binary_search_by(|f| f.path.as_str().cmp(rel)).is_ok() {
                    matched.push(TrackId::new(self.id.clone(), rel));
                }
            }
            matched
        };
        self.create_playlist(name, &songs)
    }
}

impl Provider for LocalProvider {
    fn id(&self) -> &SourceId {
        &self.id
    }

    fn kind(&self) -> SourceKind {
        SourceKind::Local
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn shape(&self) -> LibraryShape {
        LibraryShape::Catalog
    }

    fn ping(&self) -> Result<()> {
        if !self.shared.root.is_dir() {
            bail!("Folder not found: {}", self.shared.root.display());
        }
        Ok(())
    }

    fn albums(&self, which: AlbumList) -> Result<Vec<Album>> {
        let mut albums = self.albums_where(|_| true);
        let index = self.shared.index.read().unwrap();
        let plays = |album: &Album| index.plays.get(&album.id.id).copied().unwrap_or_default();
        match which {
            AlbumList::All => {}
            AlbumList::Random => fastrand::shuffle(&mut albums),
            AlbumList::Newest => {
                let newest: HashMap<String, u64> = self
                    .grouped(&index)
                    .map(|(key, files)| (key.to_owned(), files.iter().map(|f| f.mtime).max().unwrap_or(0)))
                    .collect();
                albums.sort_by_key(|a| std::cmp::Reverse(newest.get(&a.id.id).copied().unwrap_or(0)));
            }
            AlbumList::Recent => {
                albums.retain(|a| plays(a).count > 0);
                albums.sort_by_key(|a| std::cmp::Reverse(plays(a).last));
            }
            AlbumList::Frequent => {
                albums.retain(|a| plays(a).count > 0);
                albums.sort_by_key(|a| std::cmp::Reverse(plays(a).count));
            }
        }
        Ok(albums)
    }

    fn album(&self, id: &AlbumId) -> Result<(Album, Vec<Track>)> {
        let index = self.shared.index.read().unwrap();
        let files = index.album_files(&id.id).context("this album is no longer in the folder")?;
        let tracks = files.iter().map(|f| self.track_of(f, &index)).collect();
        Ok((self.album_of(&id.id, &files, &index), tracks))
    }

    fn artists(&self) -> Result<Vec<Artist>> {
        let mut artists: BTreeMap<String, Artist> = BTreeMap::new();
        for album in self.albums_where(|_| true) {
            let artist = artists.entry(album.artist.to_lowercase()).or_insert_with(|| Artist {
                id: ArtistId::new(self.id.clone(), hash(&album.artist.to_lowercase())),
                name: album.artist.clone(),
                album_count: 0,
                cover: album.cover.clone(),
            });
            artist.album_count += 1;
        }
        Ok(artists.into_values().collect())
    }

    fn artist_albums(&self, id: &ArtistId) -> Result<Vec<Album>> {
        // Their own albums, and those they only have songs on.
        let by = |name: String| hash(&name.to_lowercase()) == id.id;
        Ok(self.albums_where(|files| by(album_artist(files[0])) || files.iter().any(|file| by(track_artist(file)))))
    }

    fn genres(&self) -> Result<Vec<Genre>> {
        let index = self.shared.index.read().unwrap();
        let mut genres: BTreeMap<String, Genre> = BTreeMap::new();
        for (_, files) in self.grouped(&index) {
            let mut seen = Vec::new();
            for genre in files.iter().filter_map(|f| f.genre.as_deref()) {
                let entry = genres.entry(genre.to_owned()).or_insert_with(|| Genre {
                    id: GenreId::new(self.id.clone(), genre),
                    name: genre.to_owned(),
                    album_count: 0,
                    song_count: 0,
                });
                entry.song_count += 1;
                if !seen.contains(&genre) {
                    seen.push(genre);
                    entry.album_count += 1;
                }
            }
        }
        Ok(genres.into_values().collect())
    }

    fn genre_albums(&self, genre: &GenreId) -> Result<Vec<Album>> {
        Ok(self.albums_where(|files| files.iter().any(|f| f.genre.as_deref() == Some(genre.id.as_str()))))
    }

    fn year_albums(&self, from: u16, to: u16) -> Result<Vec<Album>> {
        let (lo, hi) = (from.min(to) as i32, from.max(to) as i32);
        Ok(self.albums_where(|files| files.iter().filter_map(|f| f.year).max().is_some_and(|y| (lo..=hi).contains(&y))))
    }

    fn search(&self, query: &str) -> Result<SearchResults> {
        let query = query.trim().to_lowercase();
        let hit = |text: &str| text.to_lowercase().contains(&query);
        let albums = self.albums_where(|files| hit(&album_name(files[0])) || hit(&album_artist(files[0])));
        let mut artists = self.artists()?;
        artists.retain(|artist| hit(&artist.name));
        let index = self.shared.index.read().unwrap();
        let tracks = index
            .files
            .iter()
            .filter(|f| {
                f.title.as_deref().map_or_else(|| hit(&file_stem(&f.path)), hit)
                    || f.artist.as_deref().map_or_else(|| hit(&album_artist(f)), hit)
                    || f.album.as_deref().map_or_else(|| hit(&album_name(f)), hit)
            })
            .map(|f| self.track_of(f, &index))
            .collect();
        Ok(SearchResults { artists, albums, tracks, videos: Vec::new() })
    }

    fn starred(&self) -> Result<SearchResults> {
        let albums = {
            let index = self.shared.index.read().unwrap();
            let starred: HashSet<String> = index.starred.keys().cloned().collect();
            drop(index);
            self.albums_where(|files| starred.contains(&album_id(&album_key(files[0]))))
        };
        let index = self.shared.index.read().unwrap();
        let tracks = index
            .files
            .iter()
            .filter(|f| index.starred.contains_key(&f.path))
            .map(|f| self.track_of(f, &index))
            .collect();
        Ok(SearchResults { artists: Vec::new(), albums, tracks, videos: Vec::new() })
    }

    fn set_rating(&self, album: &AlbumId, rating: u8) -> Result<()> {
        let mut index = self.shared.index.write().unwrap();
        let previous = index.ratings.remove(&album.id);
        if rating != 0 {
            index.ratings.insert(album.id.clone(), rating);
        }
        if let Err(error) = self.save(&index) {
            index.ratings.remove(&album.id);
            if let Some(value) = previous { index.ratings.insert(album.id.clone(), value); }
            return Err(error);
        }
        Ok(())
    }

    fn set_starred(&self, item: ItemRef<'_>, on: bool) -> Result<()> {
        let key = match item {
            ItemRef::Track(id) => id.id.clone(),
            ItemRef::Album(id) => id.id.clone(),
        };
        let mut index = self.shared.index.write().unwrap();
        let previous = index.starred.remove(&key);
        if on {
            index.starred.insert(key.clone(), now().to_string());
        }
        if let Err(error) = self.save(&index) {
            index.starred.remove(&key);
            if let Some(value) = previous { index.starred.insert(key, value); }
            return Err(error);
        }
        Ok(())
    }

    fn scrobble(&self, track: &TrackId, submission: bool) -> Result<()> {
        if !submission {
            return Ok(());
        }
        {
            let mut index = self.shared.index.write().unwrap();
            let Ok(row) = index.files.binary_search_by(|f| f.path.cmp(&track.id)) else {
                return Ok(());
            };
            let album = album_id(&album_key(&index.files[row]));
            let plays = index.plays.entry(album).or_default();
            plays.last = now();
            plays.count += 1;
            self.save(&index)
        }
    }

    fn cover(&self, cover: &CoverKey, _size: u32) -> Result<Vec<u8>> {
        let first = {
            let index = self.shared.index.read().unwrap();
            let files = index.album_files(&cover.id).context("no such album")?;
            self.shared.root.join(&files[0].path)
        };
        if let Ok(file) = lofty::read_from_path(&first)
            && let Some(picture) = file.primary_tag().or(file.first_tag()).and_then(|t| t.pictures().first())
        {
            return Ok(picture.data().to_vec());
        }
        let folder = first.parent().context("no folder")?;
        for entry in std::fs::read_dir(folder)?.flatten() {
            let path = entry.path();
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
            if COVERS.contains(&stem.as_str()) && matches!(ext.as_str(), "jpg" | "jpeg" | "png") {
                return Ok(std::fs::read(path)?);
            }
        }
        bail!("no cover art")
    }

    /// An `.lrc` file beside the song, else lyrics in its tags.
    fn lyrics(&self, track: &Track) -> Result<Option<crate::lyrics::Lyrics>> {
        let path = self.shared.root.join(&track.id.id);
        if let Ok(text) = std::fs::read_to_string(path.with_extension("lrc")) {
            if let Some(found) = crate::lyrics::parse(&text) {
                return Ok(Some(found));
            }
        }
        let Ok(file) = lofty::read_from_path(&path) else { return Ok(None) };
        let text = file.tags().iter().find_map(|tag| tag.get_string(lofty::tag::ItemKey::Lyrics).map(str::to_owned));
        Ok(text.as_deref().and_then(crate::lyrics::parse))
    }

    fn audio(&self, track: &Track) -> Result<AudioStream> {
        let path = self.shared.root.join(&track.id.id);
        let file = std::fs::File::open(&path).with_context(|| format!("opening {}", path.display()))?;
        let reopen: crate::provider::Reopen = std::sync::Arc::new(move |at| {
            use std::io::{Seek, SeekFrom};
            let mut file = std::fs::File::open(&path)?;
            file.seek(SeekFrom::Start(at))?;
            Ok(Box::new(file) as Box<dyn std::io::Read + Send>)
        });
        Ok(AudioStream {
            length: Some(file.metadata()?.len()),
            format: extension(&track.id.id).unwrap_or_default(),
            body: Box::new(file),
            reopen: Some(reopen),
            live: false,
        })
    }

    fn has_playlists(&self) -> bool {
        true
    }

    fn can_add_to_playlists(&self) -> bool {
        true
    }

    fn playlists(&self) -> Result<Vec<Playlist>> {
        let index = self.shared.index.read().unwrap();
        Ok(index
            .playlists
            .iter()
            .map(|pl| self.resolve_playlist(pl, &index).0)
            .collect())
    }

    fn playlist(&self, id: &PlaylistId) -> Result<(Playlist, Vec<Track>)> {
        anyhow::ensure!(id.source() == &self.id, "Playlist belongs to another source");
        let index = self.shared.index.read().unwrap();
        let pl = index
            .playlists
            .iter()
            .find(|pl| pl.id == id.id)
            .context("Playlist not found")?;
        Ok(self.resolve_playlist(pl, &index))
    }

    fn create_playlist(&self, name: &str, songs: &[TrackId]) -> Result<PlaylistId> {
        let name = name.trim();
        anyhow::ensure!(!name.is_empty(), "Playlist name cannot be empty");
        anyhow::ensure!(
            songs.iter().all(|s| s.source() == &self.id),
            "All tracks must belong to this local library"
        );
        let mut index = self.shared.index.write().unwrap();
        let id = loop {
            let candidate = format!("{:016x}", fastrand::u64(..));
            if !index.playlists.iter().any(|pl| pl.id == candidate) {
                break candidate;
            }
        };
        let ts = now();
        index.playlists.push(LocalPlaylist {
            id: id.clone(),
            name: name.to_owned(),
            tracks: songs.iter().map(|s| s.id.clone()).collect(),
            created_at: ts,
            updated_at: ts,
        });
        if let Err(error) = self.save(&index) {
            index.playlists.pop();
            return Err(error);
        }
        Ok(PlaylistId::new(self.id.clone(), id))
    }

    fn update_playlist(
        &self,
        id: &PlaylistId,
        name: Option<&str>,
        add: &[TrackId],
    ) -> Result<()> {
        anyhow::ensure!(id.source() == &self.id, "Playlist belongs to another source");
        anyhow::ensure!(
            add.iter().all(|s| s.source() == &self.id),
            "All tracks must belong to this local library"
        );
        let mut index = self.shared.index.write().unwrap();
        let pos = index
            .playlists
            .iter()
            .position(|pl| pl.id == id.id)
            .context("Playlist not found")?;
        let previous = index.playlists[pos].clone();
        if let Some(new_name) = name {
            let trimmed = new_name.trim();
            anyhow::ensure!(!trimmed.is_empty(), "Playlist name cannot be empty");
            index.playlists[pos].name = trimmed.to_owned();
        }
        index.playlists[pos]
            .tracks
            .extend(add.iter().map(|s| s.id.clone()));
        index.playlists[pos].updated_at = now();
        if let Err(error) = self.save(&index) {
            index.playlists[pos] = previous;
            return Err(error);
        }
        Ok(())
    }

    fn remove_playlist_entry(&self, id: &PlaylistId, row: &PlaylistRemoval) -> Result<()> {
        anyhow::ensure!(id.source() == &self.id, "Playlist belongs to another source");
        let mut index = self.shared.index.write().unwrap();
        let pos = index
            .playlists
            .iter()
            .position(|pl| pl.id == id.id)
            .context("Playlist not found")?;
        let (_, latest) = self.resolve_playlist(&index.playlists[pos], &index);
        anyhow::ensure!(
            row.matches(&latest),
            "Playlist changed. Reopen it before removing a track."
        );
        let raw_ix = row
            .entry
            .as_deref()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&ix| {
                index.playlists[pos]
                    .tracks
                    .get(ix)
                    .map(String::as_str)
                    == Some(row.tracks[row.index].as_str())
            })
            .context("Playlist entry no longer matches. Reopen the playlist.")?;
        let previous = index.playlists[pos].clone();
        index.playlists[pos].tracks.remove(raw_ix);
        index.playlists[pos].updated_at = now();
        if let Err(error) = self.save(&index) {
            index.playlists[pos] = previous;
            return Err(error);
        }
        Ok(())
    }

    fn can_reorder_playlists(&self) -> bool {
        true
    }

    fn reorder_playlist(&self, id: &PlaylistId, from: usize, to: usize) -> Result<()> {
        anyhow::ensure!(id.source() == &self.id, "Playlist belongs to another source");
        let mut index = self.shared.index.write().unwrap();
        let pos = index
            .playlists
            .iter()
            .position(|pl| pl.id == id.id)
            .context("Playlist not found")?;
        let (_, latest) = self.resolve_playlist(&index.playlists[pos], &index);
        anyhow::ensure!(
            from < latest.len() && to < latest.len(),
            "Playlist reorder index out of bounds"
        );
        if from == to {
            return Ok(());
        }
        let raw_from = latest[from]
            .playlist_entry
            .as_deref()
            .and_then(|s| s.parse::<usize>().ok())
            .context("Missing playlist entry index")?;
        let raw_to = latest[to]
            .playlist_entry
            .as_deref()
            .and_then(|s| s.parse::<usize>().ok())
            .context("Missing playlist entry index")?;
        let previous = index.playlists[pos].clone();
        let item = index.playlists[pos].tracks.remove(raw_from);
        index.playlists[pos].tracks.insert(raw_to, item);
        index.playlists[pos].updated_at = now();
        if let Err(error) = self.save(&index) {
            index.playlists[pos] = previous;
            return Err(error);
        }
        Ok(())
    }

    fn delete_playlist(&self, id: &PlaylistId) -> Result<()> {
        anyhow::ensure!(id.source() == &self.id, "Playlist belongs to another source");
        let mut index = self.shared.index.write().unwrap();
        let pos = index
            .playlists
            .iter()
            .position(|pl| pl.id == id.id)
            .context("Playlist not found")?;
        let removed = index.playlists.remove(pos);
        if let Err(error) = self.save(&index) {
            index.playlists.insert(pos, removed);
            return Err(error);
        }
        Ok(())
    }

    fn before_removal(&self) {
        // Wait for an in-flight disk commit. Later writers must see the tombstone.
        let _writer = self.shared.index.write().unwrap();
        self.shared.removed.store(true, Ordering::Release);
    }

    fn start_scan(&self) -> Result<()> {
        self.ping()?;
        if self.shared.scanning.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let shared = self.shared.clone();
        std::thread::spawn(move || {
            let old = shared.index.read().unwrap().files.clone();
            let (files, partial) = scan(&shared.root, &old);
            drop(old);
            let next = reindexed(Index { files, ..Default::default() });
            {
                let mut index = shared.index.write().unwrap();
                if !shared.removed.load(Ordering::Acquire) {
                    if let Err(e) = save(&shared.index_path, &next) {
                        eprintln!("local: cannot save the index: {e:#}");
                    }
                    index.files = next.files;
                    index.by_album = next.by_album;
                    index.album_order = next.album_order;
                    shared.partial_scan.store(partial, Ordering::Release);
                }
            }
            shared.scanning.store(false, Ordering::SeqCst);
        });
        Ok(())
    }

    fn scanning(&self) -> Result<bool> {
        let scanning = self.shared.scanning.load(Ordering::SeqCst);
        if !scanning && self.shared.partial_scan.load(Ordering::Acquire) {
            bail!("Some folders or tracks could not be read. Previous entries were kept.");
        }
        Ok(scanning)
    }
}

/// Every audio file under `root`, reusing `old`'s tags for files whose size and time
/// haven't changed. Retain cached entries below unreadable paths, but drop confirmed deletions.
fn scan(root: &Path, old: &[FileEntry]) -> (Vec<FileEntry>, bool) {
    let mut failed = HashSet::new();
    let mut old: HashMap<&str, &FileEntry> = old.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut files = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            failed.insert(dir);
            continue;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                failed.insert(dir.clone());
                continue;
            };
            let path = entry.path();
            // Hidden files include the tag editor's temporary copies.
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else { failed.insert(path); continue };
            if kind.is_dir() {
                dirs.push(path);
                continue;
            }
            if !extension(&path.to_string_lossy()).is_some_and(|e| AUDIO.contains(&e.as_str())) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { failed.insert(path); continue };
            let Ok(relative) = path.strip_prefix(root) else { continue };
            let relative: Vec<_> = relative.components().map(|c| c.as_os_str().to_string_lossy()).collect();
            let relative = relative.join("/");
            let (size, mtime) = (meta.len(), meta.modified().map(secs).unwrap_or(0));
            match old.get(relative.as_str()) {
                Some(entry) if entry.size == size && entry.mtime == mtime => files.push((*entry).clone()),
                _ => {
                    if let Some(entry) = read(&path, relative, size, mtime) {
                        files.push(entry);
                    } else {
                        failed.insert(path);
                    }
                }
            }
        }
    }
    if !failed.is_empty() {
        eprintln!("local: could not read {} paths in {}", failed.len(), root.display());
        for entry in &files {
            old.remove(entry.path.as_str());
        }
        for entry in old.into_values() {
            if root.join(&entry.path).ancestors().any(|ancestor| failed.contains(ancestor)) {
                files.push(entry.clone());
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    (files, !failed.is_empty())
}

fn read(path: &Path, relative: String, size: u64, mtime: u64) -> Option<FileEntry> {
    if matches!(extension(&relative).as_deref(), Some("webm" | "mka")) {
        return read_matroska(path, relative, size, mtime);
    }
    let file = lofty::read_from_path(path).ok()?;
    let duration = file.properties().duration().as_secs() as u32;
    let tag = file.primary_tag().or(file.first_tag());
    let text = |f: fn(&lofty::tag::Tag) -> Option<std::borrow::Cow<'_, str>>| {
        tag.and_then(f).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    };
    Some(FileEntry {
        path: relative,
        size,
        mtime,
        title: text(|t| t.title()),
        artist: text(|t| t.artist()).map(Arc::from),
        album: text(|t| t.album()).map(Arc::from),
        album_artist: tag
            .and_then(|t| t.get_string(lofty::tag::ItemKey::AlbumArtist))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()).map(Arc::from),
        genre: text(|t| t.genre()).map(Arc::from),
        year: tag.and_then(|t| t.date()).map(|d| d.year as i32),
        track: tag.and_then(|t| t.track()),
        disc: tag.and_then(|t| t.disk()),
        duration,
    })
}

// Lofty does not read WebM or Matroska. Probe the container without decoding audio.
fn read_matroska(path: &Path, relative: String, size: u64, mtime: u64) -> Option<FileEntry> {
    use symphonia::core::{formats::TrackType, io::MediaSourceStream, meta::StandardTag};

    let source = MediaSourceStream::new(Box::new(std::fs::File::open(path).ok()?), Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(&Default::default(), source, Default::default(), Default::default()).ok()?;
    let id = format.default_track(TrackType::Audio)?.id;
    let info = format.media_info();
    let duration = info.time_base.zip(info.duration)
        .and_then(|(base, ticks)| base.calc_duration(ticks))
        .and_then(|time| time.as_secs().try_into().ok())
        .unwrap_or_default();
    let mut entry = FileEntry { path: relative, size, mtime, duration, ..Default::default() };
    let mut metadata = format.metadata();
    if let Some(revision) = metadata.skip_to_latest() {
        let track_tags = revision.per_track.iter().filter(|track| track.track_id == u64::from(id))
            .flat_map(|track| &track.metadata.tags);
        for tag in revision.media.tags.iter().chain(track_tags) {
            match &tag.std {
                Some(StandardTag::TrackTitle(v)) => entry.title = Some(v.to_string()),
                Some(StandardTag::Artist(v)) => entry.artist = Some(Arc::from(v.as_str())),
                Some(StandardTag::Album(v)) => entry.album = Some(Arc::from(v.as_str())),
                Some(StandardTag::AlbumArtist(v)) => entry.album_artist = Some(Arc::from(v.as_str())),
                Some(StandardTag::Genre(v)) => entry.genre = Some(Arc::from(v.as_str())),
                Some(StandardTag::TrackNumber(v)) => entry.track = (*v).try_into().ok(),
                Some(StandardTag::DiscNumber(v)) => entry.disc = (*v).try_into().ok(),
                _ => {}
            }
        }
    }
    Some(entry)
}

fn reindexed(mut index: Index) -> Index {
    index.reindex();
    index
}

// The version in the filename covers both the codec and FileEntry layout.
fn legacy_path(path: &Path) -> PathBuf {
    path.with_extension("").with_extension("json")
}

fn load(path: &Path, root: &Path) -> Result<Index> {
    let state_path = path.with_extension("state.json");
    let legacy = legacy_path(path);
    let legacy_index = if !state_path.try_exists()? && legacy.try_exists()? {
        // Keep the original legacy file untouched until both current snapshots are written.
        Some(serde_json::from_slice::<Index>(&std::fs::read(&legacy)?)
            .context("reading legacy library")?)
    } else {
        None
    };
    let mut index = Index::default();
    if let Some(legacy) = legacy_index {
        index.starred = legacy.starred;
        index.ratings = legacy.ratings;
        index.plays = legacy.plays;
        index.playlists = legacy.playlists;
        index.files = legacy.files;
    } else {
        let state = recover_state(&state_path)?;
        index.starred = state.starred;
        index.ratings = state.ratings;
        index.plays = state.plays;
        index.playlists = state.playlists;
    }

    if path.try_exists()? {
        let bytes = std::fs::read(path).context("reading binary library")?;
        let restored = bitcode::deserialize::<Snapshot>(&bytes)
            .map_err(anyhow::Error::from)
            .and_then(|snapshot| restore(snapshot, &mut index))
            .and_then(|()| validate_index(&index));
        match restored {
            Ok(()) => return Ok(index),
            Err(error) => {
                let preserved = preserve(path).context("preserving corrupt library index")?;
                eprintln!("local library index was corrupt ({}); preserved at {}", error, preserved.display());
                // `restore` can fail after resolving some rows; none of that partial result
                // is a usable cache. Keep only playback state and rebuild the disposable part.
                index.files.clear();
                index.by_album.clear();
                index.album_order.clear();
            }
        }
    }

    if index.files.is_empty() {
        if !root.is_dir() {
            bail!("Folder not found: {}", root.display());
        }
        index.files = scan(root, &[]).0;
    }
    index.reindex();
    validate_index(&index)?;
    if let Err(error) = save(path, &index) {
        eprintln!("could not save local library index {}: {error:#}", path.display());
    }
    if let Err(error) = save_state(path, &index) {
        eprintln!("could not save local playback state {}: {error:#}", path.display());
    }
    Ok(index)
}

fn save_state(path: &Path, index: &Index) -> Result<()> {
    let state_path = path.with_extension("state.json");
    let backup = state_backup_path(&state_path);
    if state_path.try_exists()? {
        let old = std::fs::read(&state_path)?;
        if serde_json::from_slice::<PlaybackState>(&old).is_ok() {
            replace(&backup, &old).context("saving playback state backup")?;
        } else {
            let preserved = preserve(&state_path).context("preserving corrupt playback state")?;
            eprintln!("corrupt playback state preserved at {}", preserved.display());
        }
    }
    let state = PlaybackState {
        starred: index.starred.clone(),
        ratings: index.ratings.clone(),
        plays: index.plays.clone(),
        playlists: index.playlists.clone(),
    };
    replace(&state_path, &serde_json::to_vec(&state)?)
}

fn state_backup_path(path: &Path) -> PathBuf {
    path.with_extension("state.json.bak")
}

fn recover_state(path: &Path) -> Result<PlaybackState> {
    if path.try_exists()? {
        let bytes = std::fs::read(path).context("reading playback state")?;
        match serde_json::from_slice::<PlaybackState>(&bytes).context("decoding playback state") {
            Ok(state) => return Ok(state),
            Err(error) => {
                let preserved = preserve(path).context("preserving corrupt playback state")?;
                eprintln!("playback state was corrupt ({}); preserved at {}", error, preserved.display());
            }
        }
    }
    let backup = state_backup_path(path);
    if backup.try_exists()? {
        let bytes = std::fs::read(&backup).context("reading playback state backup")?;
        match serde_json::from_slice::<PlaybackState>(&bytes).context("decoding playback state backup") {
            Ok(state) => {
                if let Err(error) = replace(path, &serde_json::to_vec(&state)?) {
                    eprintln!("loaded playback state backup but could not restore primary file: {error:#}");
                }
                return Ok(state);
            }
            Err(error) => {
                let preserved = preserve(&backup).context("preserving corrupt playback state backup")?;
                eprintln!("playback state backup was corrupt ({}); preserved at {}", error, preserved.display());
            }
        }
    }
    Ok(PlaybackState::default())
}

fn validate_index(index: &Index) -> Result<()> {
    let mut seen = vec![false; index.files.len()];
    for (id, rows) in &index.by_album {
        if rows.is_empty() {
            bail!("library album has no tracks");
        }
        let mut previous: Option<usize> = None;
        for &row in rows {
            let file = index.files.get(row).context("invalid library album position")?;
            if std::mem::replace(&mut seen[row], true) || album_id(&album_key(file)) != *id {
                bail!("library album positions do not match tracks");
            }
            if let Some(previous) = previous {
                let prior = &index.files[previous];
                if (prior.disc, prior.track, &prior.path) > (file.disc, file.track, &file.path) {
                    bail!("library album tracks are out of order");
                }
            }
            previous = Some(row);
        }
    }
    if seen.contains(&false) || index.album_order.len() != index.by_album.len() {
        bail!("incomplete library album index");
    }
    let mut ordered = HashSet::new();
    if index.album_order.iter().any(|id| !index.by_album.contains_key(id) || !ordered.insert(id)) {
        bail!("invalid library album ordering");
    }
    Ok(())
}

fn preserve(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let recovery = parent.join("recovery");
    std::fs::create_dir_all(&recovery)?;
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let preserved = recovery.join(format!("{name}.{timestamp}.{}.{}.corrupt", std::process::id(), fastrand::u64(..)));
    std::fs::rename(path, &preserved)?;
    Ok(preserved)
}

// Persist the ordering as well as the tags so opening a library needs no sorting.
type Snapshot = (Vec<Arc<str>>, Vec<FileEntry<usize>>, Vec<(String, Vec<usize>)>);

fn restore((tags, files, albums): Snapshot, index: &mut Index) -> Result<()> {
    let resolve = |id: Option<usize>| {
        id.map(|i| tags.get(i).cloned().context("invalid library tag index")).transpose()
    };
    index.files = Vec::with_capacity(files.len());
    for f in files {
        index.files.push(FileEntry {
            path: f.path,
            title: f.title,
            artist: resolve(f.artist)?,
            album: resolve(f.album)?,
            album_artist: resolve(f.album_artist)?,
            genre: resolve(f.genre)?,
            size: f.size, mtime: f.mtime, year: f.year, track: f.track,
            disc: f.disc, duration: f.duration,
        });
    }
    let mut seen = vec![false; index.files.len()];
    for (id, rows) in albums {
        if rows.is_empty() || rows.iter().any(|&i| i >= seen.len() || std::mem::replace(&mut seen[i], true)) {
            bail!("invalid library album positions");
        }
        index.album_order.push(id.clone());
        if index.by_album.insert(id, rows).is_some() {
            bail!("duplicate library album");
        }
    }
    if seen.contains(&false) {
        bail!("incomplete library album index");
    }
    Ok(())
}

fn save<'a>(path: &Path, index: &'a Index) -> Result<()> {
    let mut tags = HashMap::new();
    let mut strings = Vec::new();
    let mut intern = |tag: Option<&'a str>| tag.map(|text| {
        *tags.entry(text).or_insert_with(|| {
            strings.push(text);
            strings.len() - 1
        })
    });
    let files: Vec<_> = index.files.iter().map(|f| FileEntry {
        path: f.path.as_str(),
        title: f.title.as_deref(),
        artist: intern(f.artist.as_deref()),
        album: intern(f.album.as_deref()),
        album_artist: intern(f.album_artist.as_deref()),
        genre: intern(f.genre.as_deref()),
        size: f.size, mtime: f.mtime, year: f.year, track: f.track,
        disc: f.disc, duration: f.duration,
    }).collect();
    let albums: Vec<_> = index.album_order.iter().map(|id| (id, &index.by_album[id])).collect();
    replace(path, &bitcode::serialize(&(strings, files, albums))?)
}

// ponytail: groups by album artist (else artist) + album, so an untagged compilation
// splits per artist; group by folder too if that bites.
fn album_key(file: &FileEntry) -> String {
    format!("{}\0{}", album_artist(file).to_lowercase(), album_name(file).to_lowercase())
}

fn album_id(key: &str) -> String {
    hash(key)
}

pub(crate) fn album_id_for_tags(
    album_artist: &str,
    artist: &str,
    album: &str,
    path: Option<&Path>,
) -> String {
    let aa = if !album_artist.trim().is_empty() {
        album_artist.trim()
    } else if !artist.trim().is_empty() {
        artist.trim()
    } else {
        "Unknown artist"
    };
    let al = if !album.trim().is_empty() {
        album.trim().to_owned()
    } else if let Some(p) = path {
        p.parent()
            .and_then(|d| d.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("Unknown album")
            .to_owned()
    } else {
        "Unknown album".to_owned()
    };
    album_id(&format!("{}\0{}", aa.to_lowercase(), al.to_lowercase()))
}

fn album_artist(file: &FileEntry) -> String {
    file.album_artist.as_deref().or(file.artist.as_deref()).unwrap_or("Unknown artist").to_owned()
}

fn track_artist(file: &FileEntry) -> String {
    file.artist.as_deref().map(str::to_owned).unwrap_or_else(|| album_artist(file))
}

/// The album tag, else the folder the file is in.
fn album_name(file: &FileEntry) -> String {
    file.album.as_deref().map(str::to_owned).unwrap_or_else(|| {
        let mut parts = file.path.rsplit('/');
        parts.next();
        parts.next().unwrap_or("Unknown album").to_owned()
    })
}

fn file_stem(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem).to_owned()
}

fn extension(path: &str) -> Option<String> {
    let name = path.rsplit(['/', '\\']).next()?;
    name.rsplit_once('.').map(|(_, ext)| ext.to_lowercase())
}

fn hash(text: &str) -> String {
    format!("{:x}", md5::compute(text))[..16].to_owned()
}

fn secs(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn now() -> u64 {
    secs(SystemTime::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tags::{self, Fields};

    #[test]
    fn failed_reads_preserve_old_tags_and_real_deletions_disappear() {
        let root = std::env::temp_dir().join(format!("larplayer-partial-{}", fastrand::u64(..)));
        let old = vec![FileEntry { path: "a.flac".into(), title: Some("Known".into()), ..Default::default() }];
        assert_eq!(scan(&root, &old), (old.clone(), true));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.flac"), b"temporarily unreadable").unwrap();
        assert_eq!(scan(&root, &old), (old.clone(), true));
        std::fs::remove_file(root.join("a.flac")).unwrap();
        assert_eq!(scan(&root, &old), (Vec::new(), false));
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn indexes_opus_in_ogg_and_webm() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let (files, _) = scan(&root, &[]);
        for name in ["tone.webm", "tone.opus"] {
            let entry = files.iter().find(|entry| entry.path == name).expect(name);
            assert_eq!(entry.duration, 1, "{name}");
        }
    }

    #[test]
    fn legacy_library_migrates_without_rewriting_user_data() {
        let id = SourceId::new(format!("migration-{}", fastrand::u64(..)));
        let path = index_path(&id);
        let legacy = crate::config::dir().join(format!("{id}.library.json"));
        assert_eq!(legacy_path(&path), legacy);
        let original = br#"{"files":[{"path":"01.flac","size":1,"mtime":2,"duration":3,
            "artist":"Band","album_artist":"Band","title":"Song","album":"Record"}],
            "ratings":{"album":4},"starred":{"01.flac":"100"},"plays":{"album":{"last":9,"count":3}}}"#;
        replace(&legacy, original).unwrap();
        let mut index = load(&path, Path::new("")).unwrap();
        assert_eq!(index.starred["01.flac"], "100");
        let snapshot = std::fs::read(&path).unwrap();
        index.starred.clear();
        save_state(&path, &index).unwrap();
        let reopened = load(&path, Path::new("")).unwrap();
        assert!(reopened.starred.is_empty());
        assert_eq!(reopened.ratings["album"], 4);
        assert_eq!(reopened.plays["album"].count, 3);
        assert_eq!(index.files, reopened.files);
        assert_eq!(index.by_album, reopened.by_album);
        let f = &reopened.files[0];
        assert!(Arc::ptr_eq(f.artist.as_ref().unwrap(), f.album_artist.as_ref().unwrap()));
        assert_eq!(std::fs::read(&path).unwrap(), snapshot);
        assert_eq!(std::fs::read(&legacy).unwrap(), original);
        forget(&id);
        assert!(!legacy.exists() && !path.exists() && !path.with_extension("state.json").exists());
    }

    #[test]
    fn invalid_snapshot_references_are_rejected() {
        let bad_tag = FileEntry { artist: Some(1), ..Default::default() };
        assert!(restore((vec![], vec![bad_tag], vec![]), &mut Index::default()).is_err());
        let albums = vec![("missing".into(), vec![0])];
        assert!(restore((vec![], vec![], albums), &mut Index::default()).is_err());
    }

    #[test]
    fn corrupt_index_is_preserved_and_rebuilt_without_losing_playback_state() {
        let dir = std::env::temp_dir().join(format!("larplayer-recovery-{}", fastrand::u64(..)));
        let root = dir.join("music");
        std::fs::create_dir_all(&root).unwrap();
        let path = dir.join("source.library.v1.bin");
        let state_path = path.with_extension("state.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, b"not a bitcode snapshot").unwrap();
        let state = PlaybackState {
            starred: HashMap::from([("album".into(), "yesterday".into())]),
            ratings: HashMap::from([("album".into(), 5)]),
            plays: HashMap::from([("album".into(), Plays { last: 42, count: 7 })]),
            ..Default::default()
        };
        std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();

        let loaded = load(&path, &root).unwrap();
        assert!(loaded.files.is_empty());
        assert_eq!(loaded.starred["album"], "yesterday");
        assert_eq!(loaded.ratings["album"], 5);
        assert_eq!(loaded.plays["album"].count, 7);
        assert!(path.exists());
        let recovery = dir.join("recovery");
        let preserved = std::fs::read_dir(recovery).unwrap().next().unwrap().unwrap().path();
        assert_eq!(std::fs::read(preserved).unwrap(), b"not a bitcode snapshot");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_playback_state_restores_backup_and_preserves_bad_copy() {
        let dir = std::env::temp_dir().join(format!("larplayer-state-{}", fastrand::u64(..)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("source.library.v1.state.json");
        let backup = state_backup_path(&path);
        let expected = PlaybackState {
            starred: HashMap::from([("track".into(), "now".into())]),
            ratings: HashMap::new(),
            plays: HashMap::new(),
            ..Default::default()
        };
        std::fs::write(&path, b"{").unwrap();
        std::fs::write(&backup, serde_json::to_vec(&expected).unwrap()).unwrap();

        let restored = recover_state(&path).unwrap();
        assert_eq!(restored.starred, expected.starred);
        assert_eq!(serde_json::from_slice::<PlaybackState>(&std::fs::read(&path).unwrap()).unwrap().starred, expected.starred);
        let preserved = std::fs::read_dir(dir.join("recovery")).unwrap().next().unwrap().unwrap().path();
        assert_eq!(std::fs::read(preserved).unwrap(), b"{");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_state_and_backup_are_both_preserved() {
        let dir = std::env::temp_dir().join(format!("larplayer-state-both-{}", fastrand::u64(..)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("source.library.v1.state.json");
        let backup = state_backup_path(&path);
        std::fs::write(&path, b"not json").unwrap();
        std::fs::write(&backup, b"also not json").unwrap();

        assert!(recover_state(&path).unwrap().starred.is_empty());
        let preserved: Vec<_> = std::fs::read_dir(dir.join("recovery"))
            .unwrap()
            .map(|entry| std::fs::read(entry.unwrap().path()).unwrap())
            .collect();
        assert_eq!(preserved.len(), 2);
        assert!(preserved.contains(&b"not json".to_vec()));
        assert!(preserved.contains(&b"also not json".to_vec()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn song(dir: &Path, name: &str, fields: Fields) {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::copy("tests/fixtures/silence.flac", &path).unwrap();
        tags::write(&path, &fields).unwrap();
    }

    fn tagged(album: &str, artist: &str, track: u32) -> Fields {
        Fields {
            title: Some(format!("Song {track}")),
            artist: Some(artist.into()),
            album: Some(album.into()),
            track: Some(track),
            year: Some(2023),
            genre: Some("House".into()),
            ..Default::default()
        }
    }

    #[test]
    fn scans_groups_and_keeps_favourites_across_rescans() {
        let root = std::env::temp_dir().join(format!("larplayer-local-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        song(&root, "ad house 12/02.flac", tagged("AD:HOUSE 12", "Diverse System", 2));
        song(&root, "ad house 12/01.flac", tagged("AD:HOUSE 12", "diverse system", 1));
        song(&root, "Other/x.flac", tagged("Other", "Someone", 1));
        song(&root, "Untagged Folder/loose.flac", Fields::default());
        std::fs::write(root.join("ad house 12/.larplayer-tmp.01.flac"), b"").unwrap();
        std::fs::write(root.join("notes.txt"), b"").unwrap();

        let mut config = SourceConfig::new(SourceKind::Local, "", "", false);
        config.server = root.display().to_string();
        config.id = SourceId::new(format!("local-test-{}", std::process::id()));
        let index = index_path(&config.id);
        std::fs::remove_file(&index).ok();
        let provider = LocalProvider::new(&config).unwrap();

        let albums = provider.albums(AlbumList::All).unwrap();
        let names: Vec<_> = albums.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["AD:HOUSE 12", "Other", "Untagged Folder"], "case-insensitive artist grouping, folder fallback, sorted by artist");
        let (album, tracks) = provider.album(&albums[0].id).unwrap();
        assert_eq!(album.song_count, 2);
        assert_eq!(tracks.iter().map(|t| t.track).collect::<Vec<_>>(), [Some(1), Some(2)]);
        let (_, loose) = provider.album(&albums[2].id).unwrap();
        assert_eq!((loose[0].title.as_str(), loose[0].artist.as_str()), ("loose", "Unknown artist"));
        assert!(provider.audio(&tracks[0]).unwrap().length.unwrap() > 0);
        assert_eq!(provider.search("diverse").unwrap().albums.len(), 1);
        assert_eq!(provider.year_albums(2029, 2020).unwrap().len(), 2, "reversed range works");

        provider.set_starred(ItemRef::Album(&album.id), true).unwrap();
        provider.set_starred(ItemRef::Track(&tracks[1].id), true).unwrap();
        provider.scrobble(&tracks[0].id, true).unwrap();
        assert_eq!(provider.albums(AlbumList::Recent).unwrap().len(), 1);

        std::fs::remove_file(root.join("Other/x.flac")).unwrap();
        provider.start_scan().unwrap();
        while provider.scanning().unwrap() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let reloaded = LocalProvider::new(&config).unwrap();
        assert_eq!(reloaded.albums(AlbumList::All).unwrap().len(), 2, "removed file dropped on rescan");
        let starred = reloaded.starred().unwrap();
        assert_eq!((starred.albums.len(), starred.tracks.len()), (1, 1), "favourites survive rescan and reload");

        provider.before_removal();
        forget(&config.id);
        assert!(provider.set_rating(&album.id, 5).is_err());
        assert!(recover_state(&index.with_extension("state.json")).unwrap().starred.is_empty());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn playlists_crud_reorder_rescan_and_m3u8_round_trip() {
        let suffix = format!("{}-{}", std::process::id(), fastrand::u64(..));
        let root = std::env::temp_dir().join(format!("larplayer-local-pl-{suffix}"));
        std::fs::remove_dir_all(&root).ok();
        song(&root, "Album/01.flac", tagged("Album", "Artist", 1));
        song(&root, "Album/02.flac", tagged("Album", "Artist", 2));
        song(&root, "Album/03.flac", tagged("Album", "Artist", 3));

        let mut config = SourceConfig::new(SourceKind::Local, "", "", false);
        config.server = root.display().to_string();
        config.id = SourceId::new(format!("local-pl-test-{suffix}"));
        forget(&config.id);
        let provider = LocalProvider::new(&config).unwrap();

        assert!(provider.has_playlists());
        assert!(provider.can_add_to_playlists());
        assert!(provider.playlists().unwrap().is_empty());

        let albums = provider.albums(AlbumList::All).unwrap();
        let (_, tracks) = provider.album(&albums[0].id).unwrap();
        assert_eq!(tracks.len(), 3);

        // Create with a duplicate occurrence and reject empty name or foreign source.
        assert!(provider.create_playlist("   ", &[]).is_err());
        let foreign = TrackId::new(SourceId::new("other-source"), "Album/01.flac");
        assert!(provider.create_playlist("Bad", &[foreign]).is_err());

        let pl_id = provider
            .create_playlist("Mix", &[tracks[0].id.clone(), tracks[1].id.clone(), tracks[0].id.clone()])
            .unwrap();
        let list = provider.playlists().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, pl_id);
        assert_eq!(list[0].name, "Mix");
        assert_eq!(list[0].song_count, 3);
        assert!(list[0].editable);

        // Rename and append track 3.
        provider.update_playlist(&pl_id, Some("Night Mix"), &[tracks[2].id.clone()]).unwrap();
        let (pl, pl_tracks) = provider.playlist(&pl_id).unwrap();
        assert_eq!(pl.name, "Night Mix");
        assert_eq!(
            pl_tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["Album/01.flac", "Album/02.flac", "Album/01.flac", "Album/03.flac"]
        );

        // Remove the second occurrence of track 1 (index 2), leaving index 0 intact.
        let stale = PlaylistRemoval::new(&pl_id, &pl_tracks, 0).unwrap();
        let removal = PlaylistRemoval::new(&pl_id, &pl_tracks, 2).unwrap();
        provider.remove_playlist_entry(&pl_id, &removal).unwrap();
        // Stale snapshot must be rejected now that the list changed.
        assert!(provider.remove_playlist_entry(&pl_id, &stale).is_err());

        // Reorder: move index 2 (03.flac) to index 0.
        provider.reorder_playlist(&pl_id, 2, 0).unwrap();
        let (_, reordered) = provider.playlist(&pl_id).unwrap();
        assert_eq!(
            reordered.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["Album/03.flac", "Album/01.flac", "Album/02.flac"]
        );

        // Export M3U8 and import back (including absolute path + Windows backslash + missing file).
        let m3u8 = provider.export_m3u8(&pl_id).unwrap();
        assert!(m3u8.starts_with("#EXTM3U\n"));
        assert!(m3u8.contains("Album/03.flac"));
        let mixed_m3u8 = format!(
            "\u{feff}#EXTM3U\n#EXTINF:0,A - B\n{}\nAlbum\\01.flac\nmissing/track.flac\n",
            root.join("Album/02.flac").display()
        );
        let imported_id = provider.import_m3u8("Imported", &mixed_m3u8).unwrap();
        let (_, imported_tracks) = provider.playlist(&imported_id).unwrap();
        assert_eq!(
            imported_tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["Album/02.flac", "Album/01.flac"]
        );

        // Delete 03.flac from disk and rescan: playlist survives and removing a later row still works.
        std::fs::remove_file(root.join("Album/03.flac")).unwrap();
        provider.start_scan().unwrap();
        while provider.scanning().unwrap() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let reloaded = LocalProvider::new(&config).unwrap();
        let (_, after_scan) = reloaded.playlist(&pl_id).unwrap();
        assert_eq!(
            after_scan.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["Album/01.flac", "Album/02.flac"]
        );
        let remove_second = PlaylistRemoval::new(&pl_id, &after_scan, 1).unwrap();
        reloaded.remove_playlist_entry(&pl_id, &remove_second).unwrap();
        let (_, after_remove) = reloaded.playlist(&pl_id).unwrap();
        assert_eq!(
            after_remove.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["Album/01.flac"]
        );

        // Delete playlist and verify cleanup on forget.
        reloaded.delete_playlist(&pl_id).unwrap();
        assert_eq!(reloaded.playlists().unwrap().len(), 1);
        reloaded.before_removal();
        assert!(reloaded.create_playlist("After Removal", &[]).is_err());
        forget(&config.id);
        std::fs::remove_dir_all(root).ok();
    }
}

#[cfg(test)]
mod benchmarks {
    use super::*;
    use std::time::Instant;

    #[test]
    #[ignore = "synthetic local library benchmark, run in release mode"]
    fn synthetic_library() {
        for count in [10_000, 100_000, 500_000] {
            let mut config = SourceConfig::new(SourceKind::Local, "", "", false);
            config.id = SourceId::new(format!("bench-{}-{}", std::process::id(), fastrand::u64(..)));
            let path = index_path(&config.id);
            let files = (0..count).map(|n| {
                let artist = format!("Artist {:05}", n / 100);
                let album = format!("Album {:06}", n / 10);
                FileEntry {
                    path: format!("{artist}/{album}/{n:06}.flac"),
                    artist: Some(artist.clone().into()),
                    album_artist: Some(artist.into()),
                    album: Some(album.into()),
                    title: Some(format!("Song {n:06}")),
                    genre: Some("Rock".into()),
                    track: Some(n % 10 + 1),
                    year: Some(2020),
                    duration: 210,
                    ..Default::default()
                }
            }).collect();
            let index = reindexed(Index { files, ..Default::default() });
            let t = Instant::now();
            save(&path, &index).unwrap();
            let write = t.elapsed();
            drop(index);
            let bytes = path.metadata().unwrap().len();
            let t = Instant::now();
            let provider = LocalProvider::new(&config).unwrap();
            let load = t.elapsed();
            let t = Instant::now();
            let albums = provider.albums(AlbumList::All).unwrap();
            let browse = t.elapsed();
            assert_eq!(albums.len(), count as usize / 10);
            let t = Instant::now();
            assert_eq!(provider.search("song 000123").unwrap().tracks.len(), 1);
            let search = t.elapsed();
            let t = Instant::now();
            provider.set_starred(ItemRef::Album(&albums[0].id), true).unwrap();
            println!("{count} tracks: {bytes} bytes, write {write:?}, load {load:?}, browse {browse:?}, search {search:?}, star {:?}", t.elapsed());
            forget(&config.id);
        }
    }
}
