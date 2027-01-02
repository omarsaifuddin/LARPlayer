//! YouTube Music, adapted from Sonora's provider over its asynchronous InnerTube client.
//!
//! The application provider contract is blocking, so network calls run on a small Tokio
//! runtime owned by this provider. Audio remains a streamed response and is bridged to the
//! player's blocking reader on the decoder thread.

use std::io::{self, Cursor, Read};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use ytmusic::{Album as YtAlbum, Track as YtTrack, YtMusic};

use crate::config::SourceConfig;
use crate::provider::{
    Album, AlbumId, AlbumList, Artist, ArtistId, Credit, AudioStream, CoverKey, Genre, GenreId, HomeFeed,
    ItemRef, LibraryShape, Playlist, PlaylistId, Provider, RadioSeed, SearchResults, Shelf,
    SourceId, SourceKind, Track, TrackId,
};

pub const LOGIN_URL: &str = "https://accounts.google.com/ServiceLogin?ltmpl=music&service=youtube&passive=true&continue=https%3A%2F%2Fwww.youtube.com%2Fsignin%3Faction_handle_signin%3Dtrue%26next%3Dhttps%253A%252F%252Fmusic.youtube.com%252F";
pub const SERVER: &str = "https://music.youtube.com";
const PROOF_COOKIES: &[&str] = &["SAPISID", "__Secure-3PAPISID"];

/// Strip browser attributes and require a real signed-in Google session.
pub fn validate_cookies(input: &str) -> Result<String> {
    let pairs: Vec<&str> = input
        .split(';')
        .map(str::trim)
        .filter(|pair| pair.contains('=') && !pair.contains(char::is_whitespace))
        .collect();
    if !pairs
        .iter()
        .filter_map(|pair| pair.split_once('='))
        .any(|(name, _)| PROOF_COOKIES.contains(&name))
    {
        bail!("Google sign-in did not provide SAPISID cookies");
    }
    Ok(pairs.join("; "))
}

/// One YouTube account or Brand channel reachable with a signed-in Google session.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Channel {
    pub authuser: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_id: Option<String>,
    /// Key identifying this channel across account switchers (`page_id`, handle/email, or name).
    pub key: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl Channel {
    pub(crate) fn from_identity(authuser: usize, identity: ytmusic::Identity) -> Self {
        let key = identity.key();
        Self {
            authuser,
            page_id: identity.page_id,
            key,
            name: identity.profile.name,
            detail: identity.profile.email,
        }
    }

    pub(crate) fn is(&self, authuser: usize, page_id: Option<&str>) -> bool {
        self.authuser == authuser && self.page_id.as_deref() == page_id
    }

    pub(crate) fn source_config(&self) -> SourceConfig {
        let user = Some(self.key.as_str())
            .filter(|k| !k.is_empty())
            .or_else(|| self.detail.as_deref().filter(|d| !d.is_empty()))
            .unwrap_or(&self.name);
        SourceConfig::new(SourceKind::YouTube, SERVER, user, false).with_label(self.name.clone())
    }
}

/// Credential payload stored for a signed-in YouTube Music source.
/// Legacy raw `Cookie` headers still parse cleanly as `authuser = 0, page_id = None`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct StoredSession {
    pub cookies: String,
    #[serde(default)]
    pub authuser: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<Channel>,
}

impl StoredSession {
    pub(crate) fn parse(secret: &str) -> Result<Self> {
        let trimmed = secret.trim();
        let mut session = if trimmed.starts_with('{') {
            serde_json::from_str::<Self>(trimmed).context("parsing YouTube Music session")?
        } else {
            Self {
                cookies: secret.to_owned(),
                authuser: 0,
                page_id: None,
                channels: Vec::new(),
            }
        };
        session.cookies = validate_cookies(&session.cookies)?;
        Ok(session)
    }

    pub(crate) fn for_channel(cookies: String, channel: &Channel, channels: Vec<Channel>) -> Self {
        Self {
            cookies,
            authuser: channel.authuser,
            page_id: channel.page_id.clone(),
            channels,
        }
    }

    pub(crate) fn encode(&self) -> Result<String> {
        serde_json::to_string(self).context("encoding YouTube Music session")
    }
}

fn collect_channels(
    index: usize,
    identities: Vec<ytmusic::Identity>,
    found: &mut Vec<Channel>,
    seen: &mut std::collections::HashSet<String>,
) -> bool {
    let known = found.len();
    for identity in identities {
        if seen.insert(identity.key()) {
            found.push(Channel::from_identity(index, identity));
        }
    }
    found.len() > known
}

/// Discovers every YouTube account and Brand channel reachable by `cookies` (matching
/// Sonora's `accounts::list` across `authuser = 0..8`).
pub(crate) fn discover_channels(cookies: &str) -> Result<Vec<Channel>> {
    discover_channels_for(None, cookies)
}

/// Same as [`discover_channels`], but when `source_id` is `Some` it loads and rotates the
/// source's persisted cookie jar instead of sending the unrotated seed string from the keyring.
pub(crate) fn discover_channels_for(
    source_id: Option<&SourceId>,
    cookies: &str,
) -> Result<Vec<Channel>> {
    let cookies = validate_cookies(cookies)?;
    let persisted = source_id.map(cookie_path);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting channel discovery runtime")?;
    runtime.block_on(async move {
        const LIMIT: usize = 8;
        let mut found = Vec::new();
        let mut seen = std::collections::HashSet::new();
        // If we are reading from an existing source's cookie store and it hasn't been rotated
        // recently, rotate once up front just like Sonora's `restore_cookies`.
        if let Some(path) = &persisted
            && path.exists()
            && !is_fresh(rotated_at(path))
        {
            let probe = YtMusic::with_cookies(cookies.clone()).persist_cookies(path.clone());
            if let Err(error) = probe.rotate_cookies().await {
                let msg = format!("{error:#}");
                if !msg.contains("429") {
                    eprintln!("ytmusic: cookie rotation before channel discovery failed: {msg}");
                }
            }
        }
        for index in 0..LIMIT {
            let mut client = YtMusic::with_cookies(cookies.clone()).as_user(index);
            if let Some(path) = &persisted {
                client = client.persist_cookies(path.clone());
            }
            let identities = match client.identities().await {
                Ok(identities) => identities,
                Err(error) if index == 0 => {
                    return Err(error).context("reading YouTube Music channels");
                }
                Err(_) => break,
            };
            if !collect_channels(index, identities, &mut found, &mut seen) {
                break;
            }
        }
        if found.is_empty() {
            bail!("Google did not return any YouTube Music channel for those cookies");
        }
        Ok(found)
    })
}

/// How often a signed-in session asks Google for fresh cookies, matching Sonora's cadence
/// (and an open YouTube tab).
const ROTATION: std::time::Duration = std::time::Duration::from_secs(10 * 60);
/// How often the rotation loop checks the wall clock (`SystemTime`). A machine that slept past
/// a rotation catches up within this, since monotonic timers pause while the OS is suspended.
const ROTATION_CHECK: std::time::Duration = std::time::Duration::from_secs(60);
/// Minimum interval between silent headless WebView2 refreshes so concurrent 401s or a
/// permanently revoked session never hammer WebView2.
const WEBVIEW_REFRESH_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(60);

/// Hook that harvests fresh YouTube Music cookies when `RotateCookies` fails or Google
/// returns `401 Unauthorized`. On Windows this runs a silent 1x1 WebView2 against the saved
/// profile; tests inject a deterministic mock.
pub trait CookieRefresher: Send + Sync {
    fn refresh(&self) -> Result<String>;
}

