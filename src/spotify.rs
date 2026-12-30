//! Spotify: Spotify's own PKCE sign-in, account data from the Web API, and native
//! playback through the access point and the signed CDN.
//!
//! The protocol pieces (`OAuth`, the access point audio keys, storage-resolve and
//! extended metadata) live in the `spotifyapis` crate, adapted from Sonora. They run on
//! a private Tokio runtime; LARPlayer's side stays blocking. Audio is decrypted with the
//! file key as it arrives and handed to the normal rodio decoder, so the queue, gapless
//! hand-off and equalizer apply to Spotify as to every other provider.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use aes::Aes128;
use aes::cipher::{KeyIvInit as _, StreamCipher as _};
use anyhow::{Context as _, Result, bail};
use ctr::Ctr128BE;
use spotifyapis::Session as ApiSession;
use spotifyapis::access_point::{AudioKeyError, AudioKeys};
use spotifyapis::auth::{GrantStore, OAuth};
use spotifyapis::proto::collection::{CollectionItem, PageRequest, WriteRequest};
use spotifyapis::proto::extended_metadata::{
    Album as AlbumMessage, Artist as ArtistMessage, ExtensionKind, Image, MetadataMessage,
    Track as TrackMessage,
};
use spotifyapis::proto::searchview::SearchKind;

use crate::config::{self, SourceConfig};
use crate::provider::{
    Album as NeutralAlbum, AlbumId, AlbumList, Artist as NeutralArtist, ArtistId, Credit, AudioStream,
    CoverKey, Genre as NeutralGenre, ItemRef, LibraryShape, Provider, SearchResults, ShelfItem, SourceId,
    SourceKind, Track as NeutralTrack, TrackId,
};

/// The server recorded in the stored source. It only names the service.
pub const SERVER: &str = "https://api.spotify.com";
/// Spotify's own desktop client, which the PKCE redirect is registered to.
const CLIENT_ID: &str = "65b708073fc0480ea92a077233ca87bd";
const REDIRECT_URI: &str = "http://127.0.0.1:8989/login";
const SUCCESS: &str = "You can close this window and return to LARPlayer.";
const TRACK_PREFIX: &str = "spotify:track:";
const ALBUM_PREFIX: &str = "spotify:album:";
const ARTIST_PREFIX: &str = "spotify:artist:";
const COLLECTION_SET: &str = "collection";
const ARTISTS_SET: &str = "artist";
const COLLECTION_PAGE: i32 = 2_000;
const BATCH: usize = 500;
const SEARCH_LIMIT: usize = 20;
const IMAGE_CDN: &str = "https://image-cdn-fa.spotifycdn.com/image/";
const UNKNOWN: &str = "Unknown";
/// The counter Spotify's media files are encrypted with.
const MEDIA_COUNTER: [u8; 16] = [
    0x72, 0xe0, 0x67, 0xfb, 0xdd, 0xcb, 0xcf, 0x77, 0xeb, 0xe8, 0xbc, 0x64, 0x3f, 0x63, 0x0d, 0x93,
];

type Cipher = Ctr128BE<Aes128>;

/// A finished Spotify sign-in.
pub struct SessionInfo {
    pub username: String,
    pub display_name: Option<String>,
    pub grant: String,
}

/// Signs in through the browser and returns the account's names.
pub fn sign_in() -> Result<SessionInfo> {
    std::fs::create_dir_all(config::dir()).ok();
    let login = login_path();
    let runtime = runtime()?;
    let oauth = runtime.block_on(OAuth::login_pending(
        login.clone(),
        CLIENT_ID,
        REDIRECT_URI,
        SUCCESS,
        open_url,
    ))?;
    let session = Arc::new(ApiSession::new(oauth.clone()));
    let username = session.username().to_owned();
    let display_name = profile_name(&session, &runtime).ok();
    Ok(SessionInfo {
        username,
        display_name,
        grant: oauth.pending_grant()?,
    })
}

/// Whether a song couldn't be opened because Spotify keeps its songs from other apps on this
/// account. Only its own player (`crate::soloist`) can play them then.
pub fn refused(error: &anyhow::Error) -> bool {
    error.downcast_ref::<AudioKeyError>() == Some(&AudioKeyError::Denied)
}

/// Wakes the browser login's listener so a cancelled sign-in returns.
pub fn cancel_login() {
    OAuth::cancel_login(&login_path());
    // And stop listening for the browser, so the port's free for the next sign-in.
    spotifyapis::auth::release(REDIRECT_URI);
}

impl GrantStore for SourceConfig {
    fn read(&self) -> Result<String> {
        self.secret()
    }

    fn replace(&self, previous: &str, updated: &str) -> Result<()> {
        let expected: serde_json::Value = serde_json::from_str(previous)?;
        self.rotate_secret(|saved| {
            serde_json::from_str::<serde_json::Value>(saved).is_ok_and(|value| value == expected)
        }, updated)
    }
}

