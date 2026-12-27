//! Subsonic / OpenSubsonic client, tested against Navidrome.
//! Blocking: call it from a background task, never the UI thread.

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::SourceConfig;
use crate::provider::{
    Album as NeutralAlbum, AlbumId, AlbumList as ProviderAlbums, Artist as NeutralArtist, ArtistId, Credit,
    AudioStream, CoverKey, DiscTitle as NeutralDiscTitle, Genre as NeutralGenre, GenreId, ItemRef,
    LibraryShape, Playlist as NeutralPlaylist, PlaylistId, Provider, SearchResults, SourceId, SourceKind,
    Track as NeutralTrack, TrackId,
};

const API_VERSION: &str = "1.16.1";
const CLIENT_NAME: &str = "LARPlayer";
/// Formats rodio decodes natively; anything else is transcoded by the server.
const PLAYABLE: &[&str] = &["mp3", "flac", "ogg", "oga", "m4a", "mp4", "aac", "wav"];

#[derive(Clone, Debug)]
pub enum Auth {
    /// Classic Subsonic token auth: md5(password + salt) on every request.
    Password(String),
    /// OpenSubsonic `apiKeyAuthentication` (Navidrome 0.65+).
    ApiKey(String),
}

#[derive(Clone)]
pub struct Client {
    base: String,
    user: String,
    auth: Auth,
    agent: ureq::Agent,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Album {
    pub id: String,
    pub name: String,
    pub artist: String,
    pub artist_id: String,
    pub year: Option<i32>,
    pub song_count: u32,
    pub duration: u32,
    pub cover_art: Option<String>,
    /// When the user starred it (Lollypop's "loved").
    pub starred: Option<String>,
    /// 0 (none) to 5 stars.
    pub user_rating: u8,
    /// OpenSubsonic: disc names, when the tags have them.
    pub disc_titles: Vec<DiscTitle>,
    pub genre: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(default)]
struct AlbumSnapshot {
    version: u32,
    checked_at: u64,
    albums: Vec<Album>,
}

impl Default for AlbumSnapshot {
    fn default() -> Self {
        Self { version: 1, checked_at: 0, albums: Vec::new() }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct DiscTitle {
    pub disc: u32,
    pub title: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Artist {
    pub id: String,
    pub name: String,
    pub album_count: u32,
    pub cover_art: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Genre {
    #[serde(rename = "value")]
    pub name: String,
    pub album_count: u32,
    pub song_count: u32,
}

/// Lollypop's album views (`define.py` `Type`) as `getAlbumList2` types.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AlbumList {
    All,
    Newest,
    Recent,
    Frequent,
    Random,
}

#[derive(Default)]
pub struct Found {
    pub artists: Vec<Artist>,
    pub albums: Vec<Album>,
    pub songs: Vec<Song>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct PlaylistInfo {
    pub id: String,
    pub name: String,
    pub song_count: u32,
    /// Seconds.
    pub duration: u32,
    pub cover_art: Option<String>,
    pub owner: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Song {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub artist_id: String,
    pub album: String,
    pub track: Option<u32>,
    pub disc_number: Option<u32>,
    /// Seconds.
    pub duration: u32,
    pub cover_art: Option<String>,
    pub suffix: String,
    pub album_id: String,
    /// Where the file is on the server. Navidrome only gives the real path when the player's
    /// "Report Real Path" option is on; otherwise it makes one up from the tags.
    pub path: String,
    pub starred: Option<String>,
}

impl Client {
    pub fn new(server: &str, user: &str, auth: Auth) -> Self {
        // No overall timeout, so long downloads can finish; a stalled read still fails.
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .build()
            .into();
        Self {
            base: server.trim_end_matches('/').to_string(),
            user: user.to_string(),
            auth,
            agent,
        }
    }

    pub fn ping(&self) -> Result<()> {
        self.get("ping", &[]).map(|_| ())
    }

    /// "All" walks the whole library 500 at a time; the others are one page.
    pub fn albums(&self, which: AlbumList) -> Result<Vec<Album>> {
        let kind = match which {
            AlbumList::All => return self.paged_albums(&[("type", "alphabeticalByName")]),
            AlbumList::Newest => "newest",
            AlbumList::Recent => "recent",
            AlbumList::Frequent => "frequent",
            AlbumList::Random => "random",
        };
        let size = if which == AlbumList::Random {
            "100"
        } else {
            "500"
        };
        let r = self.get("getAlbumList2", &[("type", kind), ("size", size)])?;
        list(&r["albumList2"]["album"])
    }

    pub fn genre_albums(&self, genre: &str) -> Result<Vec<Album>> {
        self.paged_albums(&[("type", "byGenre"), ("genre", genre)])
    }

    pub fn year_albums(&self, from: u16, to: u16) -> Result<Vec<Album>> {
        let (from, to) = (from.to_string(), to.to_string());
        self.paged_albums(&[("type", "byYear"), ("fromYear", &from), ("toYear", &to)])
    }

    fn paged_albums(&self, query: &[(&str, &str)]) -> Result<Vec<Album>> {
        let mut albums = Vec::new();
        loop {
            let offset = albums.len().to_string();
            let mut params = query.to_vec();
            params.extend([("size", "500"), ("offset", offset.as_str())]);
            let page: Vec<Album> =
                list(&self.get("getAlbumList2", &params)?["albumList2"]["album"])?;
            let done = page.len() < 500;
            albums.extend(page);
            if done {
                return Ok(albums);
            }
        }
    }

    pub fn artists(&self) -> Result<Vec<Artist>> {
        artists_from_index(&self.get("getArtists", &[])?)
    }

    pub fn artist_albums(&self, artist_id: &str) -> Result<Vec<Album>> {
        list(&self.get("getArtist", &[("id", artist_id)])?["artist"]["album"])
    }

    pub fn genres(&self) -> Result<Vec<Genre>> {
        let mut genres: Vec<Genre> = list(&self.get("getGenres", &[])?["genres"]["genre"])?;
        genres.sort_by_key(|g| g.name.to_lowercase());
        Ok(genres)
    }

    pub fn search(&self, query: &str) -> Result<Found> {
        let r = self.get(
            "search3",
            &[
                ("query", query),
                ("artistCount", "20"),
                ("albumCount", "60"),
                ("songCount", "100"),
            ],
        )?;
        Ok(Found {
            artists: list(&r["searchResult3"]["artist"])?,
            albums: list(&r["searchResult3"]["album"])?,
            songs: list(&r["searchResult3"]["song"])?,
        })
    }

    /// Lollypop's "Loved" view: starred albums and songs.
    pub fn starred(&self) -> Result<Found> {
        let r = self.get("getStarred2", &[])?;
        Ok(Found {
            artists: Vec::new(),
            albums: list(&r["starred2"]["album"])?,
            songs: list(&r["starred2"]["song"])?,
        })
    }

    /// Ask the server to rescan its library (admins only), for edited tags to show.
    pub fn start_scan(&self) -> Result<()> {
        self.get("startScan", &[]).map(|_| ())
    }

    pub fn scanning(&self) -> Result<bool> {
        Ok(self.get("getScanStatus", &[])?["scanStatus"]["scanning"]
            .as_bool()
            .unwrap_or(false))
    }

    /// 0 clears the rating. Works for songs and albums.
    pub fn set_rating(&self, id: &str, rating: u8) -> Result<()> {
        self.get(
            "setRating",
            &[("id", id), ("rating", &rating.min(5).to_string())],
        )
        .map(|_| ())
    }

    /// Star or unstar a song, or an album with `album: true`.
    pub fn set_starred(&self, id: &str, album: bool, on: bool) -> Result<()> {
        let key = if album { "albumId" } else { "id" };
        self.get(if on { "star" } else { "unstar" }, &[(key, id)])
            .map(|_| ())
    }

    pub fn album(&self, id: &str) -> Result<(Album, Vec<Song>)> {
        album_from(&self.get("getAlbum", &[("id", id)])?)
    }

    /// The track's bytes by id and source format, and whether the server will send them
    /// again from an offset (the original file only, by `Accept-Ranges`).
    pub fn stream_by(
        &self,
        id: &str,
        suffix: &str,
    ) -> Result<(Option<u64>, String, ureq::BodyReader<'static>, bool)> {
        let suffix = suffix.to_ascii_lowercase();
        let mut extra = vec![("id", id)];
        let original = PLAYABLE.contains(&suffix.as_str());
        let format = if original {
            suffix
        } else {
            extra.extend([
                ("format", "mp3"),
                ("maxBitRate", "320"),
                ("estimateContentLength", "true"),
            ]);
            "mp3".to_string()
        };
        let response = self.call_from("stream", &extra, None)?;
        let ranges = original
            && response
                .headers()
                .get("accept-ranges")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.eq_ignore_ascii_case("bytes"));
        let body = Self::binary("stream", response)?;
        Ok((body.content_length(), format, body.into_reader(), ranges))
    }

    /// The original file of track `id` from byte `at` on, by an HTTP range request.
    pub fn stream_from(&self, id: &str, at: u64) -> Result<ureq::BodyReader<'static>> {
        let response = self.call_from("stream", &[("id", id)], Some(at))?;
        if response.status() != 206 {
            bail!("the server answered a range request with {}", response.status());
        }
        Ok(Self::binary("stream", response)?.into_reader())
    }

    pub fn cover(&self, cover_id: &str, size: u32) -> Result<Vec<u8>> {
        self.bytes(
            "getCoverArt",
            &[("id", cover_id), ("size", &size.to_string())],
        )
    }

    /// `submission: false` is "now playing", `true` records a play.
    /// A song's lyrics: OpenSubsonic's structured ones (synced first) where the server has
    /// the extension, else the plain `getLyrics` by artist and title.
    pub fn lyrics(&self, id: &str, artist: &str, title: &str) -> Result<Option<crate::lyrics::Lyrics>> {
        use crate::lyrics::{Line, Lyrics};
        if let Ok(found) = self.get("getLyricsBySongId", &[("id", id)]) {
            let sheets = found["lyricsList"]["structuredLyrics"].as_array().cloned().unwrap_or_default();
            let synced = |s: &Value| s["synced"].as_bool().unwrap_or(false);
            let mut ordered: Vec<&Value> = sheets.iter().filter(|s| synced(s)).collect();
            ordered.extend(sheets.iter().filter(|s| !synced(s)));
            for sheet in ordered {
                // A positive offset shows the lines sooner.
                let offset = sheet["offset"].as_i64().unwrap_or(0);
                let lines = sheet["line"]
                    .as_array()
                    .map(|lines| {
                        lines
                            .iter()
                            .map(|l| Line {
                                at: Duration::from_millis((l["start"].as_i64().unwrap_or(0) - offset).max(0) as u64),
                                text: l["value"].as_str().unwrap_or("").trim().to_string(),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if let Some(lyrics) = Lyrics::from_lines(lines, synced(sheet)) {
                    return Ok(Some(lyrics));
                }
            }
        }
        let found = self.get("getLyrics", &[("artist", artist), ("title", title)])?;
        Ok(found["lyrics"]["value"].as_str().and_then(crate::lyrics::parse))
    }

    /// Whether this account may change a playlist: its own (only its owner can, on a
    /// shared server), or any when the server doesn't say whose it is.
    pub fn owns(&self, playlist: &PlaylistInfo) -> bool {
        playlist.owner.is_empty() || self.user.is_empty() || playlist.owner.eq_ignore_ascii_case(&self.user)
    }

    pub fn playlists(&self) -> Result<Vec<PlaylistInfo>> {
        list(&self.get("getPlaylists", &[])?["playlists"]["playlist"])
    }

    pub fn playlist(&self, id: &str) -> Result<(PlaylistInfo, Vec<Song>)> {
        let found = self.get("getPlaylist", &[("id", id)])?;
        let playlist = &found["playlist"];
        Ok((serde_json::from_value(playlist.clone())?, list(&playlist["entry"])?))
    }

    pub fn create_playlist(&self, name: &str, songs: &[&str]) -> Result<String> {
        let mut query = vec![("name", name)];
        query.extend(songs.iter().map(|id| ("songId", *id)));
        let resp = self.get("createPlaylist", &query)?;
        Ok(resp["playlist"]["id"].as_str().unwrap_or_default().to_owned())
    }

    pub fn update_playlist(&self, id: &str, name: Option<&str>, add: &[&str], remove: &[usize]) -> Result<()> {
        let removed: Vec<String> = remove.iter().map(usize::to_string).collect();
        let mut query = vec![("playlistId", id)];
        query.extend(name.map(|name| ("name", name)));
        query.extend(add.iter().map(|song| ("songIdToAdd", *song)));
        query.extend(removed.iter().map(|ix| ("songIndexToRemove", ix.as_str())));
        self.get("updatePlaylist", &query).map(|_| ())
    }

    pub fn delete_playlist(&self, id: &str) -> Result<()> {
        self.get("deletePlaylist", &[("id", id)]).map(|_| ())
    }

    pub fn scrobble(&self, song_id: &str, submission: bool) -> Result<()> {
        let submission = if submission { "true" } else { "false" };
        self.get("scrobble", &[("id", song_id), ("submission", submission)])
            .map(|_| ())
    }

    fn call(
        &self,
        method: &str,
        extra: &[(&str, &str)],
    ) -> Result<ureq::http::Response<ureq::Body>> {
        self.call_from(method, extra, None)
    }

    /// `call`, asking for the response's bytes from `from` on.
    fn call_from(
        &self,
        method: &str,
        extra: &[(&str, &str)],
        from: Option<u64>,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        let mut params = vec![
            ("v", API_VERSION.to_string()),
            ("c", CLIENT_NAME.to_string()),
            ("f", "json".to_string()),
        ];
        match &self.auth {
            // apiKey must be sent without `u`.
            Auth::ApiKey(key) => params.push(("apiKey", key.clone())),
            Auth::Password(password) => {
                let salt: String = (0..12).map(|_| fastrand::alphanumeric()).collect();
                params.push(("u", self.user.clone()));
                params.push(("t", token(password, &salt)));
                params.push(("s", salt));
            }
        }
        let mut request = self
            .agent
            .get(format!("{}/rest/{method}", self.base))
            .query_pairs(params.iter().map(|(k, v)| (*k, v.as_str())))
            .query_pairs(extra.iter().copied());
        if let Some(from) = from {
            request = request.header("Range", format!("bytes={from}-"));
        }
        Ok(request.call()?)
    }

    fn get(&self, method: &str, extra: &[(&str, &str)]) -> Result<Value> {
        envelope(self.call(method, extra)?.body_mut().read_json()?)
    }

    /// Binary endpoints answer errors with a JSON envelope instead of data.
    fn data(&self, method: &str, extra: &[(&str, &str)]) -> Result<ureq::Body> {
        Self::binary(method, self.call(method, extra)?)
    }

    /// A binary endpoint's answer: its body, or its error.
    fn binary(method: &str, mut response: ureq::http::Response<ureq::Body>) -> Result<ureq::Body> {
        let is_json = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("json"));
        if is_json {
            envelope(response.body_mut().read_json()?)?;
            bail!("{method}: server sent JSON instead of data");
        }
        Ok(response.into_body())
    }

    fn bytes(&self, method: &str, extra: &[(&str, &str)]) -> Result<Vec<u8>> {
        Ok(self
            .data(method, extra)?
            .with_config()
            .limit(64 << 20)
            .read_to_vec()?)
    }
}

/// A Subsonic server behind the app's provider contract.
pub struct SubsonicProvider {
    id: SourceId,
    name: String,
    client: Client,
    albums_path: PathBuf,
    albums: Mutex<Option<Vec<Album>>>,
    refreshing: Mutex<()>,
}

impl SubsonicProvider {
    /// Builds the client from a stored source and its secret, without touching the network.
    pub fn new(config: &SourceConfig, secret: String) -> Result<Self> {
        let auth = if config.api_key {
            Auth::ApiKey(secret)
        } else {
            Auth::Password(secret)
        };
        let albums_path = crate::config::dir().join(format!("{}.subsonic-albums.v1.json", config.id));
        let albums = load_album_snapshot(&albums_path).unwrap_or(None);
        Ok(Self {
            id: config.id.clone(),
            name: config.name(),
            client: Client::new(&config.server, &config.user, auth),
            albums_path,
            albums: Mutex::new(albums),
            refreshing: Mutex::new(()),
        })
    }

    fn refresh_album_snapshot(&self) -> Result<()> {
        let _refresh = self.refreshing.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let current = self.client.albums(AlbumList::All).context("checking Navidrome's album library")?;
        let mut cached = self.albums.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut by_id: HashMap<String, Album> = cached.take().unwrap_or_default().into_iter()
            .map(|album| (album.id.clone(), album)).collect();
        let mut merged = Vec::with_capacity(current.len());
        for album in current {
            let album = match by_id.remove(&album.id) {
                Some(previous) if previous == album => previous,
                _ => album,
            };
            merged.push(album);
        }
        *cached = Some(merged);
        save_album_snapshot(&self.albums_path, cached.as_deref().unwrap_or_default())
    }
}

impl Provider for SubsonicProvider {
    fn id(&self) -> &SourceId {
        &self.id
    }

    fn kind(&self) -> SourceKind {
        SourceKind::Subsonic
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn shape(&self) -> LibraryShape {
        LibraryShape::Catalog
    }

    fn ping(&self) -> Result<()> {
        self.client.ping()
    }

    fn albums(&self, which: ProviderAlbums) -> Result<Vec<NeutralAlbum>> {
        let which = match which {
            ProviderAlbums::All => AlbumList::All,
            ProviderAlbums::Newest => AlbumList::Newest,
            ProviderAlbums::Recent => AlbumList::Recent,
            ProviderAlbums::Frequent => AlbumList::Frequent,
            ProviderAlbums::Random => AlbumList::Random,
        };
        let albums = if which == AlbumList::All {
            let mut cached = self.albums.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if cached.is_none() {
                let loaded = self.client.albums(AlbumList::All)?;
                save_album_snapshot(&self.albums_path, &loaded)?;
                *cached = Some(loaded);
            }
            cached.clone().unwrap_or_default()
        } else {
            self.client.albums(which)?
        };
        Ok(albums
            .into_iter()
            .map(|album| neutral_album(album, &self.id))
            .collect())
    }

    fn album(&self, id: &AlbumId) -> Result<(NeutralAlbum, Vec<NeutralTrack>)> {
        let (album, songs) = self.client.album(&id.id)?;
        Ok((
            neutral_album(album, &self.id),
            songs
                .into_iter()
                .map(|song| neutral_track(song, &self.id))
                .collect(),
        ))
    }

    fn artists(&self) -> Result<Vec<NeutralArtist>> {
        Ok(self
            .client
            .artists()?
            .into_iter()
            .map(|artist| neutral_artist(artist, &self.id))
            .collect())
    }

    fn artist_albums(&self, id: &ArtistId) -> Result<Vec<NeutralAlbum>> {
        Ok(self
            .client
            .artist_albums(&id.id)?
            .into_iter()
            .map(|album| neutral_album(album, &self.id))
            .collect())
    }

    fn genres(&self) -> Result<Vec<NeutralGenre>> {
        Ok(self
            .client
            .genres()?
            .into_iter()
            .map(|genre| neutral_genre(genre, &self.id))
            .collect())
    }

    fn genre_albums(&self, genre: &GenreId) -> Result<Vec<NeutralAlbum>> {
        Ok(self
            .client
            .genre_albums(&genre.id)?
            .into_iter()
            .map(|album| neutral_album(album, &self.id))
            .collect())
    }

    fn year_albums(&self, from: u16, to: u16) -> Result<Vec<NeutralAlbum>> {
        Ok(self
            .client
            .year_albums(from, to)?
            .into_iter()
            .map(|album| neutral_album(album, &self.id))
            .collect())
    }

    fn search(&self, query: &str) -> Result<SearchResults> {
        Ok(neutral_results(self.client.search(query)?, &self.id))
    }

    fn starred(&self) -> Result<SearchResults> {
        Ok(neutral_results(self.client.starred()?, &self.id))
    }

    fn set_rating(&self, album: &AlbumId, rating: u8) -> Result<()> {
        self.client.set_rating(&album.id, rating)?;
        let mut albums = self.albums.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(snapshot) = albums.as_mut() {
            if let Some(cached) = snapshot.iter_mut().find(|cached| cached.id == album.id) {
                cached.user_rating = rating.min(5);
                save_album_snapshot(&self.albums_path, snapshot)?;
            }
        }
        Ok(())
    }

    fn set_starred(&self, item: ItemRef<'_>, on: bool) -> Result<()> {
        match item {
            ItemRef::Track(id) => self.client.set_starred(&id.id, false, on),
            ItemRef::Album(id) => {
                self.client.set_starred(&id.id, true, on)?;
                let mut albums = self.albums.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(snapshot) = albums.as_mut() {
                    if let Some(cached) = snapshot.iter_mut().find(|cached| cached.id == id.id) {
                        cached.starred = on.then(|| "cached".to_owned());
                        save_album_snapshot(&self.albums_path, snapshot)?;
                    }
                }
                Ok(())
            }
        }
    }

    fn scrobble(&self, track: &TrackId, submission: bool) -> Result<()> {
        self.client.scrobble(&track.id, submission)
    }

    fn has_playlists(&self) -> bool {
        true
    }

    fn can_add_to_playlists(&self) -> bool {
        true
    }

    fn playlists(&self) -> Result<Vec<NeutralPlaylist>> {
        Ok(self
            .client
            .playlists()?
            .into_iter()
            .map(|p| {
                let editable = self.client.owns(&p);
                neutral_playlist(p, &self.id, editable)
            })
            .collect())
    }

    fn playlist(&self, id: &PlaylistId) -> Result<(NeutralPlaylist, Vec<NeutralTrack>)> {
        let (playlist, songs) = self.client.playlist(&id.id)?;
        let editable = self.client.owns(&playlist);
        Ok((
            neutral_playlist(playlist, &self.id, editable),
            songs.into_iter().map(|song| neutral_track(song, &self.id)).collect(),
        ))
    }

    fn create_playlist(&self, name: &str, songs: &[TrackId]) -> Result<PlaylistId> {
        let ids: Vec<&str> = songs.iter().map(|s| s.id.as_str()).collect();
        let id = self.client.create_playlist(name, &ids)?;
        Ok(PlaylistId::new(self.id.clone(), id))
    }

    fn remove_playlist_entry(&self, id: &PlaylistId, row: &crate::provider::PlaylistRemoval) -> Result<()> {
        // Subsonic only supports positional writes. Recheck the complete ordered list
        // immediately before the mutation, including repeated tracks.
        let (playlist, latest) = self.playlist(id)?;
        anyhow::ensure!(playlist.editable && playlist.id == *id && row.matches(&latest),
            "Playlist changed. Reopen it before removing a track.");
        self.client.update_playlist(&id.id, None, &[], &[row.index])
    }

    fn update_playlist(&self, id: &PlaylistId, name: Option<&str>, add: &[TrackId]) -> Result<()> {
        let ids: Vec<&str> = add.iter().map(|s| s.id.as_str()).collect();
        self.client.update_playlist(&id.id, name, &ids, &[])
    }

    fn delete_playlist(&self, id: &PlaylistId) -> Result<()> {
        self.client.delete_playlist(&id.id)
    }

    fn lyrics(&self, track: &NeutralTrack) -> Result<Option<crate::lyrics::Lyrics>> {
        self.client.lyrics(&track.id.id, &track.artist, &track.title)
    }

    fn cover(&self, cover: &CoverKey, size: u32) -> Result<Vec<u8>> {
        self.client.cover(&cover.id, size)
    }

    /// Navidrome's album info links the cover at /share/img/<token>, which needs no login
    /// (other servers may give Last.fm's). Feishin shows Discord the same link.
    fn public_cover(&self, _cover: Option<&CoverKey>, album: &AlbumId) -> Option<String> {
        let info = self.client.get("getAlbumInfo2", &[("id", &album.id)]).ok()?;
        let url = info["albumInfo"]["largeImageUrl"].as_str()?;
        url.starts_with("http").then(|| url.to_owned())
    }

    fn audio(&self, track: &NeutralTrack) -> Result<AudioStream> {
        let suffix = track.format.as_deref().unwrap_or("");
        let (length, format, body, ranges) = self.client.stream_by(track.id.as_str(), suffix)?;
        let reopen: Option<crate::provider::Reopen> = ranges.then(|| {
            let (client, id) = (self.client.clone(), track.id.id.clone());
            std::sync::Arc::new(move |at| {
                Ok(Box::new(client.stream_from(&id, at)?) as Box<dyn std::io::Read + Send>)
            }) as crate::provider::Reopen
        });
        Ok(AudioStream {
            length,
            format,
            body: Box::new(body),
            reopen,
            live: false,
        })
    }

    fn start_scan(&self) -> Result<()> {
        self.client.start_scan()
    }

    fn refresh_library(&self) -> Result<()> {
        self.refresh_album_snapshot()
    }

    fn scanning(&self) -> Result<bool> {
        self.client.scanning()
    }
}

/// The wire album mapped into the provider-neutral model, tagged with its source.
fn load_album_snapshot(path: &std::path::Path) -> Result<Option<Vec<Album>>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    let snapshot: AlbumSnapshot = serde_json::from_slice(&bytes)
        .with_context(|| format!("decoding {}", path.display()))?;
    if snapshot.version != 1 {
        bail!("unsupported Navidrome album cache version {}", snapshot.version);
    }
    Ok(Some(snapshot.albums))
}

fn save_album_snapshot(path: &std::path::Path, albums: &[Album]) -> Result<()> {
    let parent = path.parent().context("album cache has no parent directory")?;
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let temporary = path.with_extension("json.tmp");
    let snapshot = AlbumSnapshot {
        version: 1,
        checked_at: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
        albums: albums.to_vec(),
    };
    std::fs::write(&temporary, serde_json::to_vec(&snapshot)?)
        .with_context(|| format!("writing {}", temporary.display()))?;
    std::fs::rename(&temporary, path).with_context(|| format!("replacing {}", path.display()))
}

/// The artist to link to, from a server that gives their ID.
fn credit(source: &SourceId, id: &str, name: &str) -> Vec<Credit> {
    (!id.is_empty())
        .then(|| Credit { id: ArtistId::new(source.clone(), id), name: name.to_owned() })
        .into_iter()
        .collect()
}

fn neutral_album(album: Album, source: &SourceId) -> NeutralAlbum {
    NeutralAlbum {
        credits: credit(source, &album.artist_id, &album.artist),
        id: AlbumId::new(source.clone(), album.id),
        name: album.name,
        artist: album.artist,
        year: album.year,
        song_count: album.song_count,
        duration: album.duration,
        cover: album.cover_art.map(|id| CoverKey::new(source.clone(), id)),
        starred: album.starred,
        user_rating: album.user_rating,
        disc_titles: album
            .disc_titles
            .into_iter()
            .map(|title| NeutralDiscTitle {
                disc: title.disc,
                title: title.title,
            })
            .collect(),
        genre: album.genre,
    }
}

/// The wire song mapped into the provider-neutral model, tagged with its source.
fn neutral_playlist(playlist: PlaylistInfo, source: &SourceId, editable: bool) -> NeutralPlaylist {
    NeutralPlaylist {
        id: PlaylistId::new(source.clone(), playlist.id),
        name: playlist.name,
        song_count: playlist.song_count,
        duration: playlist.duration,
        cover: playlist.cover_art.map(|id| CoverKey::new(source.clone(), id)),
        editable,
    }
}

fn neutral_track(song: Song, source: &SourceId) -> NeutralTrack {
    NeutralTrack {
        credits: credit(source, &song.artist_id, &song.artist),
        id: TrackId::new(source.clone(), song.id),
        title: song.title,
        artist: song.artist,
        album: song.album,
        track: song.track,
        disc_number: song.disc_number,
        duration: song.duration,
        cover: song.cover_art.map(|id| CoverKey::new(source.clone(), id)),
        album_id: AlbumId::new(source.clone(), song.album_id),
        starred: song.starred,
        playlist_entry: None,
        location: (!song.path.is_empty()).then_some(song.path),
        format: (!song.suffix.is_empty()).then_some(song.suffix),
    }
}

fn neutral_artist(artist: Artist, source: &SourceId) -> NeutralArtist {
    NeutralArtist {
        id: ArtistId::new(source.clone(), artist.id),
        name: artist.name,
        album_count: artist.album_count,
        cover: artist.cover_art.map(|id| CoverKey::new(source.clone(), id)),
    }
}

fn neutral_genre(genre: Genre, source: &SourceId) -> NeutralGenre {
    NeutralGenre {
        id: GenreId::new(source.clone(), genre.name.clone()),
        name: genre.name,
        album_count: genre.album_count,
        song_count: genre.song_count,
    }
}

fn neutral_results(found: Found, source: &SourceId) -> SearchResults {
    SearchResults {
        artists: found
            .artists
            .into_iter()
            .map(|artist| neutral_artist(artist, source))
            .collect(),
        albums: found
            .albums
            .into_iter()
            .map(|album| neutral_album(album, source))
            .collect(),
        tracks: found
            .songs
            .into_iter()
            .map(|song| neutral_track(song, source))
            .collect(),
        videos: Vec::new(),
    }
}

fn token(password: &str, salt: &str) -> String {
    format!("{:x}", md5::compute(format!("{password}{salt}")))
}

/// Unwrap `subsonic-response`, turning `status: failed` into an error.
fn envelope(mut v: Value) -> Result<Value> {
    let r = v["subsonic-response"].take();
    match r["status"].as_str() {
        Some("ok") => Ok(r),
        Some(_) => bail!(
            "server error {}: {}",
            r["error"]["code"],
            r["error"]["message"].as_str().unwrap_or("unknown")
        ),
        None => Err(anyhow!("not a Subsonic server")),
    }
}

/// Disc by disc, then by track number: servers don't all order multi-disc albums,
/// and Lollypop plays an album disc by disc. Untagged tracks keep their order, last.
fn album_from(r: &Value) -> Result<(Album, Vec<Song>)> {
    let album = serde_json::from_value(r["album"].clone())?;
    let mut songs: Vec<Song> = list(&r["album"]["song"])?;
    songs.sort_by_key(|s| (s.disc_number.unwrap_or(1), s.track.unwrap_or(u32::MAX)));
    Ok((album, songs))
}

/// `getArtists` groups artists under index letters.
fn artists_from_index(r: &Value) -> Result<Vec<Artist>> {
    let mut artists = Vec::new();
    for index in r["artists"]["index"].as_array().into_iter().flatten() {
        artists.extend(list::<Artist>(&index["artist"])?);
    }
    Ok(artists)
}

/// Subsonic omits empty lists entirely.
fn list<T: DeserializeOwned>(v: &Value) -> Result<Vec<T>> {
    if v.is_null() {
        return Ok(Vec::new());
    }
    Ok(serde_json::from_value(v.clone())?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maps_a_song_to_a_neutral_track() {
        let song: Song = serde_json::from_value(json!({
            "id": "s1", "title": "Song", "artist": "Artist", "album": "Album", "duration": 180,
            "coverArt": "c1", "suffix": "flac", "albumId": "a1", "path": "/music/song.flac"
        }))
        .unwrap();
        let source = SourceId::new("subsonic-a");
        let track = neutral_track(song, &source);
        assert_eq!(track.id, TrackId::new(source.clone(), "s1"));
        assert_eq!(track.album_id, AlbumId::new(source.clone(), "a1"));
        assert_eq!(track.cover, Some(CoverKey::new(source, "c1")));
        assert_eq!(track.location.as_deref(), Some("/music/song.flac"));
        assert_eq!(track.format.as_deref(), Some("flac"));
    }

    #[test]
    fn maps_album_artist_and_genre() {
        let album: Album = serde_json::from_value(json!({
            "id": "a1", "name": "Album", "artist": "Artist", "year": 1971, "songCount": 2,
            "duration": 400, "coverArt": "c1", "starred": "2026-01-01", "userRating": 4,
            "genre": "Rock", "discTitles": [{"disc": 2, "title": "Bonus"}]
        }))
        .unwrap();
        let source = SourceId::new("subsonic-a");
        let album = neutral_album(album, &source);
        assert_eq!(album.id, AlbumId::new(source.clone(), "a1"));
        assert_eq!(album.cover, Some(CoverKey::new(source.clone(), "c1")));
        assert_eq!(album.disc_titles[0].title, "Bonus");

        let artist: Artist = serde_json::from_value(json!({
            "id": "ar1", "name": "Artist", "albumCount": 3, "coverArt": "c2"
        }))
        .unwrap();
        let artist = neutral_artist(artist, &source);
        assert_eq!(artist.id, ArtistId::new(source.clone(), "ar1"));
        assert_eq!(artist.cover, Some(CoverKey::new(source.clone(), "c2")));

        let genre: Genre = serde_json::from_value(json!({
            "value": "Jazz", "albumCount": 4, "songCount": 9
        }))
        .unwrap();
        let genre = neutral_genre(genre, &source);
        assert_eq!(genre.id, GenreId::new(source, "Jazz"));
        assert_eq!((genre.album_count, genre.song_count), (4, 9));
    }

    #[test]
    fn subsonic_provider_is_a_provider() {
        fn assert_provider<T: Provider>() {}
        assert_provider::<SubsonicProvider>();
    }

    #[test]
    fn token_matches_subsonic_docs_example() {
        assert_eq!(
            token("sesame", "c19b2d"),
            "26719a1196d2a940705a59634eb18eab"
        );
    }

    #[test]
    fn envelope_ok_and_failed() {
        let ok = json!({"subsonic-response": {"status": "ok", "version": "1.16.1"}});
        assert_eq!(envelope(ok).unwrap()["version"], "1.16.1");
        let failed = json!({"subsonic-response": {"status": "failed",
            "error": {"code": 40, "message": "Wrong username or password"}}});
        let err = envelope(failed).unwrap_err().to_string();
        assert!(
            err.contains("40") && err.contains("Wrong username"),
            "{err}"
        );
        assert!(envelope(json!({"hello": 1})).is_err());
    }

    #[test]
    fn parses_album_with_songs_and_missing_fields() {
        let r = json!({"album": {"id": "al-1", "name": "Blue", "artist": "Joni", "year": 1971,
        "songCount": 2, "duration": 400, "coverArt": "al-1",
        "song": [
            {"id": "s1", "title": "All I Want", "artist": "Joni", "track": 1, "duration": 200, "suffix": "flac"},
            {"id": "s2", "title": "My Old Man", "duration": 200, "suffix": "opus"}
        ]}});
        let album: Album = serde_json::from_value(r["album"].clone()).unwrap();
        let songs: Vec<Song> = list(&r["album"]["song"]).unwrap();
        assert_eq!(album.year, Some(1971));
        assert_eq!(album.song_count, 2);
        assert_eq!(songs[0].track, Some(1));
        assert_eq!(songs[1].track, None);
        assert!(list::<Song>(&Value::Null).unwrap().is_empty());
    }

    #[test]
    fn multi_disc_album_plays_disc_by_disc() {
        // The order the server sent for the two-disc album reported in testing.
        let song = |id: &str, disc: Option<u32>, track: Option<u32>| json!({"id": id, "discNumber": disc, "track": track});
        let r = json!({"album": {"id": "a", "discTitles": [{"disc": 2, "title": "Bonus"}], "song": [
            song("d1t1", Some(1), Some(1)), song("d2t1", Some(2), Some(1)),
            song("d1t2", Some(1), Some(2)), song("d2t2", Some(2), Some(2)),
            song("d2-untagged", Some(2), None), song("d1t3", Some(1), Some(3)),
        ]}});
        let (album, songs) = album_from(&r).unwrap();
        let order: Vec<_> = songs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            order,
            ["d1t1", "d1t2", "d1t3", "d2t1", "d2t2", "d2-untagged"]
        );
        assert_eq!(
            album.disc_titles,
            [DiscTitle {
                disc: 2,
                title: "Bonus".into()
            }]
        );
    }

    #[test]
    fn flattens_artist_index_and_reads_genre_value() {
        let r = json!({"artists": {"index": [
            {"name": "A", "artist": [{"id": "1", "name": "ABBA", "albumCount": 3}]},
            {"name": "B", "artist": [{"id": "2", "name": "Bjork"}, {"id": "3", "name": "Blur"}]},
            {"name": "C"}
        ]}});
        let names: Vec<_> = artists_from_index(&r)
            .unwrap()
            .into_iter()
            .map(|a| a.name)
            .collect();
        assert_eq!(names, ["ABBA", "Bjork", "Blur"]);
        assert!(artists_from_index(&json!({})).unwrap().is_empty());
        let genre: Genre =
            serde_json::from_value(json!({"value": "Jazz", "albumCount": 4})).unwrap();
        assert_eq!((genre.name.as_str(), genre.album_count), ("Jazz", 4));
    }

    /// A playlist's whole life on Navidrome's public demo server: made, added to, renamed,
    /// trimmed and deleted. `cargo test live_navidrome_playlists -- --ignored`.
    #[test]
    #[ignore]
    fn live_navidrome_playlists() {
        let c = Client::new("https://demo.navidrome.org/", "demo", Auth::Password("demo".into()));
        let (_, songs) = c.album(&c.albums(AlbumList::All).unwrap()[0].id).unwrap();
        let ids: Vec<&str> = songs.iter().take(3).map(|s| s.id.as_str()).collect();
        let name = format!("LARPlayer test {}", fastrand::u32(..));
        c.create_playlist(&name, &ids[..2]).unwrap();
        let made = c.playlists().unwrap().into_iter().find(|p| p.name == name).expect("made");
        c.update_playlist(&made.id, Some(&format!("{name} renamed")), &ids[2..3], &[]).unwrap();
        let (renamed, held) = c.playlist(&made.id).unwrap();
        assert_eq!(renamed.name, format!("{name} renamed"));
        assert_eq!(held.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ids);
        c.update_playlist(&made.id, None, &[], &[0]).unwrap();
        assert_eq!(c.playlist(&made.id).unwrap().1.len(), 2, "the first one removed");
        c.delete_playlist(&made.id).unwrap();
        assert!(c.playlists().unwrap().iter().all(|p| p.id != made.id), "deleted");
    }

    /// `cargo test -- --ignored` hits Navidrome's public demo server.
    #[test]
    #[ignore]
    fn live_navidrome_demo() {
        let c = Client::new(
            "https://demo.navidrome.org/",
            "demo",
            Auth::Password("demo".into()),
        );
        c.ping().unwrap();
        let albums = c.albums(AlbumList::All).unwrap();
        assert!(!albums.is_empty());
        for which in [
            AlbumList::Newest,
            AlbumList::Frequent,
            AlbumList::Recent,
            AlbumList::Random,
        ] {
            c.albums(which).unwrap();
        }
        let artists = c.artists().unwrap();
        assert!(!c.artist_albums(&artists[0].id).unwrap().is_empty());
        let genres = c.genres().unwrap();
        assert!(!c.genre_albums(&genres[0].name).unwrap().is_empty());
        let dated = albums.iter().find_map(|a| a.year).unwrap() as u16;
        let decade = dated - dated % 10;
        assert!(
            c.year_albums(decade, decade + 9)
                .unwrap()
                .iter()
                .all(|a| a.year.is_some_and(|y| y / 10 == dated as i32 / 10))
        );
        let word = albums[0].name.split_whitespace().next().unwrap();
        assert!(!c.search(word).unwrap().albums.is_empty(), "search {word}");
        let (album, songs) = c.album(&albums[0].id).unwrap();
        assert!(!songs.is_empty(), "{album:?}");
        assert!(
            !c.cover(album.cover_art.as_deref().unwrap(), 64)
                .unwrap()
                .is_empty()
        );
        let provider = SubsonicProvider {
            id: SourceId::new("subsonic-live"),
            name: "demo".to_string(),
            client: c.clone(),
            albums_path: std::env::temp_dir().join("larplayer-subsonic-live.subsonic-albums.v1.json"),
            albums: Mutex::new(None),
            refreshing: Mutex::new(()),
        };
        let track = neutral_track(songs[0].clone(), provider.id());
        let decoded = crate::stream::open(&provider, &track).unwrap();
        assert!(
            decoded.take(44_100).count() == 44_100,
            "decodes a second of audio while streaming"
        );
        // Rate and restore, star and unstar: the demo account is shared, so leave it as found.
        c.set_rating(&album.id, if album.user_rating == 4 { 3 } else { 4 })
            .unwrap();
        assert_ne!(c.album(&album.id).unwrap().0.user_rating, album.user_rating);
        c.set_rating(&album.id, album.user_rating).unwrap();
        assert_eq!(c.album(&album.id).unwrap().0.user_rating, album.user_rating);
        if let Some(song) = songs.iter().find(|s| s.starred.is_none()) {
            c.set_starred(&song.id, false, true).unwrap();
            assert!(c.starred().unwrap().songs.iter().any(|s| s.id == song.id));
            c.set_starred(&song.id, false, false).unwrap();
        }
        let bad = Client::new(
            "https://demo.navidrome.org",
            "demo",
            Auth::Password("nope".into()),
        );
        assert!(bad.ping().unwrap_err().to_string().contains("40"));
    }
}