struct WebViewRefresher;

impl CookieRefresher for WebViewRefresher {
    fn refresh(&self) -> Result<String> {
        crate::youtube_webview::silent_refresh()
    }
}

/// True when an InnerTube error indicates expired or rejected authentication cookies.
pub(crate) fn is_auth_error(error: &anyhow::Error) -> bool {
    let msg = format!("{error:#}");
    msg.contains("401 Unauthorized")
        || msg.contains("(401")
        || msg.contains("UNAUTHENTICATED")
        || msg.contains("missing required authentication credential")
        || msg.contains("session expired")
        || msg.contains("no active account")
}

struct RefreshState {
    last_rotated: Option<std::time::SystemTime>,
    last_webview_attempt: Option<std::time::Instant>,
}

struct RefreshContext {
    config: SourceConfig,
    session: StoredSession,
    refresher: Arc<dyn CookieRefresher>,
    state: tokio::sync::Mutex<RefreshState>,
}

pub struct YouTubeProvider {
    id: SourceId,
    name: String,
    pub(crate) api: Arc<YtMusic>,
    refresh: Arc<RefreshContext>,
    runtime: tokio::runtime::Runtime,
    http: ureq::Agent,
    /// Maps an album's `browse_id` (`MPREb_...`) to its audio `playlist_id` (`OLAK5uy_...`),
    /// which YouTube Music's `like/like` and `like/removelike` endpoints require.
    album_playlists: std::sync::Mutex<std::collections::HashMap<String, String>>,
    /// `browse_id`s known to be in the user's saved YouTube Music library.
    saved_albums: std::sync::Mutex<std::collections::HashSet<String>>,
}

/// Where a YouTube Music source's rotated cookies are persisted.
fn cookie_path(id: &SourceId) -> std::path::PathBuf {
    crate::config::dir().join(format!("{id}.ytmusic.cookies.json"))
}

fn cookie_seed_path(id: &SourceId) -> std::path::PathBuf {
    crate::config::dir().join(format!("{id}.ytmusic.cookies.seed"))
}

/// When the persisted cookie store was last written, which is when Google last rotated the
/// session. `None` when no store exists yet (after a fresh sign-in or on an older install).
fn rotated_at(path: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
}

fn is_fresh(at: Option<std::time::SystemTime>) -> bool {
    at.is_some_and(|at| at.elapsed().is_ok_and(|elapsed| elapsed < ROTATION))
}

/// Runs the silent WebView2 cookie refresher (honoring the cooldown) and reloads the fresh
/// cookies into `api`, the persisted seed file, and the OS keyring.
async fn try_webview_refresh(api: &YtMusic, ctx: &RefreshContext, force: bool) -> bool {
    let mut state = ctx.state.lock().await;
    if !force && is_fresh(state.last_rotated) {
        return true;
    }
    if state
        .last_webview_attempt
        .is_some_and(|t| t.elapsed() < WEBVIEW_REFRESH_COOLDOWN)
    {
        return false;
    }
    state.last_webview_attempt = Some(std::time::Instant::now());
    let refresher = Arc::clone(&ctx.refresher);
    let refreshed = tokio::task::spawn_blocking(move || refresher.refresh()).await;
    let fresh_cookies = match refreshed {
        Ok(Ok(cookies)) => match validate_cookies(&cookies) {
            Ok(valid) => valid,
            Err(e) => {
                eprintln!("ytmusic: silent WebView refresh returned invalid cookies: {e:#}");
                return false;
            }
        },
        Ok(Err(e)) => {
            eprintln!("ytmusic: silent WebView refresh failed: {e:#}");
            return false;
        }
        Err(e) => {
            eprintln!("ytmusic: silent WebView refresh task failed: {e:#}");
            return false;
        }
    };
    if let Err(e) = api.reload_cookies(&fresh_cookies) {
        eprintln!("ytmusic: failed to reload refreshed cookies: {e:#}");
        return false;
    }
    let fp = seed_fingerprint(&fresh_cookies);
    let _ = crate::config::replace(&cookie_seed_path(&ctx.config.id), fp.as_bytes());
    let mut updated = ctx.session.clone();
    updated.cookies = fresh_cookies;
    if let Ok(encoded) = updated.encode() {
        let _ = ctx.config.set_secret(&encoded);
    }
    state.last_rotated = Some(std::time::SystemTime::now());
    true
}

/// Rotates the session cookies if at least [`ROTATION`] of wall-clock time has elapsed since
/// the last rotation. When HTTP `RotateCookies` fails (e.g. Google requires browser-level
/// `*PSIDTS` / DBSC rotation), falls back to the silent WebView2 refresher instead of
/// silently marking the session fresh.
async fn ensure_fresh(api: &YtMusic, ctx: &RefreshContext) {
    let needs_webview = {
        let mut state = ctx.state.lock().await;
        if is_fresh(state.last_rotated) {
            return;
        }
        match api.rotate_cookies().await {
            Ok(()) => {
                state.last_rotated = Some(std::time::SystemTime::now());
                false
            }
            Err(error) => {
                let msg = format!("{error:#}");
                if msg.contains("429") {
                    state.last_rotated = Some(std::time::SystemTime::now());
                    false
                } else {
                    eprintln!("ytmusic: cookie rotation failed ({msg}); trying silent WebView refresh");
                    true
                }
            }
        }
    };
    if needs_webview {
        try_webview_refresh(api, ctx, true).await;
    }
}

/// Rotates the session cookies every [`ROTATION`] of wall-clock time for as long as the
/// client lives, matching Sonora's `keep_fresh`. Polling `SystemTime` every [`ROTATION_CHECK`]
/// ensures a machine waking from sleep catches up within a minute.
fn keep_fresh(api: std::sync::Weak<YtMusic>, refresh: Arc<RefreshContext>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(ROTATION_CHECK).await;
            let Some(api) = api.upgrade() else {
                return;
            };
            ensure_fresh(&api, &refresh).await;
        }
    });
}

/// Removes persisted rotated cookies for a removed or re-signed-in YouTube Music source.
pub fn forget(id: &SourceId) {
    std::fs::remove_file(cookie_path(id)).ok();
    std::fs::remove_file(cookie_seed_path(id)).ok();
}