/// Migrate an old file only after checking the account and verifying the saved copy.
fn restore_account(source: &SourceConfig) -> Result<Arc<OAuth>> {
    let path = oauth_path(&source.user);
    let restore = || OAuth::restore_managed(Arc::new(source.clone()), CLIENT_ID, &source.user);
    if !path.try_exists()? {
        return restore();
    }
    if let Ok(existing) = restore() {
        std::fs::remove_file(path)?;
        return Ok(existing);
    }
    let old = OAuth::restore(path.clone(), CLIENT_ID)?.context("Missing Spotify grant")?;
    anyhow::ensure!(ApiSession::new(old).username() == source.user, "Spotify account mismatch");
    let grant = std::fs::read_to_string(&path)?;
    source.set_secret(&grant)?;
    anyhow::ensure!(source.secret()? == grant, "Could not verify migrated Spotify grant");
    let account = restore()?;
    std::fs::remove_file(path)?;
    Ok(account)
}

/// Forgets one Spotify account's sign-in.
pub fn sign_out(username: &str) {
    let _ = std::fs::remove_file(oauth_path(username));
    let _ = std::fs::remove_file(login_path());
}

/// With a thread of its own, so connections are served between calls too: Spotify's access
/// point hangs up on one that stops answering.
fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("spotify")
        .enable_all()
        .build()
        .context("cannot start the Spotify runtime")
}

fn login_path() -> PathBuf {
    config::dir().join("spotify-login.json")
}

/// The saved sign-in of `username`, hashed so an address is never a file name.
fn oauth_path(username: &str) -> PathBuf {
    let digest = md5::compute(username);
    config::dir().join(format!("spotify-{digest:x}.json"))
}

/// The device id the access point knows this app by, kept across launches.
fn device_id() -> String {
    let path = config::dir().join("spotify-device-id");
    if let Ok(id) = std::fs::read_to_string(&path) {
        let id = id.trim();
        if id.len() >= 32 {
            return id.to_owned();
        }
    }
    let id: String = (0..20)
        .map(|_| format!("{:02x}", fastrand::u8(..)))
        .collect();
    let _ = std::fs::create_dir_all(config::dir());
    let _ = std::fs::write(&path, &id);
    id
}

fn open_url(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    // Not `cmd /C start`: cmd reads each `&` in the link as the end of the command,
    // so the browser got the link cut off before its client_id.
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

fn profile_name(session: &Arc<ApiSession>, runtime: &tokio::runtime::Runtime) -> Result<String> {
    runtime.block_on(async {
        let uri = format!("spotify:user:{}", session.username());
        let mut payloads = session
            .extended_metadata([(uri.as_str(), ExtensionKind::UserProfile)])
            .await?;
        let payload = payloads
            .remove(&(ExtensionKind::UserProfile, uri))
            .context("Spotify sent no profile")?;
        let profile: spotifyapis::proto::extended_metadata::IdentityProfile = payload.decode()?;
        Ok(profile
            .name
            .map(|name| name.value)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| session.username().to_owned()))
    })
}

/// One Spotify account behind the app's provider contract.
pub struct SpotifyProvider {
    id: SourceId,
    name: String,
    session: Arc<ApiSession>,
    keys: AudioKeys,
    runtime: Arc<tokio::runtime::Runtime>,
    agent: ureq::Agent,
    /// What the account has saved, by URI, once it's been read: hearts show it.
    saved: Mutex<Option<HashSet<String>>>,
}

impl SpotifyProvider {
    pub fn new(config_source: &SourceConfig) -> Result<Self> {
        let oauth = restore_account(config_source).with_context(|| {
            format!("Spotify account {} is not signed in", config_source.name())
        })?;
        let session = Arc::new(ApiSession::new(oauth));
        let runtime = Arc::new(runtime()?);
        let keys = AudioKeys::new(session.clone(), device_id());
        Ok(Self {
            id: config_source.id.clone(),
            name: config_source.name(),
            session,
            keys,
            runtime,
            agent: ureq_agent()?,
            saved: Mutex::new(None),
        })
    }

    fn token(&self) -> Result<String> {
        self.runtime.block_on(self.session.access_token())
    }

    /// Reads a whole collection set in Spotify's own order.
    fn collection_items(&self, set: &str, prefix: &str) -> Result<Vec<CollectionItem>> {
        self.runtime.block_on(async {
            let mut found = Vec::new();
            let mut request = PageRequest {
                username: self.session.username().to_owned(),
                set: set.to_owned(),
                token: String::new(),
                limit: COLLECTION_PAGE,
            };
            loop {
                let page = self
                    .session
                    .collection_page(&request)
                    .await
                    .context("cannot read the saved Spotify collection")?;
                found.extend(
                    page.items
                        .into_iter()
                        .filter(|item| !item.is_removed && item.uri.starts_with(prefix)),
                );
                if page.next.is_empty() {
                    return Ok(found);
                }
                request.token = page.next;
            }
        })
    }

    /// Loads one extension for each URI, keeping the ones Spotify answers for.
    fn metadata_map<M: MetadataMessage>(
        &self,
        uris: &[String],
        kind: ExtensionKind,
    ) -> Result<HashMap<String, M>> {
        let mut found = HashMap::new();
        for chunk in uris.chunks(BATCH) {
            let queries = chunk.iter().map(|uri| (uri.as_str(), kind));
            let payloads = self
                .runtime
                .block_on(self.session.extended_metadata(queries))
                .context("cannot read Spotify catalogue metadata")?;
            for uri in chunk {
                if let Some(payload) = payloads.get(&(kind, uri.clone()))
                    && let Ok(message) = payload.decode::<M>()
                {
                    found.insert(uri.clone(), message);
                }
            }
        }
        Ok(found)
    }

