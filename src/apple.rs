//! Apple Music provider, adapted from Sonora (`sonorahq/sonora-core`, `crates/apple` and
//! `crates/widevine`, GPL-3.0-or-later).
//!
//! Authentication captures Apple's `media-user-token` cookie via the embedded WebView and pairs
//! it with the Apple Music web player's public Developer JWT. Library browsing, catalog search,
//! Listen Now recommendations, and playlist CRUD run against `amp-api.music.apple.com`, while
//! playback resolves HLS/fMP4 streams via `webPlayback` and decrypts CENC segments in-process
//! through `widevine::Cdm` into a standard cleartext MP4 stream for `rodio`/`symphonia`.

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::RwLock;

use crate::config::SourceConfig;
use crate::provider::{
    Album, AlbumId, AlbumList, Artist, ArtistId, AudioStream, CoverKey, Credit, Genre, GenreId,
    HomeFeed, ItemRef, LibraryShape, Playlist, PlaylistId, PlaylistRemoval, Provider,
    SearchResults, Shelf, ShelfItem, SourceId, SourceKind, Track, TrackId,
};

pub const LOGIN_URL: &str = "https://music.apple.com/login";
pub const LANDING: &str = "music.apple.com";
pub const COOKIE_DOMAIN: &str = "apple.com";
pub const SERVER: &str = "https://music.apple.com";
pub const PROOF: &[&str] = &["media-user-token"];

const API_BASE: &str = "https://amp-api.music.apple.com/v1";
const PLAYBACK_URL: &str = "https://play.music.apple.com/WebObjects/MZPlay.woa/wa/webPlayback";
const LICENSE_URL: &str =
    "https://play.itunes.apple.com/WebObjects/MZPlay.woa/wa/acquireWebPlaybackLicense";
const PLAYER_URL: &str = "https://music.apple.com/";
const AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Safari/605.1.15";
const BEARER_MARGIN: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const FLAVORS: [&str; 2] = ["28:ctrp256", "32:ctrp64"];
/// The `METHOD` Apple gives the CENC key on a `ctrp` playlist (it carries no `KEYFORMAT`).
const CENC_METHOD: &str = "ISO-23001-7";

static BEARER_CACHE: Mutex<Option<String>> = Mutex::new(None);

#[derive(Deserialize, Serialize)]
struct KeptBearer {
    token: String,
}

/// Extracts `media-user-token` from a WebView `Cookie` header or a pasted token value.
pub fn extract_user_token(input: &str) -> Result<String> {
    let input = input.trim();
    if input.contains(';') {
        let found = input
            .split(';')
            .map(str::trim)
            .filter_map(|pair| pair.split_once('='))
            .map(|(name, value)| (name.trim(), value.trim()))
            .find(|(name, _)| PROOF.contains(name))
            .map(|(_, value)| value);
        return match found {
            Some(token) if !token.is_empty() => Ok(token.to_owned()),
            _ => bail!("Apple sign-in did not return a media-user-token cookie"),
        };
    }
    let token = match input.split_once('=') {
        Some((name, value)) if PROOF.contains(&name.trim()) => value.trim(),
        _ => input,
    };
    if token.is_empty() {
        bail!("Apple Music media-user-token is empty");
    }
    Ok(token.to_owned())
}

fn bearer_path() -> PathBuf {
    crate::config::dir().join("apple.bearer.json")
}

fn jwt_expiry(token: &str) -> Option<SystemTime> {
    let payload = URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
    let claims: Value = serde_json::from_slice(&payload).ok()?;
    UNIX_EPOCH.checked_add(Duration::from_secs(claims.get("exp")?.as_u64()?))
}

fn kept_bearer() -> Option<String> {
    let body = std::fs::read(bearer_path()).ok()?;
    let token = serde_json::from_slice::<KeptBearer>(&body).ok()?.token;
    let left = jwt_expiry(&token)?.duration_since(SystemTime::now()).ok()?;
    (left > BEARER_MARGIN).then_some(token)
}

fn keep_bearer(token: &str) {
    if let Ok(body) = serde_json::to_vec(&KeptBearer {
        token: token.to_owned(),
    }) {
        let _ = crate::config::replace(&bearer_path(), &body);
    }
}

fn forget_bearer() {
    *BEARER_CACHE
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = None;
    std::fs::remove_file(bearer_path()).ok();
}

fn find_bundle(html: &str) -> Option<&str> {
    let at = html.find("/assets/index~")?;
    let rest = &html[at..];
    let end = rest.find(".js")? + ".js".len();
    let path = rest.get(..end)?;
    (!path["/assets/".len()..].contains('/')).then_some(path)
}