fn seed_fingerprint(cookies: &str) -> String {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    cookies.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

impl YouTubeProvider {
    /// Builds a provider for an existing/restored YouTube Music session. If the persisted
    /// cookie jar is older than 10 minutes (or missing), the first API call rotates cookies
    /// before sending any InnerTube request.
    pub fn new(config: &SourceConfig, secret: &str) -> Result<Self> {
        Self::build(config, secret, false)
    }

    /// Builds a provider for a brand-new WebView sign-in. Clears any leftover cookie jar from
    /// an earlier login and starts the 10-minute wall-clock rotation cadence from now, matching
    /// Sonora's `connect()`.
    pub fn new_signed_in(config: &SourceConfig, secret: &str) -> Result<Self> {
        Self::build(config, secret, true)
    }

    fn build(config: &SourceConfig, secret: &str, fresh_sign_in: bool) -> Result<Self> {
        Self::build_with_refresher(config, secret, fresh_sign_in, Arc::new(WebViewRefresher))
    }

    fn build_with_refresher(
        config: &SourceConfig,
        secret: &str,
        fresh_sign_in: bool,
        refresher: Arc<dyn CookieRefresher>,
    ) -> Result<Self> {
        let session = StoredSession::parse(secret).context("reading YouTube Music cookies")?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .context("starting YouTube Music network runtime")?;
        // If this is a brand-new sign-in or the keyring cookies changed, clear any old
        // persisted jar so `persist_cookies` seeds from the fresh session.
        let path = cookie_path(&config.id);
        let seed_file = cookie_seed_path(&config.id);
        let fp = seed_fingerprint(&session.cookies);
        if fresh_sign_in || std::fs::read_to_string(&seed_file).ok().as_deref() != Some(fp.as_str())
        {
            std::fs::remove_file(&path).ok();
            let _ = crate::config::replace(&seed_file, fp.as_bytes());
        }
        let initial_rotated = if fresh_sign_in {
            Some(std::time::SystemTime::now())
        } else {
            rotated_at(&path)
        };
        let mut api = YtMusic::with_cookies(session.cookies.clone())
            .as_user(session.authuser)
            .persist_cookies(path);
        if let Some(page_id) = &session.page_id {
            api = api.as_page(page_id);
        }
        let api = Arc::new(api);
        let refresh = Arc::new(RefreshContext {
            config: config.clone(),
            session,
            refresher,
            state: tokio::sync::Mutex::new(RefreshState {
                last_rotated: initial_rotated,
                last_webview_attempt: None,
            }),
        });
        {
            let _guard = runtime.enter();
            keep_fresh(Arc::downgrade(&api), Arc::clone(&refresh));
        }
        Ok(Self {
            id: config.id.clone(),
            name: config.name(),
            api,
            refresh,
            runtime,
            http: ureq::Agent::new_with_defaults(),
            album_playlists: std::sync::Mutex::new(std::collections::HashMap::new()),
            saved_albums: std::sync::Mutex::new(std::collections::HashSet::new()),
        })
    }

    fn block<T>(&self, future: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        self.runtime.block_on(async {
            ensure_fresh(&self.api, &self.refresh).await;
            future.await
        })
    }

    /// Runs an InnerTube operation and, if Google rejects the request with `401 Unauthorized`,
    /// triggers the silent WebView2 cookie refresher once and retries transparently.
    fn block_retry<T, F, Fut>(&self, make: F) -> Result<T>
    where
        F: Fn(Arc<YtMusic>) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        self.runtime.block_on(async {
            ensure_fresh(&self.api, &self.refresh).await;
            match make(Arc::clone(&self.api)).await {
                Ok(value) => Ok(value),
                Err(error) if is_auth_error(&error) => {
                    if try_webview_refresh(&self.api, &self.refresh, true).await {
                        make(Arc::clone(&self.api)).await
                    } else {
                        Err(error)
                    }
                }
                Err(error) => Err(error),
            }
        })
    }

    fn yt_track(&self, track: YtTrack) -> Track {
        map_track(&self.id, track)
    }

    fn yt_album(&self, album: YtAlbum) -> Album {
        if let Some(pid) = &album.playlist_id {
            if let Ok(mut map) = self.album_playlists.lock() {
                map.insert(album.browse_id.clone(), pid.clone());
            }
        }
        let mut mapped = map_album(&self.id, album);
        if let Ok(saved) = self.saved_albums.lock() {
            mapped.starred = saved.contains(&mapped.id.id).then(|| "saved".into());
        }
        mapped
    }

    fn playlist_model(&self, playlist: ytmusic::Playlist) -> Playlist {
        map_playlist(&self.id, playlist)
    }
}

impl Provider for YouTubeProvider {
    fn id(&self) -> &SourceId {
        &self.id
    }
    fn kind(&self) -> SourceKind {
        SourceKind::YouTube
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn shape(&self) -> LibraryShape {
        LibraryShape::Saved
    }

    fn ping(&self) -> Result<()> {
        let profile = self
            .block_retry(|api| async move { api.profile().await })
            .context("checking YouTube Music sign-in")?;
        if !profile.name.trim().is_empty() {
            Ok(())
        } else {
            bail!("Google returned an empty YouTube Music profile")
        }
    }

    fn albums(&self, which: AlbumList) -> Result<Vec<Album>> {
        let raw = self.block_retry(|api| async move { api.library_albums().await })?;
        if let Ok(mut saved) = self.saved_albums.lock() {
            saved.clear();
            saved.extend(raw.iter().map(|album| album.browse_id.clone()));
        }
        let mut albums: Vec<_> = raw.into_iter().map(|album| self.yt_album(album)).collect();
        if which == AlbumList::Random {
            fastrand::shuffle(&mut albums);
        }
        Ok(albums)
    }

    fn album(&self, id: &AlbumId) -> Result<(Album, Vec<Track>)> {
        let album_id = id.id.clone();
        let detail = self.block_retry(move |api| {
            let album_id = album_id.clone();
            async move { api.album(&album_id).await }
        })?;
        Ok((
            self.yt_album(detail.album),
            detail
                .tracks
                .into_iter()
                .map(|track| self.yt_track(track))
                .collect(),
        ))
    }

    fn artists(&self) -> Result<Vec<Artist>> {
        // YouTube Music's library client does not expose subscriptions as a list yet.
        // Artists represented by the saved albums still provide useful artist browsing.
        let albums = self.albums(AlbumList::All)?;
        let mut artists = std::collections::BTreeMap::new();
        for album in albums {
            let key = album.artist.to_lowercase();
            artists
                .entry(key)
                .or_insert_with(|| Artist {
                    id: ArtistId::new(self.id.clone(), album.artist.clone()),
                    name: album.artist.clone(),
                    album_count: 0,
                    cover: album.cover.clone(),
                })
                .album_count += 1;
        }
        Ok(artists.into_values().collect())
    }

    fn artist_albums(&self, id: &ArtistId) -> Result<Vec<Album>> {
        // The library's artists are known by name only, a search's by their channel.
        let channel = if id.id.starts_with("UC") {
            id.id.clone()
        } else {
            let query = id.id.clone();
            let found = self.block_retry(move |api| {
                let query = query.clone();
                async move { api.search_artists_with(&query, false).await }
            })?;
            found.into_iter().next().context("YouTube Music has no page for this artist")?.browse_id
        };
        // The artist's page stops at ten albums and ten singles; the discography has the rest.
        let ch_disc = channel.clone();
        let mut releases = self
            .block_retry(move |api| {
                let ch = ch_disc.clone();
                async move { api.discography(&ch).await }
            })
            .unwrap_or_default();
        if releases.is_empty() {
            let ch_page = channel.clone();
            let page = self.block_retry(move |api| {
                let ch = ch_page.clone();
                async move { api.artist(&ch).await }
            })?;
            releases = page.albums.into_iter().chain(page.singles).collect();
        }
        Ok(releases
            .into_iter()
            .map(|album| self.yt_album(album))
            .collect())
    }

    fn genres(&self) -> Result<Vec<Genre>> {
        Ok(Vec::new())
    }

    fn search(&self, query: &str) -> Result<SearchResults> {
        let q = query.to_owned();
        let (artists, tracks, albums, videos) = self.block_retry(move |api| {
            let q = q.clone();
            async move {
                let video_fut = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    api.search_videos_with(&q, false),
                );
                let (core, videos) = tokio::join!(
                    async {
                        tokio::try_join!(
                            api.search_artists_with(&q, false),
                            api.search_songs_with(&q, false),
                            api.search_albums_with(&q, false)
                        )
                    },
                    video_fut
                );
                let (artists, tracks, albums) = core?;
                let videos = videos.ok().and_then(Result::ok).unwrap_or_default();
                Ok((artists, tracks, albums, videos))
            }
        })?;
        let song_ids: std::collections::HashSet<&str> = tracks
            .iter()
            .filter_map(|t| t.video_id.as_deref())
            .collect();
        let videos = videos
            .into_iter()
            .filter(|v| {
                v.video_id
                    .as_deref()
                    .is_some_and(|id| !song_ids.contains(id))
            })
            .map(|video| self.yt_track(video))
            .collect();
        Ok(SearchResults {
            artists: artists
                .into_iter()
                .map(|artist| Artist {
                    id: ArtistId::new(self.id.clone(), artist.browse_id),
                    name: artist.name,
                    album_count: 0,
                    cover: ytmusic::best_thumbnail(&artist.thumbnails)
                        .map(|thumbnail| CoverKey::new(self.id.clone(), thumbnail.url.clone())),
                })
                .collect(),
            albums: albums
                .into_iter()
                .map(|album| self.yt_album(album))
                .collect(),
            tracks: tracks
                .into_iter()
                .map(|track| self.yt_track(track))
                .collect(),
            videos,
        })
    }