    /// The recording to play for a song, and its file: the song's own, or else the first
    /// substitute Spotify can play in the account's country.
    fn playable(&self, id: &str) -> Result<([u8; 16], [u8; 20])> {
        let uri = format!("{TRACK_PREFIX}{id}");
        let song = self
            .metadata_map::<TrackMessage>(std::slice::from_ref(&uri), ExtensionKind::TrackV4)?
            .remove(&uri)
            .context("Spotify sent no track metadata")?;
        if let Some(found) = recording(&song) {
            return Ok(found);
        }
        let others = substitutes(&song);
        let messages = self.metadata_map::<TrackMessage>(&others, ExtensionKind::TrackV4)?;
        others
            .iter()
            .find_map(|uri| recording(messages.get(uri)?))
            .context("Spotify has no playable file for this track")
    }

    fn remember_saved(&self, items: &[CollectionItem]) -> HashSet<String> {
        let saved: HashSet<String> = items.iter().map(|item| item.uri.clone()).collect();
        *self.saved.lock().unwrap_or_else(PoisonError::into_inner) = Some(saved.clone());
        saved
    }

    /// Every saved URI. A failed read leaves the hearts empty, and is tried again next time.
    fn saved(&self) -> HashSet<String> {
        let known = self.saved.lock().unwrap_or_else(PoisonError::into_inner).clone();
        known.unwrap_or_else(|| match self.collection_items(COLLECTION_SET, "spotify:") {
            Ok(items) => self.remember_saved(&items),
            Err(error) => {
                eprintln!("spotify: {error:#}");
                HashSet::new()
            }
        })
    }

    fn mark_tracks(&self, tracks: &mut [NeutralTrack]) {
        let saved = self.saved();
        for track in tracks {
            track.starred = saved.contains(&format!("{TRACK_PREFIX}{}", track.id.id)).then(String::new);
        }
    }

    fn mark_albums(&self, albums: &mut [NeutralAlbum]) {
        let saved = self.saved();
        for album in albums {
            album.starred = saved.contains(&format!("{ALBUM_PREFIX}{}", album.id.id)).then(String::new);
        }
    }

    /// Adds to or removes from the library, as Spotify's own apps do (Sonora's `set_saved`).
    fn set_saved(&self, uri: String, on: bool) -> Result<()> {
        let now = std::time::UNIX_EPOCH.elapsed()?;
        let request = WriteRequest {
            username: self.session.username().to_owned(),
            set: COLLECTION_SET.to_owned(),
            items: vec![CollectionItem {
                uri: uri.clone(),
                added_at: on.then(|| i32::try_from(now.as_secs())).transpose()?,
                is_removed: !on,
            }],
            update_id: format!("larplayer-{}-{}", now.as_nanos(), std::process::id()),
        };
        self.runtime
            .block_on(self.session.update_collection(&request, ""))
            .context("Spotify didn't save it")?;
        if let Some(saved) = self.saved.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
            if on {
                saved.insert(uri);
            } else {
                saved.remove(&uri);
            }
        }
        Ok(())
    }

    fn saved_tracks(&self) -> Result<Vec<NeutralTrack>> {
        let items = self.collection_items(COLLECTION_SET, "spotify:")?;
        // Liked songs is the freshest read there is, so hearts follow it from here.
        self.remember_saved(&items);
        let uris: Vec<String> = items
            .iter()
            .filter(|item| item.uri.starts_with(TRACK_PREFIX))
            .map(|item| item.uri.clone())
            .collect();
        let mut messages = self.metadata_map::<TrackMessage>(&uris, ExtensionKind::TrackV4)?;
        Ok(items
            .iter()
            .filter(|item| item.uri.starts_with(TRACK_PREFIX))
            .filter_map(|item| {
                let message = messages.remove(&item.uri)?;
                track_from_message(
                    &item.uri,
                    &message,
                    &self.id,
                    item.added_at.map(|at| at.to_string()),
                )
            })
            .collect())
    }

    fn saved_albums(&self) -> Result<Vec<NeutralAlbum>> {
        let items = self.collection_items(COLLECTION_SET, "spotify:")?;
        let uris: Vec<String> = items
            .iter()
            .filter(|item| item.uri.starts_with(ALBUM_PREFIX))
            .map(|item| item.uri.clone())
            .collect();
        let mut messages = self.metadata_map::<AlbumMessage>(&uris, ExtensionKind::AlbumV4)?;
        Ok(items
            .iter()
            .filter(|item| item.uri.starts_with(ALBUM_PREFIX))
            .filter_map(|item| {
                let message = messages.remove(&item.uri)?;
                album_from_message(
                    &item.uri,
                    &message,
                    &self.id,
                    item.added_at.map(|at| at.to_string()),
                )
            })
            .collect())
    }

    fn followed_artists(&self) -> Result<Vec<NeutralArtist>> {
        let items = self.collection_items(ARTISTS_SET, ARTIST_PREFIX)?;
        let uris: Vec<String> = items.iter().map(|item| item.uri.clone()).collect();
        let mut messages = self.metadata_map::<ArtistMessage>(&uris, ExtensionKind::ArtistV4)?;
        Ok(items
            .iter()
            .filter_map(|item| {
                let message = messages.remove(&item.uri)?;
                artist_from_message(&item.uri, &message, &self.id)
            })
            .collect())
    }
}