fn find_jwt(body: &str) -> Option<&str> {
    let mut from = 0usize;
    while let Some(at) = body[from..].find("eyJ") {
        let start = from + at;
        let len = body[start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .count();
        let token = &body[start..start + len];
        if token.matches('.').count() == 2 && token.len() >= 100 {
            return Some(token);
        }
        from = start + 3;
    }
    None
}

async fn read_bearer(http: &reqwest::Client) -> Result<String> {
    let html = http
        .get(PLAYER_URL)
        .header(reqwest::header::USER_AGENT, AGENT)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .context("reaching music.apple.com")?
        .error_for_status()
        .context("music.apple.com refused the request")?
        .text()
        .await
        .context("reading music.apple.com")?;
    if let Some(token) = find_jwt(&html) {
        return Ok(token.to_owned());
    }
    let path = find_bundle(&html).context("music.apple.com did not list a script bundle")?;
    let script = http
        .get(format!("https://music.apple.com{path}"))
        .header(reqwest::header::USER_AGENT, AGENT)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .context("fetching Apple Music script bundle")?
        .error_for_status()
        .context("Apple refused the script bundle")?
        .text()
        .await
        .context("reading Apple Music script bundle")?;
    find_jwt(&script)
        .map(str::to_owned)
        .context("Apple Music script bundle did not contain a bearer JWT")
}

async fn bearer_token(http: &reqwest::Client) -> Result<String> {
    if let Some(token) = std::env::var("LARPLAYER_APPLE_BEARER_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
    {
        return Ok(token);
    }
    if let Some(token) = BEARER_CACHE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
    {
        return Ok(token);
    }
    if let Some(token) = kept_bearer() {
        *BEARER_CACHE.lock().unwrap_or_else(|p| p.into_inner()) = Some(token.clone());
        return Ok(token);
    }
    let token = read_bearer(http).await?;
    keep_bearer(&token);
    *BEARER_CACHE.lock().unwrap_or_else(|p| p.into_inner()) = Some(token.clone());
    Ok(token)
}

#[derive(Clone, Debug)]
struct SessionState {
    bearer: String,
    storefront: String,
}

pub struct AppleMusicProvider {
    id: SourceId,
    name: String,
    user_token: String,
    http: reqwest::Client,
    state: RwLock<Option<SessionState>>,
    runtime: tokio::runtime::Runtime,
}

impl AppleMusicProvider {
    pub fn new(config: &SourceConfig, secret: &str) -> Result<Self> {
        let user_token = extract_user_token(secret)?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .context("starting Apple Music network runtime")?;
        let http = reqwest::Client::builder()
            .user_agent(AGENT)
            .connect_timeout(Duration::from_secs(10))
            .build()
            .context("building Apple Music HTTP client")?;
        Ok(Self {
            id: config.id.clone(),
            name: config.name(),
            user_token,
            http,
            state: RwLock::new(None),
            runtime,
        })
    }

    fn block<T>(&self, future: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        self.runtime.block_on(future)
    }

    async fn session(&self) -> Result<SessionState> {
        if let Some(ready) = self.state.read().await.clone() {
            return Ok(ready);
        }
        let mut slot = self.state.write().await;
        if let Some(ready) = slot.clone() {
            return Ok(ready);
        }
        let bearer = bearer_token(&self.http).await?;
        let resp = self
            .http
            .get(format!("{API_BASE}/me/storefront"))
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {bearer}"))
            .header("Media-User-Token", &self.user_token)
            .header(reqwest::header::ORIGIN, SERVER)
            .send()
            .await
            .context("reading Apple Music storefront")?;
        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            forget_bearer();
            bail!("Apple Music rejected the session token; sign in again");
        }
        if !status.is_success() {
            bail!("Apple Music storefront request failed ({status})");
        }
        let body: Value = resp.json().await.context("parsing storefront response")?;
        let storefront = body
            .pointer("/data/0/id")
            .and_then(Value::as_str)
            .unwrap_or("us")
            .to_owned();
        let ready = SessionState { bearer, storefront };
        *slot = Some(ready.clone());
        Ok(ready)
    }

    async fn api_get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let session = self.session().await?;
        let url = if path.starts_with("http") {
            path.to_owned()
        } else if path.starts_with("/v1/") {
            format!("https://amp-api.music.apple.com{path}")
        } else {
            format!("{API_BASE}{path}")
        };
        let resp = self
            .http
            .get(&url)
            .query(query)
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {}", session.bearer),
            )
            .header("Media-User-Token", &self.user_token)
            .header(reqwest::header::ORIGIN, SERVER)
            .send()
            .await
            .with_context(|| format!("GET {path}"))?;
        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            forget_bearer();
            *self.state.write().await = None;
            bail!("Apple Music session expired; sign in again");
        }
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            bail!("Apple Music {path} failed ({status}): {text}");
        }
        resp.json().await.with_context(|| format!("parsing {path}"))
    }

    async fn api_send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value> {
        let session = self.session().await?;
        let url = format!("{API_BASE}{path}");
        let mut req = self
            .http
            .request(method.clone(), &url)
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {}", session.bearer),
            )
            .header("Media-User-Token", &self.user_token)
            .header(reqwest::header::ORIGIN, SERVER);
        if let Some(json_body) = body {
            req = req.json(&json_body);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("{method} {path}"))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            bail!("Apple Music {method} {path} failed ({status}): {text}");
        }
        let bytes = resp.bytes().await.unwrap_or_default();
        if bytes.is_empty() {
            Ok(Value::Null)
        } else {
            Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
        }
    }

    fn cover_key(&self, item: &Value) -> Option<CoverKey> {
        let url = item
            .pointer("/attributes/artwork/url")
            .and_then(Value::as_str)?;
        Some(CoverKey::new(self.id.clone(), url.to_owned()))
    }

    fn map_album(&self, item: &Value) -> Album {
        let attrs = &item["attributes"];
        let id = item
            .pointer("/relationships/catalog/data/0/id")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let year = attrs
            .get("releaseDate")
            .and_then(Value::as_str)
            .and_then(|d| d.get(..4))
            .and_then(|y| y.parse::<i32>().ok());
        let genre = attrs
            .pointer("/genreNames/0")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let artist_name = attrs
            .get("artistName")
            .and_then(Value::as_str)
            .unwrap_or("Unknown Artist")
            .to_owned();
        let credits = item
            .pointer("/relationships/artists/data/0/id")
            .and_then(Value::as_str)
            .map(|aid| {
                vec![Credit {
                    id: ArtistId::new(self.id.clone(), aid.to_owned()),
                    name: artist_name.clone(),
                }]
            })
            .unwrap_or_default();
        Album {
            credits,
            id: AlbumId::new(self.id.clone(), id.to_owned()),
            name: attrs
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Unknown Album")
                .to_owned(),
            artist: artist_name,
            year,
            song_count: attrs
                .get("trackCount")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32,
            duration: 0,
            cover: self.cover_key(item),
            starred: None,
            user_rating: 0,
            disc_titles: Vec::new(),
            genre,
        }
    }

    fn map_track(&self, item: &Value, album_fallback: Option<&Album>) -> Track {
        let attrs = &item["attributes"];
        let catalog_id = attrs
            .pointer("/playParams/catalogId")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let duration = attrs
            .get("durationInMillis")
            .and_then(Value::as_u64)
            .map(|ms| (ms / 1000) as u32)
            .unwrap_or(0);
        let album_id = item
            .pointer("/relationships/albums/data/0/id")
            .and_then(Value::as_str)
            .map(|id| AlbumId::new(self.id.clone(), id.to_owned()))
            .or_else(|| album_fallback.map(|a| a.id.clone()))
            .unwrap_or_else(|| AlbumId::new(self.id.clone(), String::new()));
        let album_name = attrs
            .get("albumName")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| album_fallback.map(|a| a.name.clone()))
            .unwrap_or_default();
        Track {
            credits: Vec::new(),
            id: TrackId::new(self.id.clone(), catalog_id.to_owned()),
            title: attrs
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Unknown Track")
                .to_owned(),
            artist: attrs
                .get("artistName")
                .and_then(Value::as_str)
                .unwrap_or("Unknown Artist")
                .to_owned(),
            album: album_name,
            track: attrs
                .get("trackNumber")
                .and_then(Value::as_u64)
                .map(|n| n as u32),
            disc_number: attrs
                .get("discNumber")
                .and_then(Value::as_u64)
                .map(|n| n as u32),
            duration,
            cover: self
                .cover_key(item)
                .or_else(|| album_fallback.and_then(|a| a.cover.clone())),
            album_id,
            starred: None,
            location: None,
            playlist_entry: item
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            format: Some("AAC".to_owned()),
        }
    }

    fn map_playlist(&self, item: &Value) -> Playlist {
        let attrs = &item["attributes"];
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let editable = attrs
            .get("canEdit")
            .and_then(Value::as_bool)
            .unwrap_or(id.starts_with("p."));
        Playlist {
            id: PlaylistId::new(self.id.clone(), id.to_owned()),
            name: attrs
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Playlist")
                .to_owned(),
            song_count: attrs
                .get("trackCount")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32,
            duration: 0,
            cover: self.cover_key(item),
            editable,
        }
    }

    /// Resolves an Apple Music track via `webPlayback` and opens a cleartext MP4 stream
    /// (decrypting CENC fMP4 through Widevine CDM when encrypted).
    async fn open_stream(&self, song_id: &str) -> Result<AudioStream> {
        let session = self.session().await?;
        let playback_body = if song_id.starts_with("i.") {
            json!({ "universalLibraryId": song_id })
        } else {
            json!({ "salableAdamId": song_id })
        };
        let resp = self
            .http
            .post(PLAYBACK_URL)
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {}", session.bearer),
            )
            .header("x-apple-music-user-token", &self.user_token)
            .header(reqwest::header::ORIGIN, SERVER)
            .header(reqwest::header::REFERER, PLAYER_URL)
            .json(&playback_body)
            .send()
            .await
            .context("requesting Apple Music webPlayback manifest")?;
        if !resp.status().is_success() {
            bail!(
                "Apple Music playback lookup failed ({})",
                resp.status()
            );
        }
        let body: Value = resp.json().await.context("parsing webPlayback response")?;
        let song = body
            .pointer("/songList/0")
            .context("Apple Music returned no playable song entry (active subscription required)")?;
        let license_song_id = song
            .get("songId")
            .and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_u64().map(|n| n.to_string())))
            .unwrap_or_else(|| song_id.to_owned());
        let assets = song
            .get("assets")
            .and_then(Value::as_array)
            .context("Apple Music returned no audio assets")?;

        let selected = FLAVORS
            .iter()
            .find_map(|flavor| {
                assets.iter().find_map(|a| {
                    let f = a.get("flavor").and_then(Value::as_str)?;
                    let url = a.get("URL").and_then(Value::as_str)?;
                    (f == *flavor).then(|| (true, url.to_owned()))
                })
            })
            .or_else(|| {
                assets.iter().find_map(|a| {
                    let url = a.get("URL").and_then(Value::as_str)?;
                    Some((false, url.to_owned()))
                })
            })
            .context("No Widevine-compatible or plain audio asset found for this track")?;

        let (is_hls_cenc, asset_url) = selected;
        if !is_hls_cenc {
            let bytes = self
                .http
                .get(&asset_url)
                .send()
                .await
                .context("downloading plain Apple Music track")?
                .error_for_status()
                .context("Apple Music plain track refused")?
                .bytes()
                .await
                .context("reading plain Apple Music track")?;
            let len = bytes.len() as u64;
            return Ok(AudioStream {
                length: Some(len),
                format: "m4a".to_owned(),
                body: Box::new(Cursor::new(bytes.to_vec())),
                reopen: None,
                live: false,
            });
        }

        // Fetch HLS media playlist to locate the Widevine key URI and encrypted fMP4 URL.
        let playlist_text = self
            .http
            .get(&asset_url)
            .send()
            .await
            .context("fetching Apple Music HLS playlist")?
            .error_for_status()
            .context("Apple Music HLS playlist refused")?
            .text()
            .await
            .context("reading Apple Music HLS playlist")?;
        let base_url = reqwest::Url::parse(&asset_url).context("parsing HLS playlist URL")?;
        let (media_url, key_uri) = parse_hls_playlist(&base_url, &playlist_text)?;

        // Download the encrypted fMP4 and acquire the Widevine license in parallel.
        let encrypted_fut = async {
            self.http
                .get(media_url.as_str())
                .send()
                .await
                .context("downloading encrypted Apple Music fMP4")?
                .error_for_status()
                .context("Apple Music fMP4 refused")?
                .bytes()
                .await
                .context("reading encrypted Apple Music fMP4")
        };

        let key_uri = key_uri.context("Apple Music HLS playlist carried no Widevine key")?;
        let key_id = decode_widevine_key_id(&key_uri)?;
        let pssh = widevine::pssh(&key_id);

        let cdm_fut = async {
            let _guard = widevine::licensing().await;
            let cdm = widevine::Cdm::open().context(
                "Widevine CDM is required for Apple Music playback (install Chrome/Edge or set LARPLAYER_WIDEVINE_CDM)",
            )?;
            let challenge = cdm.challenge(&pssh).context("creating Widevine license challenge")?;
            let license_resp = self
                .http
                .post(LICENSE_URL)
                .header(
                    reqwest::header::AUTHORIZATION,
                    format!("Bearer {}", session.bearer),
                )
                .header("x-apple-music-user-token", &self.user_token)
                .header(reqwest::header::ORIGIN, SERVER)
                .header(reqwest::header::REFERER, PLAYER_URL)
                .json(&json!({
                    "challenge": STANDARD.encode(&challenge),
                    "key-system": "com.widevine.alpha",
                    "uri": key_uri,
                    "adamId": license_song_id,
                    "isLibrary": false,
                    "user-initiated": true,
                }))
                .send()
                .await
                .context("requesting Apple Music Widevine license")?;
            if !license_resp.status().is_success() {
                bail!("Apple Music license endpoint failed ({})", license_resp.status());
            }
            let license_json: Value = license_resp
                .json()
                .await
                .context("parsing Widevine license response")?;
            let license_b64 = license_json
                .get("license")
                .and_then(Value::as_str)
                .context("Apple Music withheld the Widevine license")?;
            let license_bytes = STANDARD
                .decode(license_b64)
                .context("decoding Widevine license base64")?;
            cdm.accept(&license_bytes)
                .context("Widevine CDM rejected Apple's license")?;
            Ok::<_, anyhow::Error>(cdm)
        };

        let (encrypted, cdm) = tokio::try_join!(encrypted_fut, cdm_fut)?;
        let cleartext = decrypt_fmp4(&encrypted, &cdm, &key_id)?;
        let len = cleartext.len() as u64;
        Ok(AudioStream {
            length: Some(len),
            format: "m4a".to_owned(),
            body: Box::new(Cursor::new(cleartext)),
            reopen: None,
            live: false,
        })
    }
}