    fn starred(&self) -> Result<SearchResults> {
        let tracks = self
            .block_retry(|api| async move { api.liked_songs().await })?
            .into_iter()
            .map(|track| self.yt_track(track))
            .collect();
        Ok(SearchResults {
            artists: Vec::new(),
            albums: Vec::new(),
            tracks,
            videos: Vec::new(),
        })
    }

    fn set_rating(&self, _album: &AlbumId, _rating: u8) -> Result<()> {
        bail!("YouTube Music does not support album ratings")
    }

    fn set_starred(&self, item: ItemRef<'_>, on: bool) -> Result<()> {
        match item {
            ItemRef::Track(id) => {
                let tid = id.id.clone();
                self.block_retry(move |api| {
                    let tid = tid.clone();
                    async move { api.rate_track(&tid, on).await }
                })
            }
            ItemRef::Album(id) => {
                let browse_id = id.id.clone();
                let playlist_id = if let Some(direct) = direct_playlist_id(&browse_id) {
                    direct.to_owned()
                } else if let Some(cached) = self
                    .album_playlists
                    .lock()
                    .ok()
                    .and_then(|map| map.get(&browse_id).cloned())
                {
                    cached
                } else {
                    let bid = browse_id.clone();
                    let detail = self.block_retry(move |api| {
                        let bid = bid.clone();
                        async move { api.album(&bid).await }
                    })?;
                    let pid = detail
                        .album
                        .playlist_id
                        .context("YouTube Music album has no playlist ID to save")?;
                    if let Ok(mut map) = self.album_playlists.lock() {
                        map.insert(browse_id.clone(), pid.clone());
                    }
                    pid
                };
                self.block_retry(move |api| {
                    let pid = playlist_id.clone();
                    async move { api.rate_playlist(&pid, on).await }
                })?;
                if let Ok(mut saved) = self.saved_albums.lock() {
                    if on {
                        saved.insert(browse_id);
                    } else {
                        saved.remove(&browse_id);
                    }
                }
                Ok(())
            }
        }
    }

    fn scrobble(&self, _track: &TrackId, _submission: bool) -> Result<()> {
        Ok(())
    }

    fn cover(&self, cover: &CoverKey, _size: u32) -> Result<Vec<u8>> {
        let response = self
            .http
            .get(&cover.id)
            .call()
            .context("fetching YouTube Music artwork")?;
        Ok(response
            .into_body()
            .with_config()
            .limit(64 << 20)
            .read_to_vec()?)
    }

    fn public_cover(&self, cover: Option<&CoverKey>, _album: &AlbumId) -> Option<String> {
        cover.map(|cover| cover.id.clone())
    }