/// Says what a refused key means for whoever wants to hear the song.
fn explained(error: anyhow::Error) -> anyhow::Error {
    match error.downcast_ref::<AudioKeyError>() {
        Some(AudioKeyError::Premium) => anyhow::anyhow!("Spotify Premium is required to play this track"),
        Some(AudioKeyError::Denied) => error.context("Spotify blocks other apps on this account"),
        _ => error,
    }
}

impl Provider for SpotifyProvider {
    fn id(&self) -> &SourceId {
        &self.id
    }

    fn kind(&self) -> SourceKind {
        SourceKind::Spotify
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn shape(&self) -> LibraryShape {
        LibraryShape::Saved
    }

    fn edits_files(&self) -> bool {
        false
    }

    fn rates_albums(&self) -> bool {
        false
    }

    fn ping(&self) -> Result<()> {
        // The account was just signed in, and `/me` is rate limited; a token that can be
        // refreshed is proof enough that the stored sign-in is usable.
        self.token().map(|_| ())
    }

    fn albums(&self, which: AlbumList) -> Result<Vec<NeutralAlbum>> {
        let mut albums = self.saved_albums()?;
        if which == AlbumList::Random {
            fastrand::shuffle(&mut albums);
        }
        Ok(albums)
    }

    fn album(&self, id: &AlbumId) -> Result<(NeutralAlbum, Vec<NeutralTrack>)> {
        let uri = format!("{ALBUM_PREFIX}{}", id.id);
        let message = self
            .metadata_map::<AlbumMessage>(std::slice::from_ref(&uri), ExtensionKind::AlbumV4)?
            .remove(&uri)
            .with_context(|| format!("Spotify has no album {}", id.id))?;
        let mut album = album_from_message(&uri, &message, &self.id, None)
            .with_context(|| format!("cannot read the Spotify album {}", id.id))?;
        let track_uris: Vec<String> = message
            .disc
            .iter()
            .flat_map(|disc| &disc.track)
            .filter_map(|track| track.gid.as_deref().and_then(spotifyapis::id::base62))
            .map(|track| format!("{TRACK_PREFIX}{track}"))
            .collect();
        let messages = self.metadata_map::<TrackMessage>(&track_uris, ExtensionKind::TrackV4)?;
        let mut tracks = ordered_track_rows(&track_uris, &messages, &self.id);
        for track in &mut tracks {
            track.album = album.name.clone();
            track.album_id = album.id.clone();
            if track.cover.is_none() {
                track.cover = album.cover.clone();
            }
        }
        album.duration = tracks.iter().map(|track| track.duration).sum();
        self.mark_tracks(&mut tracks);
        self.mark_albums(std::slice::from_mut(&mut album));
        Ok((album, tracks))
    }

    fn artists(&self) -> Result<Vec<NeutralArtist>> {
        self.followed_artists()
    }

    fn artist_albums(&self, id: &ArtistId) -> Result<Vec<NeutralAlbum>> {
        let uri = format!("{ARTIST_PREFIX}{}", id.id);
        let message = self
            .metadata_map::<ArtistMessage>(std::slice::from_ref(&uri), ExtensionKind::ArtistV4)?
            .remove(&uri)
            .with_context(|| format!("Spotify has no artist {}", id.id))?;
        let mut uris = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for group in message
            .album_group
            .iter()
            .chain(&message.single_group)
            .chain(&message.compilation_group)
        {
            for album in &group.album {
                let Some(id) = album.gid.as_deref().and_then(spotifyapis::id::base62) else {
                    continue;
                };
                let uri = format!("{ALBUM_PREFIX}{id}");
                if seen.insert(uri.clone()) {
                    uris.push(uri);
                }
            }
        }
        let mut messages = self.metadata_map::<AlbumMessage>(&uris, ExtensionKind::AlbumV4)?;
        let mut albums: Vec<NeutralAlbum> = uris
            .iter()
            .filter_map(|uri| {
                let message = messages.remove(uri)?;
                album_from_message(uri, &message, &self.id, None)
            })
            .collect();
        self.mark_albums(&mut albums);
        Ok(albums)
    }

    fn genres(&self) -> Result<Vec<NeutralGenre>> {
        Ok(Vec::new())
    }

    fn has_home(&self) -> bool {
        true
    }

    fn home(&self, sink: &mut dyn FnMut(crate::provider::HomeFeed)) -> Result<()> {
        let saved = self.saved();
        let mark = |track: &mut NeutralTrack| {
            track.starred = saved.contains(&format!("{TRACK_PREFIX}{}", track.id.id)).then(String::new);
        };
        self.runtime.block_on(crate::spotify_home::home(&self.session, &self.id, &mut |mut feed: crate::provider::HomeFeed| {
            let shelves = feed.shelves.iter_mut().flat_map(|shelf| &mut shelf.items);
            for item in feed.listen_again.iter_mut().chain(shelves) {
                if let ShelfItem::Track(track) = item {
                    mark(track);
                }
            }
            feed.quick_picks.iter_mut().for_each(&mark);
            sink(feed);
        }))
    }

    fn moods(&self) -> Result<Vec<NeutralGenre>> {
        self.runtime.block_on(crate::spotify_home::landing(&self.session, &self.id))
    }

    fn mood(&self, id: &crate::provider::GenreId) -> Result<Vec<crate::provider::Shelf>> {
        self.runtime.block_on(crate::spotify_home::page(&self.session, &self.id, id.as_str()))
    }

    fn has_moods(&self) -> bool {
        true
    }

    fn has_playlists(&self) -> bool {
        true
    }

    fn can_add_to_playlists(&self) -> bool {
        true
    }

    fn playlists(&self) -> Result<Vec<crate::provider::Playlist>> {
        self.runtime.block_on(crate::spotify_home::playlists(&self.session, &self.id))
    }

    fn playlist(
        &self,
        id: &crate::provider::PlaylistId,
    ) -> Result<(crate::provider::Playlist, Vec<NeutralTrack>)> {
        let (playlist, mut tracks) = self
            .runtime
            .block_on(crate::spotify_home::playlist(&self.session, &self.id, id.as_str()))?;
        self.mark_tracks(&mut tracks);
        Ok((playlist, tracks))
    }

    fn create_playlist(
        &self,
        name: &str,
        songs: &[TrackId],
    ) -> Result<crate::provider::PlaylistId> {
        self.runtime
            .block_on(crate::spotify_home::create_playlist(&self.session, &self.id, name, songs))
    }

    fn update_playlist(
        &self,
        id: &crate::provider::PlaylistId,
        name: Option<&str>,
        add: &[TrackId],
    ) -> Result<()> {
        self.runtime.block_on(crate::spotify_home::update_playlist(
            &self.session,
            &self.id,
            id,
            name,
            add,
        ))
    }

    fn remove_playlist_entry(
        &self,
        id: &crate::provider::PlaylistId,
        row: &crate::provider::PlaylistRemoval,
    ) -> Result<()> {
        self.runtime
            .block_on(crate::spotify_home::remove_playlist_entry(
                &self.session,
                &self.id,
                id,
                row,
            ))
    }

    fn can_reorder_playlists(&self) -> bool {
        true
    }

    fn reorder_playlist(
        &self,
        id: &crate::provider::PlaylistId,
        from: usize,
        to: usize,
    ) -> Result<()> {
        self.runtime.block_on(crate::spotify_home::reorder_playlist(
            &self.session,
            &self.id,
            id,
            from,
            to,
        ))
    }

    fn delete_playlist(&self, id: &crate::provider::PlaylistId) -> Result<()> {
        self.runtime
            .block_on(crate::spotify_home::delete_playlist(&self.session, &self.id, id))
    }

    fn has_radio(&self) -> bool {
        true
    }

    fn radio(
        &self,
        seed: &crate::provider::RadioSeed,
        _from: Option<&str>,
    ) -> Result<(Vec<NeutralTrack>, Option<String>)> {
        let device = device_id();
        let mut tracks = self
            .runtime
            .block_on(crate::spotify_home::radio(&self.session, &self.id, &device, seed))?;
        self.mark_tracks(&mut tracks);
        Ok((tracks, None))
    }

    fn search(&self, query: &str) -> Result<SearchResults> {
        let (artist_uris, album_uris, track_uris) = self.runtime.block_on(async {
            let artists = self
                .session
                .search(query, SearchKind::Artist, SEARCH_LIMIT)
                .await?;
            let albums = self
                .session
                .search(query, SearchKind::Album, SEARCH_LIMIT)
                .await?;
            let tracks = self
                .session
                .search(query, SearchKind::Track, SEARCH_LIMIT)
                .await?;
            let albums: Vec<String> = albums
                .hits
                .into_iter()
                .map(|hit| hit.uri)
                .filter(|uri| uri.starts_with(ALBUM_PREFIX))
                .take(SEARCH_LIMIT)
                .collect();
            let tracks: Vec<String> = tracks
                .hits
                .into_iter()
                .map(|hit| hit.uri)
                .filter(|uri| uri.starts_with(TRACK_PREFIX))
                .take(SEARCH_LIMIT)
                .collect();
            let artists: Vec<String> = artists
                .hits
                .into_iter()
                .map(|hit| hit.uri)
                .filter(|uri| uri.starts_with(ARTIST_PREFIX))
                .take(SEARCH_LIMIT)
                .collect();
            anyhow::Ok((artists, albums, tracks))
        })?;
        let mut artist_messages =
            self.metadata_map::<ArtistMessage>(&artist_uris, ExtensionKind::ArtistV4)?;
        let artists = artist_uris
            .iter()
            .filter_map(|uri| {
                let message = artist_messages.remove(uri)?;
                artist_from_message(uri, &message, &self.id)
            })
            .collect();
        let mut album_messages =
            self.metadata_map::<AlbumMessage>(&album_uris, ExtensionKind::AlbumV4)?;
        let mut albums: Vec<NeutralAlbum> = album_uris
            .iter()
            .filter_map(|uri| {
                let message = album_messages.remove(uri)?;
                album_from_message(uri, &message, &self.id, None)
            })
            .collect();
        let mut track_messages =
            self.metadata_map::<TrackMessage>(&track_uris, ExtensionKind::TrackV4)?;
        let mut tracks: Vec<NeutralTrack> = track_uris
            .iter()
            .filter_map(|uri| {
                let message = track_messages.remove(uri)?;
                track_from_message(uri, &message, &self.id, None)
            })
            .collect();
        self.mark_albums(&mut albums);
        self.mark_tracks(&mut tracks);
        Ok(SearchResults { artists, albums, tracks, videos: Vec::new() })
    }

    fn starred(&self) -> Result<SearchResults> {
        // Spotify's saved tracks are its Liked Songs; the saved albums have their own view.
        Ok(SearchResults {
            artists: Vec::new(),
            albums: Vec::new(),
            tracks: self.saved_tracks()?,
            videos: Vec::new(),
        })
    }

    fn set_rating(&self, _album: &AlbumId, _rating: u8) -> Result<()> {
        bail!("Spotify has no album ratings")
    }

    fn set_starred(&self, item: ItemRef<'_>, on: bool) -> Result<()> {
        let uri = match item {
            ItemRef::Track(id) => format!("{TRACK_PREFIX}{}", id.id),
            ItemRef::Album(id) => format!("{ALBUM_PREFIX}{}", id.id),
        };
        self.set_saved(uri, on)
    }

    fn scrobble(&self, _track: &TrackId, _submission: bool) -> Result<()> {
        // Playback is reported by the access point session, not the Web API.
        Ok(())
    }

    /// The key is the image's URL on Spotify's public image server.
    fn public_cover(&self, cover: Option<&CoverKey>, _album: &AlbumId) -> Option<String> {
        cover.map(|c| c.id.clone())
    }

    fn cover(&self, cover: &CoverKey, _size: u32) -> Result<Vec<u8>> {
        let response = self
            .agent
            .get(&cover.id)
            .config()
            .http_status_as_error(false)
            .build()
            .call()?;
        if !response.status().is_success() {
            bail!("Spotify's image server answered {}", response.status());
        }
        Ok(response
            .into_body()
            .with_config()
            .limit(64 << 20)
            .read_to_vec()?)
    }

    fn sign_in_player(&self, port: u16) -> Result<()> {
        self.runtime.block_on(spotifyapis::zeroconf::sign_in(&self.session, port))
    }

    fn audio(&self, track: &NeutralTrack) -> Result<AudioStream> {
        let (gid, file) = self.playable(track.id.as_str())?;
        let (key, urls) = self.runtime.block_on(async {
            let key = self.keys.get(gid, file).await.map_err(explained)?;
            let urls = self.session.audio_urls(&hex(&file)).await?;
            anyhow::Ok((key, urls))
        })?;
        let mut response = Err(anyhow::anyhow!("Spotify gave no CDN url"));
        for url in &urls {
            response = self
                .agent
                .get(url)
                .header("Accept-Encoding", "identity")
                .call()
                .context("Spotify's audio server didn't answer");
            if response.is_ok() {
                break;
            }
        }
        let response = response?;
        let length = response
            .headers()
            .get("content-length")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok());
        let cipher = Cipher::new(&key.into(), &MEDIA_COUNTER.into());
        Ok(AudioStream {
            length,
            format: "ogg".into(),
            body: Box::new(Decrypted {
                inner: response.into_body().into_reader(),
                cipher,
            }),
            reopen: None,
            live: false,
        })
    }
}