/// Parses an Apple Music HLS media playlist to extract the fMP4 media URL and Widevine/CENC key URI.
fn parse_hls_playlist(base: &reqwest::Url, text: &str) -> Result<(reqwest::Url, Option<String>)> {
    let mut key_uri = None;
    let mut media_uri = None;
    for line in text.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            let cenc = hls_attr(rest, "KEYFORMAT").as_deref() == Some(widevine::KEY_FORMAT)
                || hls_attr(rest, "METHOD").as_deref() == Some(CENC_METHOD);
            if cenc
                && let Some(uri) = hls_attr(rest, "URI").filter(|u| !u.starts_with("skd://"))
            {
                key_uri = Some(uri);
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            if let Some(uri) = hls_attr(rest, "URI") {
                media_uri = Some(uri);
            }
        } else if !line.is_empty() && !line.starts_with('#') && media_uri.is_none() {
            media_uri = Some(line.to_owned());
        }
    }
    let media_rel = media_uri.context("HLS playlist contained no media URI")?;
    let media_url = base
        .join(&media_rel)
        .context("resolving HLS media URI")?;
    Ok((media_url, key_uri))
}

fn hls_attr(line: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let at = line.find(&needle)?;
    let rest = &line[at + needle.len()..];
    if let Some(quoted) = rest.strip_prefix('"') {
        let end = quoted.find('"')?;
        Some(quoted[..end].to_owned())
    } else {
        let end = rest.find(',').unwrap_or(rest.len());
        Some(rest[..end].to_owned())
    }
}

