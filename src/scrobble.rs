//! External scrobbling for ListenBrainz (including compatible self-hosted servers like
//! Maloja / Koito) and Last.fm (Bring Your Own Key).
//!
//! All network calls run on a dedicated background worker thread so playback and UI
//! rendering never block. Failed scrobbles are persisted in `scrobble-queue.json` and
//! retried in batches on the next submission or launch.

use crate::config::{self, ScrobbleSettings};
use crate::provider::{SourceId, Track};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const LISTENBRAINZ_DEFAULT_URL: &str = "https://api.listenbrainz.org";
const LASTFM_ENDPOINT: &str = "https://ws.audioscrobbler.com/2.0/";

pub const LISTENBRAINZ_TOKEN_KEY: &str = "scrobble:listenbrainz-token";
pub const LASTFM_SECRET_KEY: &str = "scrobble:lastfm-secret";
pub const LASTFM_SESSION_KEY: &str = "scrobble:lastfm-session";

const MAX_QUEUED: usize = 500;
const LASTFM_MAX_BATCH: usize = 50;
const LASTFM_MAX_AGE_SECS: u64 = 14 * 24 * 60 * 60;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrobbleItem {
    pub artist: String,
    pub track: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub duration: u32,
    /// Unix timestamp (seconds) when playback of this track started.
    pub timestamp: u64,
}