/// Decrypts a Spotify Ogg file as the decoder reads it.
struct Decrypted<R> {
    inner: R,
    cipher: Cipher,
}

impl<R: Read> Read for Decrypted<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.cipher.apply_keystream(&mut buffer[..count]);
        Ok(count)
    }
}

/// The track's id and its best Vorbis file: 320, then 160, then 96 kbps.
fn recording(track: &TrackMessage) -> Option<([u8; 16], [u8; 20])> {
    let file = [2, 1, 0].into_iter().find_map(|format| {
        let file = track.file.iter().find(|file| file.format == Some(format))?;
        file.file_id().try_into().ok()
    })?;
    Some((track.gid().try_into().ok()?, file))
}

/// The recordings Spotify names in place of a track it has no files for.
fn substitutes(track: &TrackMessage) -> Vec<String> {
    let ids = track.alternative.iter().filter_map(|other| spotifyapis::id::base62(other.gid()));
    ids.map(|id| format!("{TRACK_PREFIX}{id}")).collect()
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn ureq_agent() -> Result<ureq::Agent> {
    Ok(ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .into())
}

/// Where Spotify's catalogue images are served from.
pub(crate) fn image_cdn() -> &'static str {
    IMAGE_CDN
}

/// The CDN URL for one Spotify catalogue image.
fn image_url(image: &Image) -> Option<String> {
    let id = image.file_id.as_deref().filter(|id| !id.is_empty())?;
    Some(format!("{IMAGE_CDN}{}", hex(id)))
}