    fn audio(&self, track: &Track) -> Result<AudioStream> {
        let video_id = track
            .location
            .as_deref()
            .context("YouTube track has no video id")?
            .to_owned();
        let (format, stream) = self
            .block(self.api.clone().open_audio(&video_id))
            .with_context(|| format!("opening YouTube Music stream for {}", track.title))?;
        let length = format.content_length;
        eprintln!(
            "YouTube audio: itag={} mime={:?} codec={:?} bytes={length:?}",
            format.itag, format.mime, format.codec
        );
        let format = audio_format(&format.mime, &format.codec);
        let locator = stream.locator();
        // The player marks the actual stream URL when it selects live audio.
        // Some ordinary Home cards have a missing duration too.
        let live = locator.request().0.split_once('?').is_some_and(|(_, query)| {
            query.split('&').any(|value| value == "live=1")
        }) || (length.is_none()
            && self.block(self.api.player_response(&video_id, ytmusic::Client::Music))
                .is_ok_and(|metadata| metadata["videoDetails"]["isLive"].as_bool() == Some(true)));
        if live {
            return Ok(AudioStream {
                length: None,
                format,
                body: Box::new(LiveSegments {
                    http: self.http.clone(),
                    runtime: self.runtime.handle().clone(),
                    locator,
                    next: None,
                    current: Cursor::new(Vec::new()),
                }),
                reopen: None,
                live: true,
            });
        }
        let runtime = self.runtime.handle().clone();
        let http = self.http.clone();
        let reopen: crate::provider::Reopen = Arc::new(move |offset| {
            let total = length.context("missing YouTube audio length")?;
            anyhow::ensure!(offset < total, "YouTube seek past end");
            let end = offset.saturating_add(ytmusic::stream::CHUNK - 1).min(total - 1);
            let request = || {
                let (url, headers) = locator.request();
                let mut request = http.get(&url)
                    .header("Range", format!("bytes={offset}-{end}"));
                for (name, value) in headers {
                    request = request.header(name, value);
                }
                request.config().timeout_global(Some(std::time::Duration::from_secs(30))).build().call()
            };
            // Never include signed URLs or raw transport errors in playback diagnostics.
            let response = match request() {
                Err(ureq::Error::StatusCode(401 | 403 | 410)) => {
                    runtime.block_on(locator.renew())
                        .map_err(|_| anyhow::anyhow!("YouTube stream renewal failed"))?;
                    request()
                }
                result => result,
            }.map_err(|error| match error {
                ureq::Error::StatusCode(code) => anyhow::anyhow!("YouTube range HTTP {code}"),
                _ => anyhow::anyhow!("YouTube range request failed"),
            })?;
            let range = response.headers().get("Content-Range").and_then(|h| h.to_str().ok());
            check_range(response.status().as_u16(), range, offset, end, total)?;
            // Reader reopens at the next byte when this bounded span runs out.
            Ok(Box::new(response.into_body().into_reader().take(end - offset + 1)))
        });
        let reader = YtReader {
            runtime: self.runtime.handle().clone(),
            stream,
            current: Cursor::new(Vec::new()),
            received: 0,
            ended: false,
        };
        Ok(AudioStream {
            length,
            format,
            body: Box::new(reader),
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

    fn has_moods(&self) -> bool {
        true
    }

    fn has_home(&self) -> bool {
        true
    }

    fn home(&self, sink: &mut dyn FnMut(HomeFeed)) -> Result<()> {
        let source_id = self.id.clone();
        self.runtime.block_on(async {
            ensure_fresh(&self.api, &self.refresh).await;
            match crate::youtube_home::home(&self.api, &source_id, sink).await {
                Ok(()) => Ok(()),
                Err(error) if is_auth_error(&error) => {
                    if try_webview_refresh(&self.api, &self.refresh, true).await {
                        crate::youtube_home::home(&self.api, &source_id, sink).await
                    } else {
                        Err(error)
                    }
                }
                Err(error) => Err(error),
            }
        })
    }

    fn moods(&self) -> Result<Vec<Genre>> {
        let source_id = self.id.clone();
        self.block_retry(move |api| {
            let source_id = source_id.clone();
            async move { crate::youtube_home::moods(&api, &source_id).await }
        })
    }

    fn mood(&self, id: &GenreId) -> Result<Vec<Shelf>> {
        let source_id = self.id.clone();
        let mood_id = id.as_str().to_owned();
        self.block_retry(move |api| {
            let source_id = source_id.clone();
            let mood_id = mood_id.clone();
            async move { crate::youtube_home::mood(&api, &source_id, &mood_id).await }
        })
    }

    fn has_radio(&self) -> bool {
        true
    }

    fn radio(&self, seed: &RadioSeed, from: Option<&str>) -> Result<(Vec<Track>, Option<String>)> {
        use crate::youtube_home::{album_seed, collection, station};
        self.block(async {
            match seed {
                RadioSeed::Track(id) => station(&self.api, &self.id, id.as_str(), from).await,
                RadioSeed::Album(id) => {
                    let seed = album_seed(&self.api, id.as_str()).await?;
                    collection(&self.api, &self.id, &seed, from).await
                }
                RadioSeed::Playlist(id) => {
                    let list = id.as_str().strip_prefix("VL").unwrap_or(id.as_str());
                    collection(&self.api, &self.id, &format!("RDAMPL{list}"), from).await
                }
            }
        })
    }

    fn playlists(&self) -> Result<Vec<Playlist>> {
        Ok(self
            .block_retry(|api| async move { api.library_playlists().await })?
            .into_iter()
            .map(|playlist| self.playlist_model(playlist))
            .collect())
    }

    fn playlist(&self, id: &PlaylistId) -> Result<(Playlist, Vec<Track>)> {
        let playlist_id = id.id.clone();
        let detail = self.block_retry(move |api| {
            let playlist_id = playlist_id.clone();
            async move { api.playlist(&playlist_id).await }
        })?;
        let playlist = self.playlist_model(detail.playlist);
        let tracks = detail
            .tracks
            .into_iter()
            .map(|track| self.yt_track(track))
            .collect();
        Ok((playlist, tracks))
    }

    fn create_playlist(&self, name: &str, songs: &[TrackId]) -> Result<PlaylistId> {
        let id = self.block(self.api.create_playlist(name))?;
        for song in songs {
            self.block(self.api.add_playlist_track(&id, &song.id))?;
        }
        Ok(PlaylistId::new(self.id.clone(), id))
    }

    fn remove_playlist_entry(&self, id: &PlaylistId, row: &crate::provider::PlaylistRemoval) -> Result<()> {
        let video = row.tracks.get(row.index).context("missing playlist row")?;
        let entry = row.entry.as_deref().filter(|id| !id.is_empty())
            .context("YouTube did not supply a playlist entry ID. Reopen the playlist.")?;
        anyhow::ensure!(!video.id.is_empty() && id.source() == &self.id && video.source() == &self.id,
            "Invalid playlist entry");
        self.block(self.api.remove_playlist_track(&id.id, &video.id, entry))?;
        Ok(())
    }

    fn update_playlist(
        &self,
        id: &PlaylistId,
        name: Option<&str>,
        add: &[TrackId],
    ) -> Result<()> {
        if let Some(name) = name {
            self.block(self.api.rename_playlist(&id.id, name))?;
        }
        for song in add {
            self.block(self.api.add_playlist_track(&id.id, &song.id))?;
        }
        Ok(())
    }

    fn delete_playlist(&self, id: &PlaylistId) -> Result<()> {
        self.block(self.api.delete_playlist(&id.id))
    }

    fn before_removal(&self) {
        forget(&self.id);
    }

    fn rates_albums(&self) -> bool {
        false
    }
}

/// The live CDN returns one short audio fragment per request. Its sequence number,
/// rather than a byte offset into that fragment, identifies the next audio.
struct LiveSegments {
    http: ureq::Agent,
    runtime: tokio::runtime::Handle,
    locator: ytmusic::Locator,
    next: Option<u64>,
    current: Cursor<Vec<u8>>,
}

impl LiveSegments {
    fn fragment(&mut self) -> io::Result<()> {
        use std::time::Duration;

        let mut renewed = false;
        for _attempt in 0..4 {
            let (mut url, headers) = self.locator.request();
            if let Some(sequence) = self.next {
                use std::fmt::Write;
                let _ = write!(url, "&sq={sequence}");
            }
            let mut request = self.http.get(&url);
            for (name, value) in headers {
                request = request.header(name, value);
            }
            let mut response = match request.config()
                .timeout_global(Some(Duration::from_secs(8))).build().call()
            {
                Ok(response) => response,
                Err(ureq::Error::StatusCode(401 | 403 | 410)) if !renewed => {
                    renewed = true;
                    if self.runtime.block_on(self.locator.renew()).is_err() {
                        break;
                    }
                    continue;
                }
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
            };
            let sequence: u64 = response.headers().get("x-sequence-num")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| io::Error::other("YouTube live segment has no sequence number"))?;
            if self.next.is_some_and(|next| next != sequence) {
                return Err(io::Error::other("YouTube returned a different live segment"));
            }
            let mut bytes = Vec::new();
            response.body_mut().as_reader().take(2 * 1024 * 1024 + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| io::Error::other("Could not read YouTube live segment"))?;
            if bytes.is_empty() || bytes.len() > 2 * 1024 * 1024 {
                return Err(io::Error::other("Invalid YouTube live segment size"));
            }
            if self.next.is_some() && bytes.get(4..8) == Some(b"ftyp") {
                let offset = fragment_offset(&bytes)?;
                bytes.drain(..offset);
            }
            self.next = sequence.checked_add(1);
            self.current = Cursor::new(bytes);
            return Ok(());
        }
        Err(io::Error::other("YouTube live stream stopped delivering audio"))
    }
}

fn fragment_offset(mut bytes: &[u8]) -> io::Result<usize> {
    let total = bytes.len();
    while let Some(header) = bytes.get(..8) {
        if &header[4..8] == b"moof" {
            return Ok(total - bytes.len());
        }
        let size = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        if size < 8 || size > bytes.len() {
            break;
        }
        bytes = &bytes[size..];
    }
    Err(io::Error::other("YouTube live segment has no MP4 fragment"))
}

impl Read for LiveSegments {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let read = self.current.read(output)?;
        if read > 0 || output.is_empty() {
            return Ok(read);
        }
        self.fragment()?;
        self.current.read(output)
    }
}

fn check_range(status: u16, range: Option<&str>, start: u64, end: u64, total: u64) -> Result<()> {
    anyhow::ensure!(status == 206, "YouTube range returned HTTP {status}, expected 206");
    let expected = format!("bytes {start}-{end}/{total}");
    anyhow::ensure!(
        range.is_some_and(|r| r.eq_ignore_ascii_case(&expected)),
        "YouTube Content-Range mismatch, expected {expected}"
    );
    Ok(())
}

struct YtReader {
    runtime: tokio::runtime::Handle,
    stream: ytmusic::AudioStream,
    current: Cursor<Vec<u8>>,
    received: u64,
    ended: bool,
}

impl Read for YtReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        loop {
            let count = self.current.read(output)?;
            if count > 0 {
                return Ok(count);
            }
            if self.ended {
                return Ok(0);
            }
            match self
                .runtime
                .block_on(self.stream.chunk())
                .map_err(|_| {
                    eprintln!("YouTube audio: chunk failed after {} bytes", self.received);
                    io::Error::other("YouTube audio download failed")
                })?
            {
                Some(bytes) => {
                    if self.received == 0 {
                        eprintln!("YouTube audio: first chunk {} bytes", bytes.len());
                    }
                    self.received += bytes.len() as u64;
                    self.current = Cursor::new(bytes.to_vec());
                }
                None => self.ended = true,
            }
        }
    }
}