fn decode_widevine_key_id(uri: &str) -> Result<Vec<u8>> {
    let b64 = uri
        .split_once("base64,")
        .map(|(_, tail)| tail)
        .unwrap_or(uri);
    let pssh_or_id = STANDARD
        .decode(b64.trim())
        .context("decoding Widevine key URI")?;
    // Apple's `data:text/plain;base64,...` carries a raw Widevine PSSH box or 16-byte key id.
    if pssh_or_id.len() == 16 {
        return Ok(pssh_or_id);
    }
    // Extract the 16-byte key id from field 2 (`0x12 0x10 <16 bytes>`) inside the PSSH payload.
    for win in pssh_or_id.windows(18) {
        if win[0] == 0x12 && win[1] == 0x10 {
            return Ok(win[2..18].to_vec());
        }
    }
    bail!("could not locate 16-byte Widevine key id in key URI")
}

/// Decrypts an encrypted CENC fMP4 buffer in-process using `widevine::cenc` + `widevine::Cdm`
/// and relabels the `enca` sample entry to `mp4a` so `symphonia`/`rodio` decodes it directly.
fn decrypt_fmp4(encrypted: &[u8], cdm: &widevine::Cdm, key_id: &[u8]) -> Result<Vec<u8>> {
    let mut out = encrypted.to_vec();
    let Some(init) = widevine::cenc::read_init(&out) else {
        return Ok(out);
    };
    let mut pos = init.end;
    let mut fragment_index = 0usize;
    while pos < out.len() {
        match widevine::cenc::read_fragment(&out[pos..], pos, &init.tracks) {
            widevine::cenc::Step::Fragment { samples, next, .. } => {
                for sample in &samples {
                    let start = sample.start;
                    let end = sample.end();
                    if end > out.len() {
                        bail!("fMP4 sample extends past end of buffer");
                    }
                    let part = widevine::Part {
                        len: sample.len,
                        iv: &sample.iv,
                        subs: &sample.subs,
                    };
                    cdm.decrypt(key_id, &[part], &mut out[start..end])
                        .with_context(|| format!("decrypting fMP4 fragment {fragment_index}"))?;
                }
                pos = next;
                fragment_index += 1;
            }
            widevine::cenc::Step::Other { next } => {
                pos = next;
            }
            widevine::cenc::Step::Partial => break,
        }
    }
    widevine::cenc::unlock(&mut out[..init.end], &init);
    Ok(out)
}