fn best_image(images: &[Image]) -> Option<String> {
    images
        .iter()
        .filter(|image| image.file_id.is_some())
        .max_by_key(|image| image.width.unwrap_or(0))
        .and_then(image_url)
}

/// An album's cover, from either of the places Spotify puts it.
fn album_image(album: &AlbumMessage) -> Option<String> {
    best_image(&album.cover).or_else(|| best_image(&album.cover_group.as_ref()?.image))
}

fn credits(artists: &[spotifyapis::proto::extended_metadata::Artist], source: &SourceId) -> Vec<Credit> {
    artists
        .iter()
        .filter_map(|artist| Some(Credit {
            id: ArtistId::new(source.clone(), spotifyapis::id::base62(artist.gid.as_deref()?)?),
            name: artist.name.clone()?,
        }))
        .collect()
}

fn join_names<'a>(mut names: impl Iterator<Item = &'a str>) -> String {
    let mut joined = names.next().unwrap_or_default().to_owned();
    for name in names {
        joined.push_str(", ");
        joined.push_str(name);
    }
    joined
}

/// Metadata is keyed by URI, but each occurrence in the original order is a row.
pub(crate) fn ordered_track_rows(
    uris: &[String],
    messages: &HashMap<String, TrackMessage>,
    source: &SourceId,
) -> Vec<NeutralTrack> {
    uris.iter()
        .filter_map(|uri| track_from_message(uri, messages.get(uri)?, source, None))
        .collect()
}