pub(crate) fn cover(source: &SourceId, url: Option<&str>) -> Option<CoverKey> {
    url.map(|url| CoverKey::new(source.clone(), url.to_owned()))
}

pub(crate) fn map_playlist(source: &SourceId, playlist: ytmusic::Playlist) -> Playlist {
    Playlist {
        id: PlaylistId::new(source.clone(), playlist.id),
        name: playlist.title,
        song_count: playlist.track_count.unwrap_or_default(),
        duration: 0,
        cover: cover(
            source,
            playlist
                .thumbnails
                .last()
                .map(|thumbnail| thumbnail.url.as_str()),
        ),
        editable: playlist.owned,
    }
}

/// One without an artist page is opened by name, as the library's artists are.
fn credits(source: &SourceId, artists: &[ytmusic::ArtistRef]) -> Vec<Credit> {
    artists
        .iter()
        .map(|artist| {
            let channel = artist.id.clone().filter(|_| !artist.channel);
            Credit { id: ArtistId::new(source.clone(), channel.unwrap_or_else(|| artist.name.clone())), name: artist.name.clone() }
        })
        .collect()
}

/// Returns the stripped playlist ID when `id` is already a YouTube Music playlist ID
/// (`OLAK5uy_...`, `PL...`, `VL...`) rather than an album browse ID (`MPREb_...`).
fn direct_playlist_id(id: &str) -> Option<&str> {
    let stripped = id.strip_prefix("VL").unwrap_or(id);
    if stripped.starts_with("OLAK") || stripped.starts_with("PL") {
        Some(stripped)
    } else {
        None
    }
}