impl ScrobbleItem {
    pub fn from_track(track: &Track, started_at: u64) -> Self {
        Self {
            artist: track.artist.clone(),
            track: track.title.clone(),
            album: track.album.clone(),
            duration: track.duration,
            timestamp: started_at,
        }
    }
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(12)))
        .user_agent(concat!("LARPlayer/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

// ---------------------------------------------------------------------------
// Secret storage helpers
// ---------------------------------------------------------------------------

pub fn listenbrainz_token() -> Option<String> {
    config::read_app_secret(LISTENBRAINZ_TOKEN_KEY)
}

pub fn save_listenbrainz_token(token: &str) -> Result<()> {
    config::write_app_secret(LISTENBRAINZ_TOKEN_KEY, token.trim())
}

pub fn clear_listenbrainz_token() {
    config::delete_app_secret(LISTENBRAINZ_TOKEN_KEY);
}

pub fn lastfm_secret() -> Option<String> {
    config::read_app_secret(LASTFM_SECRET_KEY)
}

pub fn save_lastfm_secret(secret: &str) -> Result<()> {
    config::write_app_secret(LASTFM_SECRET_KEY, secret.trim())
}

pub fn lastfm_session() -> Option<String> {
    config::read_app_secret(LASTFM_SESSION_KEY)
}

pub fn save_lastfm_session(sk: &str) -> Result<()> {
    config::write_app_secret(LASTFM_SESSION_KEY, sk.trim())
}

pub fn clear_lastfm_secrets() {
    config::delete_app_secret(LASTFM_SESSION_KEY);
    config::delete_app_secret(LASTFM_SECRET_KEY);
}

// ---------------------------------------------------------------------------
// ListenBrainz client
// ---------------------------------------------------------------------------

fn normalize_lb_url(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        LISTENBRAINZ_DEFAULT_URL.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Validates a ListenBrainz user token and returns the associated username.
pub fn validate_listenbrainz(url: &str, token: &str) -> Result<String> {
    let token = token.trim();
    if token.is_empty() {
        bail!("Enter a ListenBrainz user token.");
    }
    let base = normalize_lb_url(url);
    let endpoint = format!("{base}/1/validate-token");
    let resp = http_agent()
        .get(&endpoint)
        .header("Authorization", &format!("Token {token}"))
        .call();
    match resp {
        Ok(mut r) => {
            let body: Value = r.body_mut().read_json().context("invalid ListenBrainz response")?;
            if body.get("valid").and_then(Value::as_bool) == Some(true) {
                let user = body
                    .get("user_name")
                    .and_then(Value::as_str)
                    .unwrap_or("Connected")
                    .to_owned();
                Ok(user)
            } else {
                let msg = body
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Token is not valid");
                bail!("{msg}")
            }
        }
        // Some compatible self-hosted servers (e.g. older Maloja) may not expose validate-token.
        Err(ureq::Error::StatusCode(404)) if base != LISTENBRAINZ_DEFAULT_URL => {
            Ok("Custom server".to_owned())
        }
        Err(e) => Err(e).context("connecting to ListenBrainz"),
    }
}

fn lb_track_metadata(item: &ScrobbleItem) -> Value {
    let mut additional = serde_json::Map::new();
    additional.insert("media_player".into(), json!("LARPlayer"));
    additional.insert("media_player_version".into(), json!(env!("CARGO_PKG_VERSION")));
    if item.duration > 0 {
        additional.insert("duration_ms".into(), json!(u64::from(item.duration) * 1000));
    }
    let mut meta = serde_json::Map::new();
    meta.insert("artist_name".into(), json!(item.artist));
    meta.insert("track_name".into(), json!(item.track));
    if !item.album.is_empty() {
        meta.insert("release_name".into(), json!(item.album));
    }
    meta.insert("additional_info".into(), Value::Object(additional));
    Value::Object(meta)
}

fn lb_now_playing_payload(item: &ScrobbleItem) -> Value {
    json!({
        "listen_type": "playing_now",
        "payload": [{
            "track_metadata": lb_track_metadata(item),
        }]
    })
}

fn lb_listens_payload(items: &[ScrobbleItem]) -> Value {
    let listen_type = if items.len() == 1 { "single" } else { "import" };
    let payload: Vec<Value> = items
        .iter()
        .map(|item| {
            json!({
                "listened_at": item.timestamp,
                "track_metadata": lb_track_metadata(item),
            })
        })
        .collect();
    json!({
        "listen_type": listen_type,
        "payload": payload,
    })
}

fn submit_lb(url: &str, token: &str, body: &Value) -> Result<()> {
    let endpoint = format!("{}/1/submit-listens", normalize_lb_url(url));
    http_agent()
        .post(&endpoint)
        .header("Authorization", &format!("Token {}", token.trim()))
        .send_json(body)
        .context("submitting to ListenBrainz")?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Last.fm (BYOK) client
// ---------------------------------------------------------------------------

/// Computes Last.fm's `api_sig`: MD5 of alphabetically sorted `key + value` pairs
/// (excluding `format` and `callback`) concatenated with `secret`.
pub fn lastfm_sig(params: &BTreeMap<String, String>, secret: &str) -> String {
    let mut raw = String::new();
    for (k, v) in params {
        if k == "format" || k == "callback" {
            continue;
        }
        raw.push_str(k);
        raw.push_str(v);
    }
    raw.push_str(secret);
    format!("{:x}", md5::compute(raw.as_bytes()))
}

fn lastfm_post(mut params: BTreeMap<String, String>, secret: &str) -> Result<Value> {
    let sig = lastfm_sig(&params, secret);
    params.insert("api_sig".into(), sig);
    params.insert("format".into(), "json".into());
    let form: Vec<(&str, &str)> = params
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let mut resp = http_agent()
        .post(LASTFM_ENDPOINT)
        .send_form(form)
        .context("Last.fm request failed")?;
    let body: Value = resp
        .body_mut()
        .read_json()
        .context("invalid Last.fm JSON response")?;
    if let Some(code) = body.get("error").and_then(Value::as_u64) {
        let msg = body
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Last.fm API error");
        bail!("Last.fm error {code}: {msg}");
    }
    Ok(body)
}

/// Step 1 of Last.fm desktop auth: request a one-time token.
pub fn lastfm_get_token(api_key: &str, secret: &str) -> Result<String> {
    let api_key = api_key.trim();
    let secret = secret.trim();
    if api_key.is_empty() || secret.is_empty() {
        bail!("Enter both your Last.fm API key and shared secret.");
    }
    let mut params = BTreeMap::new();
    params.insert("method".into(), "auth.getToken".into());
    params.insert("api_key".into(), api_key.to_owned());
    let body = lastfm_post(params, secret)?;
    body.get("token")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .context("Last.fm did not return an auth token")
}

/// Step 2 of Last.fm desktop auth: URL to open in the user's browser.
pub fn lastfm_auth_url(api_key: &str, token: &str) -> String {
    format!(
        "https://www.last.fm/api/auth/?api_key={}&token={}",
        api_key.trim(),
        token.trim()
    )
}

/// Step 3 of Last.fm desktop auth: exchange the approved token for `(session_key, username)`.
pub fn lastfm_get_session(api_key: &str, secret: &str, token: &str) -> Result<(String, String)> {
    let mut params = BTreeMap::new();
    params.insert("method".into(), "auth.getSession".into());
    params.insert("api_key".into(), api_key.trim().to_owned());
    params.insert("token".into(), token.trim().to_owned());
    let body = lastfm_post(params, secret.trim())?;
    let session = body
        .get("session")
        .context("Last.fm did not return a session (did you approve in the browser?)")?;
    let sk = session
        .get("key")
        .and_then(Value::as_str)
        .context("missing Last.fm session key")?
        .to_owned();
    let user = session
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Last.fm")
        .to_owned();
    Ok((sk, user))
}

fn lastfm_batch_params(
    api_key: &str,
    sk: &str,
    items: &[ScrobbleItem],
) -> BTreeMap<String, String> {
    let mut params = BTreeMap::new();
    params.insert("method".into(), "track.scrobble".into());
    params.insert("api_key".into(), api_key.to_owned());
    params.insert("sk".into(), sk.to_owned());
    for (i, item) in items.iter().take(LASTFM_MAX_BATCH).enumerate() {
        params.insert(format!("artist[{i}]"), item.artist.clone());
        params.insert(format!("track[{i}]"), item.track.clone());
        params.insert(format!("timestamp[{i}]"), item.timestamp.to_string());
        if !item.album.is_empty() {
            params.insert(format!("album[{i}]"), item.album.clone());
        }
        if item.duration > 0 {
            params.insert(format!("duration[{i}]"), item.duration.to_string());
        }
    }
    params
}

fn submit_lastfm_now_playing(api_key: &str, secret: &str, sk: &str, item: &ScrobbleItem) -> Result<()> {
    let mut params = BTreeMap::new();
    params.insert("method".into(), "track.updateNowPlaying".into());
    params.insert("api_key".into(), api_key.to_owned());
    params.insert("sk".into(), sk.to_owned());
    params.insert("artist".into(), item.artist.clone());
    params.insert("track".into(), item.track.clone());
    if !item.album.is_empty() {
        params.insert("album".into(), item.album.clone());
    }
    if item.duration > 0 {
        params.insert("duration".into(), item.duration.to_string());
    }
    lastfm_post(params, secret)?;
    Ok(())
}

fn submit_lastfm_love(
    api_key: &str,
    secret: &str,
    sk: &str,
    artist: &str,
    track: &str,
    loved: bool,
) -> Result<()> {
    let mut params = BTreeMap::new();
    params.insert(
        "method".into(),
        if loved { "track.love" } else { "track.unlove" }.into(),
    );
    params.insert("api_key".into(), api_key.to_owned());
    params.insert("sk".into(), sk.to_owned());
    params.insert("artist".into(), artist.to_owned());
    params.insert("track".into(), track.to_owned());
    lastfm_post(params, secret)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Persistent offline retry queue
// ---------------------------------------------------------------------------

#[derive(Default, Serialize, Deserialize)]
struct PendingQueue {
    #[serde(default)]
    listenbrainz: Vec<ScrobbleItem>,
    #[serde(default)]
    lastfm: Vec<ScrobbleItem>,
}

impl PendingQueue {
    fn path() -> PathBuf {
        config::dir().join("scrobble-queue.json")
    }

    fn load_from(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save_to(&self, path: &Path) {
        if self.listenbrainz.is_empty() && self.lastfm.is_empty() {
            let _ = std::fs::remove_file(path);
            return;
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(self) {
            let _ = config::replace(path, &bytes);
        }
    }

    fn push_lb(&mut self, item: ScrobbleItem) {
        self.listenbrainz.push(item);
        if self.listenbrainz.len() > MAX_QUEUED {
            let excess = self.listenbrainz.len() - MAX_QUEUED;
            self.listenbrainz.drain(0..excess);
        }
    }

    fn push_lastfm(&mut self, item: ScrobbleItem) {
        self.lastfm.push(item);
        if self.lastfm.len() > MAX_QUEUED {
            let excess = self.lastfm.len() - MAX_QUEUED;
            self.lastfm.drain(0..excess);
        }
    }

    fn prune_expired_lastfm(&mut self, now: u64) {
        let cutoff = now.saturating_sub(LASTFM_MAX_AGE_SECS);
        self.lastfm.retain(|item| item.timestamp >= cutoff);
    }
}

// ---------------------------------------------------------------------------
// Background worker
// ---------------------------------------------------------------------------

enum Job {
    NowPlaying {
        settings: ScrobbleSettings,
        item: ScrobbleItem,
    },
    Submit {
        settings: ScrobbleSettings,
        item: ScrobbleItem,
    },
    Love {
        settings: ScrobbleSettings,
        artist: String,
        track: String,
        loved: bool,
    },
    Flush {
        settings: ScrobbleSettings,
    },
}

static WORKER: LazyLock<Sender<Job>> = LazyLock::new(|| {
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("larplayer-scrobble".into())
        .spawn(move || {
            let queue_path = PendingQueue::path();
            let mut pending = PendingQueue::load_from(&queue_path);
            for job in rx {
                match job {
                    Job::NowPlaying { settings, item } => {
                        if settings.listenbrainz.enabled
                            && let Some(token) = listenbrainz_token()
                        {
                            let body = lb_now_playing_payload(&item);
                            if let Err(e) = submit_lb(&settings.listenbrainz.url, &token, &body) {
                                eprintln!("scrobble: ListenBrainz now playing failed: {e:#}");
                            }
                        }
                        if settings.lastfm.enabled
                            && !settings.lastfm.api_key.trim().is_empty()
                            && let (Some(secret), Some(sk)) = (lastfm_secret(), lastfm_session())
                        {
                            if let Err(e) = submit_lastfm_now_playing(
                                settings.lastfm.api_key.trim(),
                                &secret,
                                &sk,
                                &item,
                            ) {
                                eprintln!("scrobble: Last.fm now playing failed: {e:#}");
                            }
                        }
                    }
                    Job::Submit { settings, item } => {
                        if settings.listenbrainz.enabled {
                            pending.push_lb(item.clone());
                        }
                        if settings.lastfm.enabled {
                            pending.push_lastfm(item);
                        }
                        flush_pending(&settings, &mut pending);
                        pending.save_to(&queue_path);
                    }
                    Job::Love {
                        settings,
                        artist,
                        track,
                        loved,
                    } => {
                        if settings.lastfm.enabled
                            && settings.lastfm.love_sync
                            && !settings.lastfm.api_key.trim().is_empty()
                            && let (Some(secret), Some(sk)) = (lastfm_secret(), lastfm_session())
                        {
                            if let Err(e) = submit_lastfm_love(
                                settings.lastfm.api_key.trim(),
                                &secret,
                                &sk,
                                &artist,
                                &track,
                                loved,
                            ) {
                                eprintln!("scrobble: Last.fm love sync failed: {e:#}");
                            }
                        }
                    }
                    Job::Flush { settings } => {
                        if !pending.listenbrainz.is_empty() || !pending.lastfm.is_empty() {
                            flush_pending(&settings, &mut pending);
                            pending.save_to(&queue_path);
                        }
                    }
                }
            }
        })
        .expect("spawn scrobble worker");
    tx
});

fn flush_pending(settings: &ScrobbleSettings, pending: &mut PendingQueue) {
    if settings.listenbrainz.enabled
        && !pending.listenbrainz.is_empty()
        && let Some(token) = listenbrainz_token()
    {
        while !pending.listenbrainz.is_empty() {
            let take = pending.listenbrainz.len().min(50);
            let body = lb_listens_payload(&pending.listenbrainz[..take]);
            match submit_lb(&settings.listenbrainz.url, &token, &body) {
                Ok(()) => {
                    pending.listenbrainz.drain(0..take);
                }
                Err(e) => {
                    eprintln!("scrobble: ListenBrainz submit failed (queued {}): {e:#}", pending.listenbrainz.len());
                    break;
                }
            }
        }
    }

    pending.prune_expired_lastfm(now_unix());
    if settings.lastfm.enabled
        && !pending.lastfm.is_empty()
        && !settings.lastfm.api_key.trim().is_empty()
        && let (Some(secret), Some(sk)) = (lastfm_secret(), lastfm_session())
    {
        let api_key = settings.lastfm.api_key.trim();
        while !pending.lastfm.is_empty() {
            let take = pending.lastfm.len().min(LASTFM_MAX_BATCH);
            let params = lastfm_batch_params(api_key, &sk, &pending.lastfm[..take]);
            match lastfm_post(params, &secret) {
                Ok(_) => {
                    pending.lastfm.drain(0..take);
                }
                Err(e) => {
                    eprintln!("scrobble: Last.fm submit failed (queued {}): {e:#}", pending.lastfm.len());
                    break;
                }
            }
        }
    }
}

/// Sends a "Now Playing" notification for `track` if external scrobbling is enabled for its source.
pub fn now_playing(settings: &ScrobbleSettings, track: &Track) {
    if !settings.any_enabled() || !settings.allows_source(track.id.source()) {
        return;
    }
    let _ = WORKER.send(Job::NowPlaying {
        settings: settings.clone(),
        item: ScrobbleItem::from_track(track, now_unix()),
    });
}

/// Submits a completed listen for `track` (with the wall-clock timestamp when playback began).
pub fn submit(settings: &ScrobbleSettings, track: &Track, started_at: u64) {
    if !settings.any_enabled() || !settings.allows_source(track.id.source()) {
        return;
    }
    let _ = WORKER.send(Job::Submit {
        settings: settings.clone(),
        item: ScrobbleItem::from_track(track, started_at),
    });
}

/// Syncs a track's loved/unloved state to Last.fm when enabled.
pub fn love(settings: &ScrobbleSettings, source: &SourceId, artist: &str, track: &str, loved: bool) {
    if !settings.lastfm.enabled
        || !settings.lastfm.love_sync
        || !settings.allows_source(source)
    {
        return;
    }
    let _ = WORKER.send(Job::Love {
        settings: settings.clone(),
        artist: artist.to_owned(),
        track: track.to_owned(),
        loved,
    });
}

/// Flushes any offline-queued scrobbles in the background.
pub fn flush(settings: &ScrobbleSettings) {
    if !settings.any_enabled() {
        return;
    }
    let _ = WORKER.send(Job::Flush {
        settings: settings.clone(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lastfm_sig_sorts_keys_and_ignores_format() {
        let mut params = BTreeMap::new();
        params.insert("method".into(), "auth.getToken".into());
        params.insert("api_key".into(), "key123".into());
        params.insert("format".into(), "json".into());
        let sig = lastfm_sig(&params, "secret456");
        let expected = format!("{:x}", md5::compute(b"api_keykey123methodauth.getTokensecret456"));
        assert_eq!(sig, expected);
    }

    #[test]
    fn listenbrainz_payload_formats_now_playing_single_and_batch() {
        let item = ScrobbleItem {
            artist: "North Relay".into(),
            track: "Quiet Frequency".into(),
            album: "Night Signal".into(),
            duration: 272,
            timestamp: 1_700_000_000,
        };
        let np = lb_now_playing_payload(&item);
        assert_eq!(np["listen_type"], "playing_now");
        assert_eq!(np["payload"][0]["track_metadata"]["artist_name"], "North Relay");
        assert_eq!(np["payload"][0]["track_metadata"]["additional_info"]["duration_ms"], 272_000);

        let single = lb_listens_payload(std::slice::from_ref(&item));
        assert_eq!(single["listen_type"], "single");
        assert_eq!(single["payload"][0]["listened_at"], 1_700_000_000);

        let batch = lb_listens_payload(&[item.clone(), item]);
        assert_eq!(batch["listen_type"], "import");
        assert_eq!(batch["payload"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn lastfm_batch_params_index_multiple_tracks() {
        let a = ScrobbleItem {
            artist: "A".into(),
            track: "One".into(),
            album: "Alb".into(),
            duration: 180,
            timestamp: 1000,
        };
        let b = ScrobbleItem {
            artist: "B".into(),
            track: "Two".into(),
            album: String::new(),
            duration: 0,
            timestamp: 2000,
        };
        let p = lastfm_batch_params("k", "s", &[a, b]);
        assert_eq!(p["artist[0]"], "A");
        assert_eq!(p["album[0]"], "Alb");
        assert_eq!(p["duration[0]"], "180");
        assert_eq!(p["artist[1]"], "B");
        assert!(!p.contains_key("album[1]"));
        assert!(!p.contains_key("duration[1]"));
    }

    #[test]
    fn offline_queue_round_trips_and_prunes_old_lastfm() {
        let root = std::env::temp_dir().join(format!("larplayer-scrobble-{}", fastrand::u64(..)));
        let path = root.join("scrobble-queue.json");
        let mut q = PendingQueue::default();
        let old = ScrobbleItem {
            artist: "Old".into(),
            track: "Track".into(),
            album: String::new(),
            duration: 120,
            timestamp: 100,
        };
        let fresh = ScrobbleItem {
            artist: "New".into(),
            track: "Track".into(),
            album: String::new(),
            duration: 120,
            timestamp: 2_000_000,
        };
        q.push_lb(old.clone());
        q.push_lastfm(old);
        q.push_lastfm(fresh.clone());
        q.save_to(&path);

        let mut loaded = PendingQueue::load_from(&path);
        assert_eq!(loaded.listenbrainz.len(), 1);
        assert_eq!(loaded.lastfm.len(), 2);
        loaded.prune_expired_lastfm(2_000_100);
        assert_eq!(loaded.lastfm, vec![fresh]);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn source_exclusion_allows_all_by_default() {
        let mut s = ScrobbleSettings::default();
        let id = SourceId::new("subsonic-12345678");
        assert!(s.allows_source(&id));
        s.excluded_sources.push(id.clone());
        assert!(!s.allows_source(&id));
    }
}