pub(crate) fn track_from_message(
    uri: &str,
    track: &TrackMessage,
    source: &SourceId,
    starred: Option<String>,
) -> Option<NeutralTrack> {
    let id = uri.strip_prefix(TRACK_PREFIX)?;
    let album = track.album.as_ref();
    let album_id = album
        .and_then(|album| album.gid.as_deref())
        .and_then(spotifyapis::id::base62)
        .unwrap_or_default();
    let cover = album
        .and_then(album_image)
        .map(|url| CoverKey::new(source.clone(), url));
    Some(NeutralTrack {
        credits: credits(&track.artist, source),
        id: TrackId::new(source.clone(), id),
        title: track
            .name
            .clone()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| UNKNOWN.to_owned()),
        artist: join_names(
            track
                .artist
                .iter()
                .filter_map(|artist| artist.name.as_deref()),
        ),
        album: album
            .and_then(|album| album.name.clone())
            .unwrap_or_default(),
        track: (track.track_number > 0).then_some(track.track_number as u32),
        disc_number: (track.disc_number > 0).then_some(track.disc_number as u32),
        duration: track.duration_ms.unwrap_or(0).max(0) as u32 / 1000,
        cover,
        album_id: AlbumId::new(source.clone(), album_id),
        starred,
        playlist_entry: None,
        location: None,
        format: None,
    })
}

pub(crate) fn album_from_message(
    uri: &str,
    album: &AlbumMessage,
    source: &SourceId,
    starred: Option<String>,
) -> Option<NeutralAlbum> {
    let id = uri.strip_prefix(ALBUM_PREFIX)?;
    let cover = album_image(album).map(|url| CoverKey::new(source.clone(), url));
    Some(NeutralAlbum {
        credits: credits(&album.artist, source),
        id: AlbumId::new(source.clone(), id),
        name: album
            .name
            .clone()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| UNKNOWN.to_owned()),
        artist: join_names(
            album
                .artist
                .iter()
                .filter_map(|artist| artist.name.as_deref()),
        ),
        year: album.date.as_ref().and_then(|date| date.year),
        song_count: album
            .disc
            .iter()
            .flat_map(|disc| &disc.track)
            .filter(|track| track.gid.as_deref().is_some_and(|gid| gid.len() == 16))
            .count() as u32,
        duration: 0,
        cover,
        starred,
        user_rating: 0,
        disc_titles: Vec::new(),
        genre: None,
    })
}