pub(crate) fn map_album(source: &SourceId, album: YtAlbum) -> Album {
    Album {
        credits: credits(source, &album.artists),
        id: AlbumId::new(source.clone(), album.browse_id),
        name: album.title,
        artist: album
            .artists
            .iter()
            .map(|artist| artist.name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        year: album.year,
        song_count: album.track_count.unwrap_or_default(),
        cover: cover(
            source,
            album
                .thumbnails
                .last()
                .map(|thumbnail| thumbnail.url.as_str()),
        ),
        ..Album::default()
    }
}

pub(crate) fn map_track(source: &SourceId, track: YtTrack) -> Track {
    let video_id = track.video_id.unwrap_or_default();
    let album_id = track
        .album
        .as_ref()
        .and_then(|album| album.id.clone())
        .unwrap_or_default();
    Track {
        credits: credits(source, &track.artists),
        id: TrackId::new(source.clone(), video_id.clone()),
        title: track.title,
        artist: track
            .artists
            .iter()
            .map(|artist| artist.name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        album: track
            .album
            .as_ref()
            .map_or_else(String::new, |album| album.name.clone()),
        duration: track
            .duration
            .map_or(0, |duration| duration.as_secs() as u32),
        cover: cover(
            source,
            track
                .thumbnails
                .last()
                .map(|thumbnail| thumbnail.url.as_str()),
        ),
        album_id: AlbumId::new(source.clone(), album_id),
        starred: track
            .liked
            .filter(|liked| *liked)
            .map(|_| "liked".to_owned()),
        // Stored here so playback and playlist mutation retain YouTube's opaque video id.
        location: Some(video_id),
        playlist_entry: track.set_video_id,
        format: Some("webm".to_owned()),
        ..Track::default()
    }
}

fn audio_format(mime: &str, codec: &str) -> String {
    let value = format!("{mime} {codec}").to_lowercase();
    if value.contains("opus") {
        "webm".into()
    } else if value.contains("mp4") || value.contains("aac") || value.contains("mp4a") {
        "mp4".into()
    } else {
        "webm".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays `seconds` of a stream, which has to be sound and not silence.
    fn listen(decoder: &mut crate::stream::Track, seconds: usize) {
        use rodio::Source;
        let samples = seconds * decoder.sample_rate().get() as usize * decoder.channels().get() as usize;
        let heard: Vec<f32> = decoder.by_ref().take(samples).collect();
        assert_eq!(heard.len(), samples, "the stream ended early");
        assert!(heard.iter().any(|sample| sample.abs() > 0.01), "only silence");
    }

    /// One of the round-the-clock stations of 39ch, Hatsune Miku's channel, from a search
    /// for what's on air.
    fn station(source: &SourceId) -> Result<Track> {
        let page = ureq::get("https://www.youtube.com/results?search_query=39ch+station+miku&sp=EgJAAQ%253D%253D")
            .header("Cookie", "SOCS=CAI").call()?.into_body().read_to_string()?;
        let id = page.split_once(r#""content":"39ch |"#)
            .and_then(|(_, card)| card.split_once(r#""contentId":""#))
            .and_then(|(_, id)| id.get(..11)).context("no 39ch station is on air")?;
        Ok(Track { id: TrackId::new(source.clone(), id), location: Some(id.into()), ..Track::default() })
    }

    /// Signed out: a search, a song played and seeked, the stream url QuickJS has to
    /// decipher, and a 39ch station over several of its segments.
    #[test]
    #[ignore = "plays from YouTube Music over the network"]
    fn live_youtube_playback() -> Result<()> {
        let config = SourceConfig::new(SourceKind::YouTube, SERVER, "guest", false);
        let mut provider = YouTubeProvider::new(&config, "SAPISID=guest")?;
        provider.api = Arc::new(YtMusic::anonymous());
        let song = provider.search("Hatsune Miku Senbonzakura")?.tracks.into_iter().next().context("no songs")?;
        let mut playing = crate::stream::open(&provider, &song)?;
        listen(&mut playing, 5);
        rodio::Source::try_seek(&mut playing, std::time::Duration::from_secs(90)).unwrap();
        listen(&mut playing, 5);

        let id = song.location.as_deref().unwrap();
        let (format, stream) = provider.block(provider.api.open_audio_via(id, ytmusic::Client::TvSamsung))?;
        let runtime = provider.runtime.handle().clone();
        listen(&mut crate::stream::decoder(AudioStream {
            length: format.content_length,
            format: audio_format(&format.mime, &format.codec),
            body: Box::new(YtReader { runtime, stream, current: Cursor::default(), received: 0, ended: false }),
            reopen: None,
            live: false,
        })?, 5);

        let mut live = crate::stream::open_for_playback(&provider, &station(&provider.id)?)?;
        assert!(live.live.is_some(), "a station plays as a broadcast");
        listen(&mut live.decoder, 25);
        Ok(())
    }

    /// Signed in, where every song first asks for a Premium stream. Only reads the account.
    #[test]
    #[ignore = "requires a signed-in YouTube Music account"]
    fn live_youtube_home() -> Result<()> {
        let sources = crate::config::SourcesConfig::load().context("no sources")?;
        let config = sources.sources.iter().find(|s| s.kind == SourceKind::YouTube).context("no YouTube source")?;
        let provider = YouTubeProvider::new(config, &config.secret()?)?;
        let mut feed = HomeFeed::default();
        provider.home(&mut |update| feed = update)?;
        let songs: Vec<&Track> = feed.shelves.iter().flat_map(|shelf| &shelf.items).chain(&feed.listen_again)
            .filter_map(|item| match item { crate::provider::ShelfItem::Track(track) => Some(track), _ => None })
            .chain(&feed.quick_picks).collect();
        let recommended = songs.iter().find(|track| track.title.contains("39ch"));
        eprintln!("home: {} shelves, {} songs, 39ch among them: {}", feed.shelves.len(), songs.len(), recommended.is_some());
        listen(&mut crate::stream::open(&provider, songs.first().context("no songs at home")?)?, 5);
        let live = recommended.map_or_else(|| station(&provider.id), |track| Ok((*track).clone()))?;
        let mut live = crate::stream::open_for_playback(&provider, &live)?;
        assert!(live.live.is_some(), "a station plays as a broadcast");
        listen(&mut live.decoder, 15);
        Ok(())
    }

    #[test]
    fn range_must_cover_the_requested_bytes_of_the_same_file() {
        let check = |status, range| check_range(status, range, 10, 19, 30);
        assert!(check(206, Some("bytes 10-19/30")).is_ok());
        assert!(check(200, Some("bytes 10-19/30")).is_err());
        assert!(check(206, None).is_err());
        assert!(check(206, Some("bytes 0-19/30")).is_err());
        assert!(check(206, Some("bytes 10-18/30")).is_err());
        assert!(check(206, Some("bytes 10-19/31")).is_err());
    }

    #[test]
    fn stored_session_accepts_legacy_cookies_and_json_round_trip() {
        let legacy = StoredSession::parse("VISITOR=abc; SAPISID=xyz").unwrap();
        assert_eq!(legacy.cookies, "VISITOR=abc; SAPISID=xyz");
        assert_eq!(legacy.authuser, 0);
        assert_eq!(legacy.page_id, None);
        assert!(legacy.channels.is_empty());

        let parent = Channel {
            authuser: 0,
            page_id: None,
            key: "@omar".into(),
            name: "Omar".into(),
            detail: Some("@omar".into()),
        };
        let brand = Channel {
            authuser: 0,
            page_id: Some("1029384756".into()),
            key: "1029384756".into(),
            name: "Late Night Mixes".into(),
            detail: Some("@latenight".into()),
        };
        assert_ne!(parent.source_config().id, brand.source_config().id);
        assert_eq!(brand.source_config().name(), "Late Night Mixes");

        let encoded = StoredSession::for_channel(
            "SAPISID=xyz".into(),
            &brand,
            vec![parent.clone(), brand.clone()],
        )
        .encode()
        .unwrap();
        let parsed = StoredSession::parse(&encoded).unwrap();
        assert_eq!(parsed.authuser, 0);
        assert_eq!(parsed.page_id.as_deref(), Some("1029384756"));
        assert_eq!(parsed.channels, vec![parent, brand]);
    }

    #[test]
    fn collect_channels_deduplicates_identities_across_authusers() {
        let id = |name: &str, email: Option<&str>, page: Option<&str>| ytmusic::Identity {
            profile: ytmusic::Profile {
                name: name.into(),
                email: email.map(str::to_owned),
                thumbnails: Vec::new(),
            },
            page_id: page.map(str::to_owned),
        };
        let mut found = Vec::new();
        let mut seen = std::collections::HashSet::new();
        assert!(collect_channels(
            0,
            vec![
                id("Omar", Some("@omar"), None),
                id("Brand", Some("@brand"), Some("p1")),
            ],
            &mut found,
            &mut seen,
        ));
        // Duplicate batch across another authuser produces no new entries.
        assert!(!collect_channels(
            1,
            vec![
                id("Omar", Some("@omar"), None),
                id("Brand", Some("@brand"), Some("p1")),
            ],
            &mut found,
            &mut seen,
        ));
        // A second distinct Google account on authuser 1 is kept cleanly.
        assert!(collect_channels(
            1,
            vec![id("Work", Some("work@example.com"), None)],
            &mut found,
            &mut seen,
        ));
        let summary: Vec<_> = found
            .iter()
            .map(|c| (c.authuser, c.page_id.as_deref(), c.name.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                (0, None, "Omar"),
                (0, Some("p1"), "Brand"),
                (1, None, "Work"),
            ]
        );
    }

    struct MockRefresher {
        calls: std::sync::atomic::AtomicUsize,
        result: String,
    }

    impl CookieRefresher for MockRefresher {
        fn refresh(&self) -> Result<String> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.result.clone())
        }
    }

    #[test]
    fn is_auth_error_detects_401_and_ignores_other_failures() {
        assert!(is_auth_error(&anyhow::anyhow!(
            "browse failed (401 Unauthorized): Request is missing required authentication credential"
        )));
        assert!(is_auth_error(&anyhow::anyhow!("UNAUTHENTICATED")));
        assert!(is_auth_error(&anyhow::anyhow!(
            "YouTube Music session expired — sign in again to load your personalized feed"
        )));
        assert!(is_auth_error(&anyhow::anyhow!(
            "checking YouTube Music sign-in: account menu has no active account"
        )));
        assert!(!is_auth_error(&anyhow::anyhow!("browse failed (500 Internal Server Error)")));
        assert!(!is_auth_error(&anyhow::anyhow!("dns lookup failed")));
    }

    #[test]
    fn block_retry_refreshes_cookies_on_401_and_retries_once() {
        let cfg = SourceConfig::new(
            SourceKind::YouTube,
            SERVER,
            &format!("test-refresh-{}", fastrand::u64(..)),
            false,
        );
        let mock = Arc::new(MockRefresher {
            calls: std::sync::atomic::AtomicUsize::new(0),
            result: "SAPISID=fresh_sid/999; __Secure-3PSIDTS=rotated".into(),
        });
        let provider = YouTubeProvider::build_with_refresher(
            &cfg,
            "SAPISID=expired_sid/111; SID=old",
            true,
            mock.clone(),
        )
        .unwrap();

        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let attempts_cb = Arc::clone(&attempts);
        let outcome = provider.block_retry(move |_api| {
            let attempts = Arc::clone(&attempts_cb);
            async move {
                if attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    bail!("browse failed (401 Unauthorized): Request is missing required authentication credential")
                }
                Ok("recovered")
            }
        });
        assert_eq!(outcome.unwrap(), "recovered");
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(mock.calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Cooldown prevents a second immediate WebView2 spawn if another 401 happens right away.
        let second: Result<&str> = provider.block_retry(|_api| async {
            bail!("browse failed (401 Unauthorized)")
        });
        assert!(second.is_err());
        assert_eq!(mock.calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        forget(&cfg.id);
    }

    #[test]
    fn block_retry_does_not_refresh_on_non_auth_errors() {
        let cfg = SourceConfig::new(
            SourceKind::YouTube,
            SERVER,
            &format!("test-nonauth-{}", fastrand::u64(..)),
            false,
        );
        let mock = Arc::new(MockRefresher {
            calls: std::sync::atomic::AtomicUsize::new(0),
            result: "SAPISID=fresh_sid/999".into(),
        });
        let provider = YouTubeProvider::build_with_refresher(
            &cfg,
            "SAPISID=ok_sid/111",
            true,
            mock.clone(),
        )
        .unwrap();

        let outcome: Result<&str> = provider.block_retry(|_api| async {
            bail!("browse failed (503 Service Unavailable)")
        });
        assert!(outcome.is_err());
        assert_eq!(mock.calls.load(std::sync::atomic::Ordering::SeqCst), 0);

        forget(&cfg.id);
    }

    struct FailingRefresher;

    impl CookieRefresher for FailingRefresher {
        fn refresh(&self) -> Result<String> {
            bail!("webview refresh disabled (baseline without fix)")
        }
    }

    /// End-to-end live verification comparing behavior WITHOUT vs WITH the WebView2
    /// persistent-profile refresher against real `music.youtube.com` using corrupted/expired
    /// cookies. Run with `LARPLAYER_CONFIG_DIR` pointing at a directory containing a signed-in
    /// `ytmusic-webview/` profile and `LARPLAYER_DEV_SECRETS=1`.
    #[test]
    #[ignore = "hits live YouTube Music and launches hidden 1x1 WebView2 against ytmusic-webview"]
    fn live_youtube_401_self_healing() -> Result<()> {
        let profile = crate::youtube_webview::profile_dir();
        anyhow::ensure!(
            profile.exists(),
            "missing ytmusic-webview profile at {} — sign in first",
            profile.display()
        );

        let expired_cookies = "SAPISID=expired_fake_sapisid/000; \
            __Secure-3PAPISID=expired_fake_sapisid/000; \
            __Secure-3PSID=expired_fake_sid; \
            __Secure-3PSIDTS=expired_fake_ts; \
            __Secure-1PSID=expired_fake_sid; \
            __Secure-1PSIDTS=expired_fake_ts; \
            SID=expired_fake_sid";

        // 1. Baseline WITHOUT the fix: corrupted cookies + no WebView2 fallback.
        let cfg_without = SourceConfig::new(
            SourceKind::YouTube,
            SERVER,
            &format!("live-without-fix-{}", fastrand::u64(..)),
            false,
        );
        let provider_without = YouTubeProvider::build_with_refresher(
            &cfg_without,
            expired_cookies,
            false,
            Arc::new(FailingRefresher),
        )?;
        let err_ping = provider_without
            .ping()
            .expect_err("corrupted cookies without WebView2 fallback should fail ping()");
        eprintln!("[WITHOUT FIX] ping() failed as expected: {err_ping:#}");
        let mut feed_without = HomeFeed::default();
        let err_without = provider_without
            .home(&mut |update| feed_without = update)
            .expect_err("corrupted cookies without WebView2 fallback should fail home()");
        eprintln!("[WITHOUT FIX] home() failed as expected: {err_without:#}");
        assert!(
            is_auth_error(&err_without),
            "expected 401/auth error on home() without fix, got: {err_without:#}"
        );
        forget(&cfg_without.id);

        // 2. WITH the fix (proactive ensure_fresh path): exact same corrupted cookies + real WebViewRefresher.
        let cfg_with = SourceConfig::new(
            SourceKind::YouTube,
            SERVER,
            &format!("live-with-fix-{}", fastrand::u64(..)),
            false,
        );
        let provider_with = YouTubeProvider::build_with_refresher(
            &cfg_with,
            expired_cookies,
            false,
            Arc::new(WebViewRefresher),
        )?;
        let mut feed_with = HomeFeed::default();
        provider_with
            .home(&mut |update| feed_with = update)
            .context("WITH FIX: home() should have self-healed via silent 1x1 WebView2")?;
        let shelf_count = feed_with.shelves.len();
        let track_count: usize = feed_with
            .shelves
            .iter()
            .flat_map(|s| &s.items)
            .chain(&feed_with.listen_again)
            .filter(|i| matches!(i, crate::provider::ShelfItem::Track(_)))
            .count()
            + feed_with.quick_picks.len();
        eprintln!(
            "[WITH FIX - proactive] home() self-healed and loaded {shelf_count} shelves, {track_count} tracks"
        );
        assert!(
            shelf_count > 0 || track_count > 0,
            "expected non-empty Home feed after self-healing"
        );
        forget(&cfg_with.id);

        // 3. WITH the fix (reactive 401/session-expired retry path): pretend rotation just ran so
        //    ensure_fresh() is skipped and InnerTube directly rejects the corrupted cookies, then
        //    home()'s reactive is_auth_error() branch triggers silent WebView2 refresh and retries.
        let cfg_reactive = SourceConfig::new(
            SourceKind::YouTube,
            SERVER,
            &format!("live-reactive-fix-{}", fastrand::u64(..)),
            false,
        );
        let provider_reactive = YouTubeProvider::build_with_refresher(
            &cfg_reactive,
            expired_cookies,
            true,
            Arc::new(WebViewRefresher),
        )?;
        let mut feed_reactive = HomeFeed::default();
        provider_reactive
            .home(&mut |update| feed_reactive = update)
            .context("WITH FIX (reactive): home() should have self-healed via silent 1x1 WebView2")?;
        let reactive_shelves = feed_reactive.shelves.len();
        let reactive_tracks: usize = feed_reactive
            .shelves
            .iter()
            .flat_map(|s| &s.items)
            .chain(&feed_reactive.listen_again)
            .filter(|i| matches!(i, crate::provider::ShelfItem::Track(_)))
            .count()
            + feed_reactive.quick_picks.len();
        eprintln!(
            "[WITH FIX - reactive] home() self-healed and loaded {reactive_shelves} shelves, {reactive_tracks} tracks"
        );
        assert!(
            reactive_shelves > 0 || reactive_tracks > 0,
            "expected non-empty Home feed after reactive self-healing"
        );
        forget(&cfg_reactive.id);
        Ok(())
    }

    #[test]
    fn direct_playlist_id_distinguishes_browse_and_playlist_ids() {
        assert_eq!(direct_playlist_id("MPREb_abc123"), None);
        assert_eq!(direct_playlist_id("OLAK5uy_abc123"), Some("OLAK5uy_abc123"));
        assert_eq!(direct_playlist_id("VLOLAK5uy_abc123"), Some("OLAK5uy_abc123"));
        assert_eq!(direct_playlist_id("PLxyz789"), Some("PLxyz789"));
        assert_eq!(direct_playlist_id("VLPLxyz789"), Some("PLxyz789"));
    }

    /// Verifies that starring and unstarring a YouTube Music album by its `MPREb_...` browse ID
    /// resolves its `OLAK5uy_...` audio playlist ID and succeeds against live `music.youtube.com`.
    #[test]
    #[ignore = "requires a signed-in YouTube Music account; temporarily stars and unstars an album"]
    fn live_youtube_star_album() -> Result<()> {
        let sources = crate::config::SourcesConfig::load().context("no sources")?;
        let config = sources
            .sources
            .iter()
            .find(|s| s.kind == SourceKind::YouTube)
            .context("no YouTube source")?;
        let provider = YouTubeProvider::new(config, &config.secret()?)?;
        let saved = provider.albums(AlbumList::All)?;
        eprintln!("saved albums count: {}", saved.len());
        assert!(saved.iter().all(|a| a.starred.is_some()), "library albums should be marked starred");

        // Pick a search album not currently in the user's saved library so we leave their library clean.
        let found = provider.search("Daft Punk Discovery")?.albums;
        let target = found
            .into_iter()
            .find(|a| a.starred.is_none())
            .context("no unstarred album found in search")?;
        eprintln!("testing star/unstar on '{}' (id={})", target.name, target.id.id);
        provider
            .set_starred(ItemRef::Album(&target.id), true)
            .context("starring YouTube Music album failed")?;
        provider
            .set_starred(ItemRef::Album(&target.id), false)
            .context("unstarring YouTube Music album failed")?;
        eprintln!("star + unstar succeeded cleanly!");
        Ok(())
    }
}