impl Provider for AppleMusicProvider {
    fn id(&self) -> &SourceId {
        &self.id
    }
    fn kind(&self) -> SourceKind {
        SourceKind::AppleMusic
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn shape(&self) -> LibraryShape {
        LibraryShape::Saved
    }

    fn ping(&self) -> Result<()> {
        self.block(async {
            let _ = self.session().await?;
            Ok(())
        })
    }

    fn albums(&self, which: AlbumList) -> Result<Vec<Album>> {
        let data = self.block(self.api_get(
            "/me/library/albums",
            &[("include", "catalog,artists"), ("limit", "100")],
        ))?;
        let mut albums: Vec<Album> = data
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|item| self.map_album(item))
            .collect();
        if which == AlbumList::Random {
            fastrand::shuffle(&mut albums);
        }
        Ok(albums)
    }

    fn album(&self, id: &AlbumId) -> Result<(Album, Vec<Track>)> {
        let data = self.block(async {
            let session = self.session().await?;
            let path = if id.id.starts_with("l.") {
                format!("/me/library/albums/{}", id.id)
            } else {
                format!("/catalog/{}/albums/{}", session.storefront, id.id)
            };
            self.api_get(&path, &[("include", "tracks,artists")]).await
        })?;
        let item = data
            .pointer("/data/0")
            .context("Apple Music returned no album")?;
        let album = self.map_album(item);
        let tracks: Vec<Track> = item
            .pointer("/relationships/tracks/data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|t| self.map_track(t, Some(&album)))
            .collect();
        Ok((album, tracks))
    }

    fn artists(&self) -> Result<Vec<Artist>> {
        let data = self.block(self.api_get("/me/library/artists", &[("limit", "100")]))?;
        let artists = data
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let id = item.get("id").and_then(Value::as_str)?;
                let name = item.pointer("/attributes/name").and_then(Value::as_str)?;
                Some(Artist {
                    id: ArtistId::new(self.id.clone(), id.to_owned()),
                    name: name.to_owned(),
                    album_count: 0,
                    cover: self.cover_key(item),
                })
            })
            .collect();
        Ok(artists)
    }

    fn artist_albums(&self, id: &ArtistId) -> Result<Vec<Album>> {
        let data = self.block(async {
            let session = self.session().await?;
            let path = if id.id.starts_with("r.") {
                format!("/me/library/artists/{}/albums", id.id)
            } else {
                format!("/catalog/{}/artists/{}/albums", session.storefront, id.id)
            };
            self.api_get(&path, &[("limit", "100")]).await
        })?;
        Ok(data
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|item| self.map_album(item))
            .collect())
    }

    fn genres(&self) -> Result<Vec<Genre>> {
        let data = self.block(async {
            let session = self.session().await?;
            self.api_get(
                &format!("/catalog/{}/genres", session.storefront),
                &[("limit", "100")],
            )
            .await
        })?;
        Ok(data
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let id = item.get("id").and_then(Value::as_str)?;
                let name = item.pointer("/attributes/name").and_then(Value::as_str)?;
                Some(Genre {
                    id: GenreId::new(self.id.clone(), id.to_owned()),
                    name: name.to_owned(),
                    album_count: 0,
                    song_count: 0,
                })
            })
            .collect())
    }

    fn search(&self, query: &str) -> Result<SearchResults> {
        let data = self.block(async {
            let session = self.session().await?;
            self.api_get(
                &format!("/catalog/{}/search", session.storefront),
                &[
                    ("term", query),
                    ("types", "artists,albums,songs"),
                    ("limit", "25"),
                ],
            )
            .await
        })?;
        let results = &data["results"];
        let artists = results
            .pointer("/artists/data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let id = item.get("id").and_then(Value::as_str)?;
                let name = item.pointer("/attributes/name").and_then(Value::as_str)?;
                Some(Artist {
                    id: ArtistId::new(self.id.clone(), id.to_owned()),
                    name: name.to_owned(),
                    album_count: 0,
                    cover: self.cover_key(item),
                })
            })
            .collect();
        let albums = results
            .pointer("/albums/data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|item| self.map_album(item))
            .collect();
        let tracks = results
            .pointer("/songs/data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|item| self.map_track(item, None))
            .collect();
        Ok(SearchResults {
            artists,
            albums,
            tracks,
            videos: Vec::new(),
        })
    }

    fn starred(&self) -> Result<SearchResults> {
        let data = self.block(self.api_get("/me/library/songs", &[("limit", "100")]))?;
        let tracks = data
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|item| self.map_track(item, None))
            .collect();
        Ok(SearchResults {
            artists: Vec::new(),
            albums: Vec::new(),
            tracks,
            videos: Vec::new(),
        })
    }

    fn set_rating(&self, _album: &AlbumId, _rating: u8) -> Result<()> {
        Ok(())
    }

    fn set_starred(&self, item: ItemRef<'_>, on: bool) -> Result<()> {
        self.block(async {
            let path = rating_path(item);
            if on {
                self.api_send(
                    reqwest::Method::PUT,
                    &path,
                    Some(json!({ "type": "rating", "attributes": { "value": 1 } })),
                )
                .await?;
            } else {
                self.api_send(reqwest::Method::DELETE, &path, None).await?;
            }
            Ok(())
        })
    }

    fn scrobble(&self, _track: &TrackId, _submission: bool) -> Result<()> {
        Ok(())
    }

    fn cover(&self, key: &CoverKey, size: u32) -> Result<Vec<u8>> {
        let edge = size.clamp(128, 1024).to_string();
        let url = key
            .as_str()
            .replace("{w}", &edge)
            .replace("{h}", &edge)
            .replace("{f}", "jpg");
        let bytes = self.block(async {
            let resp = self
                .http
                .get(&url)
                .send()
                .await
                .context("fetching Apple Music cover")?
                .error_for_status()
                .context("Apple Music cover refused")?;
            Ok(resp.bytes().await?.to_vec())
        })?;
        Ok(bytes)
    }

    fn audio(&self, track: &Track) -> Result<AudioStream> {
        self.block(self.open_stream(&track.id.id))
    }

    fn has_playlists(&self) -> bool {
        true
    }

    fn can_add_to_playlists(&self) -> bool {
        true
    }

    fn playlists(&self) -> Result<Vec<Playlist>> {
        let data = self.block(self.api_get("/me/library/playlists", &[("limit", "100")]))?;
        Ok(data
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|item| self.map_playlist(item))
            .collect())
    }

    fn playlist(&self, id: &PlaylistId) -> Result<(Playlist, Vec<Track>)> {
        let data = self.block(async {
            let session = self.session().await?;
            let path = if id.id.starts_with("p.") {
                format!("/me/library/playlists/{}", id.id)
            } else {
                format!("/catalog/{}/playlists/{}", session.storefront, id.id)
            };
            self.api_get(&path, &[("include", "tracks")]).await
        })?;
        let item = data
            .pointer("/data/0")
            .context("Apple Music returned no playlist")?;
        let playlist = self.map_playlist(item);
        let tracks = item
            .pointer("/relationships/tracks/data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|t| self.map_track(t, None))
            .collect();
        Ok((playlist, tracks))
    }

    fn create_playlist(&self, name: &str, songs: &[TrackId]) -> Result<PlaylistId> {
        let tracks: Vec<Value> = songs
            .iter()
            .map(|s| json!({ "id": s.id, "type": "songs" }))
            .collect();
        let body = json!({
            "attributes": { "name": name },
            "relationships": { "tracks": { "data": tracks } }
        });
        let resp = self.block(self.api_send(
            reqwest::Method::POST,
            "/me/library/playlists",
            Some(body),
        ))?;
        let id = resp
            .pointer("/data/0/id")
            .and_then(Value::as_str)
            .context("Apple Music did not return a playlist id")?;
        Ok(PlaylistId::new(self.id.clone(), id.to_owned()))
    }

    fn update_playlist(
        &self,
        id: &PlaylistId,
        _name: Option<&str>,
        add: &[TrackId],
    ) -> Result<()> {
        if !add.is_empty() {
            let tracks: Vec<Value> = add
                .iter()
                .map(|s| json!({ "id": s.id, "type": "songs" }))
                .collect();
            self.block(self.api_send(
                reqwest::Method::POST,
                &format!("/me/library/playlists/{}/tracks", id.id),
                Some(json!({ "data": tracks })),
            ))?;
        }
        Ok(())
    }

    fn remove_playlist_entry(&self, _id: &PlaylistId, _row: &PlaylistRemoval) -> Result<()> {
        bail!("Removing individual tracks from Apple Music playlists is not supported by amp-api")
    }

    fn delete_playlist(&self, id: &PlaylistId) -> Result<()> {
        self.block(self.api_send(
            reqwest::Method::DELETE,
            &format!("/me/library/playlists/{}", id.id),
            None,
        ))?;
        Ok(())
    }

    fn has_home(&self) -> bool {
        true
    }

    fn home(&self, sink: &mut dyn FnMut(HomeFeed)) -> Result<()> {
        let data = self.block(self.api_get("/me/recommendations", &[("limit", "20")]))?;
        let mut shelves = Vec::new();
        for group in data
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let title = group
                .pointer("/attributes/title/stringForDisplay")
                .and_then(Value::as_str)
                .unwrap_or("Recommended")
                .to_owned();
            let mut items = Vec::new();
            for entry in group
                .pointer("/relationships/contents/data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                match entry.get("type").and_then(Value::as_str) {
                    Some("albums" | "library-albums") => {
                        items.push(ShelfItem::Album(self.map_album(entry)));
                    }
                    Some("playlists" | "library-playlists") => {
                        items.push(ShelfItem::Playlist(self.map_playlist(entry)));
                    }
                    _ => {}
                }
            }
            if !items.is_empty() {
                shelves.push(Shelf { title, items });
            }
        }
        sink(HomeFeed {
            shelves,
            ..HomeFeed::default()
        });
        Ok(())
    }

    fn rates_albums(&self) -> bool {
        false
    }
}