pub(crate) fn artist_from_message(
    uri: &str,
    artist: &ArtistMessage,
    source: &SourceId,
) -> Option<NeutralArtist> {
    let id = uri.strip_prefix(ARTIST_PREFIX)?;
    let cover = best_image(&artist.portrait)
        .or_else(|| {
            artist
                .portrait_group
                .as_ref()
                .and_then(|group| best_image(&group.image))
        })
        .map(|url| CoverKey::new(source.clone(), url));
    let album_count = [
        &artist.album_group,
        &artist.single_group,
        &artist.compilation_group,
    ]
    .into_iter()
    .flat_map(|groups| groups.iter())
    .flat_map(|group| &group.album)
    .count() as u32;
    Some(NeutralArtist {
        id: ArtistId::new(source.clone(), id),
        name: artist
            .name
            .clone()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| UNKNOWN.to_owned()),
        album_count,
        cover,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotifyapis::proto::extended_metadata::ImageGroup;

    #[test]
    fn a_song_has_its_albums_cover_wherever_spotify_puts_it() {
        let images = || vec![Image { file_id: Some(vec![0xab, 0x67].into()), width: Some(300), ..Image::default() }];
        let albums = [
            AlbumMessage { cover: images(), ..AlbumMessage::default() },
            AlbumMessage { cover_group: Some(ImageGroup { image: images() }), ..AlbumMessage::default() },
        ];
        for album in albums {
            let track = TrackMessage { album: Some(album), ..TrackMessage::default() };
            let source = SourceId::new("spotify");
            let row = track_from_message("spotify:track:x", &track, &source, None).unwrap();
            assert_eq!(row.cover.unwrap().id, format!("{IMAGE_CDN}ab67"));
        }
    }

    #[test]
    fn a_refused_key_says_what_it_means_and_offers_spotifys_player() {
        let error = explained(AudioKeyError::Denied.into());
        assert!(refused(&error));
        assert_eq!(error.to_string(), "Spotify blocks other apps on this account");
        assert!(!refused(&explained(AudioKeyError::Throttled.into())));
        assert!(!refused(&explained(AudioKeyError::Premium.into())));
    }

    /// The access point drops a connection that stops answering its pings, so songs after the
    /// first got no key: it has to be served while nobody's asking for anything.
    #[test]
    fn connections_are_served_between_calls() {
        let runtime = runtime().unwrap();
        let (served, done) = std::sync::mpsc::channel();
        runtime.block_on(async {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                served.send(()).ok();
            });
        });
        assert!(done.recv_timeout(Duration::from_secs(5)).is_ok());
    }

    /// Spotify leaves the files out of a song that isn't sold in the account's country and names
    /// the recordings that are.
    #[test]
    fn a_song_without_files_plays_a_substitute() {
        use spotifyapis::proto::extended_metadata::{AudioFile, TrackReference};
        let song = TrackMessage {
            gid: Some(vec![1; 16].into()),
            alternative: vec![TrackReference { gid: Some(vec![0; 16].into()) }, TrackReference { gid: None }],
            ..Default::default()
        };
        assert_eq!(recording(&song), None);
        assert_eq!(substitutes(&song), [format!("spotify:track:{}", "0".repeat(22))]);
        let other = TrackMessage {
            gid: Some(vec![2; 16].into()),
            file: vec![AudioFile { file_id: Some(vec![3; 20].into()), format: Some(1), ..Default::default() }],
            ..Default::default()
        };
        assert_eq!(recording(&other), Some(([2; 16], [3; 20])));
    }

    #[test]
    fn repeated_tracks_survive_metadata_lookup() {
        let a = "spotify:track:a".to_owned();
        let b = "spotify:track:b".to_owned();
        let messages = HashMap::from([(a.clone(), TrackMessage::default()), (b.clone(), TrackMessage::default())]);
        let rows = ordered_track_rows(&[a.clone(), b, a], &messages, &"spotify".into());
        assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), ["a", "b", "a"]);
    }

    #[test]
    fn maps_a_catalogue_track() {
        let message = TrackMessage {
            name: Some("Song".into()),
            album: Some(AlbumMessage {
                name: Some("Album".into()),
                ..Default::default()
            }),
            artist: vec![spotifyapis::proto::extended_metadata::Artist {
                name: Some("Artist".into()),
                ..Default::default()
            }],
            track_number: 2,
            disc_number: 1,
            duration_ms: Some(180_000),
            ..Default::default()
        };
        let source = SourceId::new("spotify-1");
        let track = track_from_message("spotify:track:abc", &message, &source, None).unwrap();
        assert_eq!(track.id, TrackId::new(source, "abc"));
        assert_eq!(track.album, "Album");
        assert_eq!(track.duration, 180);
        assert_eq!(track.artist, "Artist");
        // No ID, no link; with one, the name opens that artist.
        assert!(track.credits.is_empty());
        let mut message = message;
        message.artist[0].gid = Some(vec![0; 16].into());
        let linked = track_from_message("spotify:track:abc", &message, &track.id.source().clone(), None).unwrap();
        assert_eq!(linked.credits[0].name, "Artist");
        assert_eq!(linked.credits[0].id.id.len(), 22);
        assert_eq!(track.track, Some(2));
    }

    #[test]
    fn maps_a_catalogue_album() {
        let message = AlbumMessage {
            name: Some("Album".into()),
            artist: vec![spotifyapis::proto::extended_metadata::Artist {
                name: Some("Artist".into()),
                ..Default::default()
            }],
            date: Some(spotifyapis::proto::extended_metadata::Date {
                year: Some(1971),
                ..Default::default()
            }),
            ..Default::default()
        };
        let source = SourceId::new("spotify-1");
        let album = album_from_message("spotify:album:alb", &message, &source, None).unwrap();
        assert_eq!(album.id, AlbumId::new(source, "alb"));
        assert_eq!(album.year, Some(1971));
        assert_eq!(album.artist, "Artist");
    }

    #[test]
    fn maps_a_catalogue_artist() {
        let message = ArtistMessage {
            name: Some("Artist".into()),
            ..Default::default()
        };
        let source = SourceId::new("spotify-1");
        let artist = artist_from_message("spotify:artist:art", &message, &source).unwrap();
        assert_eq!(artist.id, ArtistId::new(source, "art"));
        assert_eq!(artist.name, "Artist");
        assert_eq!(artist.album_count, 0);
    }
}