/// Apple Music uses distinct rating endpoints for catalog IDs (`1440857780`) versus
/// library-only IDs (`l.xxx` for albums, `i.xxx` for songs).
fn rating_path(item: ItemRef<'_>) -> String {
    match item {
        ItemRef::Track(id) if id.id.starts_with("i.") => {
            format!("/me/ratings/library-songs/{}", id.id)
        }
        ItemRef::Track(id) => format!("/me/ratings/songs/{}", id.id),
        ItemRef::Album(id) if id.id.starts_with("l.") => {
            format!("/me/ratings/library-albums/{}", id.id)
        }
        ItemRef::Album(id) => format!("/me/ratings/albums/{}", id.id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rating_path_distinguishes_catalog_and_library_ids() {
        let src = SourceId::from("apple-test");
        let cat_song = TrackId::new(src.clone(), "1440857781");
        let lib_song = TrackId::new(src.clone(), "i.abc123");
        let cat_album = AlbumId::new(src.clone(), "1440857780");
        let lib_album = AlbumId::new(src, "l.xyz789");
        assert_eq!(rating_path(ItemRef::Track(&cat_song)), "/me/ratings/songs/1440857781");
        assert_eq!(rating_path(ItemRef::Track(&lib_song)), "/me/ratings/library-songs/i.abc123");
        assert_eq!(rating_path(ItemRef::Album(&cat_album)), "/me/ratings/albums/1440857780");
        assert_eq!(rating_path(ItemRef::Album(&lib_album)), "/me/ratings/library-albums/l.xyz789");
    }

    #[test]
    fn extracts_user_token_from_cookie_header_and_bare_value() {
        assert_eq!(
            extract_user_token("geo=US; media-user-token=AbCd123==; s_vi=x").unwrap(),
            "AbCd123=="
        );
        assert_eq!(extract_user_token("  AbCd123==  ").unwrap(), "AbCd123==");
        assert!(extract_user_token("geo=US; s_vi=x").is_err());
    }

    #[test]
    fn finds_script_bundle_and_jwt() {
        let html = r#"<script src="/assets/index~abc123.js" type="module">"#;
        assert_eq!(find_bundle(html), Some("/assets/index~abc123.js"));
        let token = format!("eyJ{}.{}.{}", "a".repeat(60), "b".repeat(60), "c".repeat(60));
        let body = format!("var x=\"eyJshort.a.b\",y=\"{token}\";");
        assert_eq!(find_jwt(&body), Some(token.as_str()));
    }

    #[test]
    fn parses_hls_playlist_key_and_media_uri() {
        let base = reqwest::Url::parse("https://aod.itunes.apple.com/path/prog.m3u8").unwrap();
        let m3u8 = format!(
            "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"data:text/plain;base64,AAAA\",KEYFORMAT=\"{}\"\n#EXT-X-MAP:URI=\"track.mp4\"\n",
            widevine::KEY_FORMAT
        );
        let (media, key) = parse_hls_playlist(&base, &m3u8).unwrap();
        assert_eq!(media.as_str(), "https://aod.itunes.apple.com/path/track.mp4");
        assert_eq!(key.as_deref(), Some("data:text/plain;base64,AAAA"));
    }
}
