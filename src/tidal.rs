//! Tidal: the device-code sign-in a TV app uses, the account's saved library, and
//! lossless playback.
//!
//! Blocking like the rest of LARPlayer's clients. Tracks are asked for at LOSSLESS. Tidal
//! serves one as a single file or as DASH segments, and as AAC where it grants no FLAC.

mod library;
mod manifest;

use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use self::manifest::Manifest;
use crate::config::SourceConfig;
use crate::provider::{
    Album as NeutralAlbum, AlbumId, AlbumList, Artist as NeutralArtist, ArtistId, Credit, AudioStream,
    CoverKey, Genre as NeutralGenre, ItemRef, LibraryShape, Provider, SearchResults, SourceId,
    SourceKind, Track as NeutralTrack, TrackId,
};

const DEVICE_URL: &str = "https://auth.tidal.com/v1/oauth2/device_authorization";
const TOKEN_URL: &str = "https://auth.tidal.com/v1/oauth2/token";
const API: &str = "https://api.tidal.com/v1";
pub const SERVER: &str = "https://api.tidal.com";
const CLIENT_VERSION: &str = "2025.7.16";
const SCOPE: &str = "r_usr w_usr w_sub";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// The TV/car client the device flow is open to.
const DEVICE_CLIENT: (&str, &str) = (
    "fX2JxdmntZWK0ixT",
    "1Nn9AfDAjxrgJFJbKNWLeAyKGVGmINuXPPLHVXAvxAg=",
);
/// The Android app client, which Tidal serves FLAC at every tier.
const APP_CLIENT: (&str, &str) = (
    "6BDSRdpK9hqEBTgU",
    "xeuPmY7nbpZ9IIbLAcQ93shka1VNheUAqN6IcszjTG8=",
);
const PAGE: usize = 100;
const FAVORITES_PAGE: usize = 1000;
const EXPIRY_MARGIN: u64 = 300;
/// The OAuth errors that mean the token or the client was refused, rather than the request
/// failing. Only these give up on a session.
const REFUSALS: [&str; 3] = ["invalid_grant", "invalid_client", "unauthorized_client"];
/// The sub-statuses of a 401 that are about the token. Any other, such as 4005 for a track
/// Tidal will not play here, is about the one thing asked for.
const TOKEN_TROUBLE: [u64; 4] = [6004, 11001, 11002, 11003];
/// The sub-status for something the account's plan doesn't include (tidal-sdk-web's
/// `PEContentNotAvailableForSubscription`).
const NOT_IN_PLAN: u64 = 4033;
/// A free account hears this for every song, a paid one for the few its plan leaves out.
const PLAN_REFUSAL: &str = "your Tidal plan doesn't include this song in full";

/// One Tidal sign-in, as it is kept in the Keychain.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Credentials {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: u64,
    pub user_id: String,
    pub country_code: String,
    #[serde(default)]
    pub lane: Lane,
}

/// Which client the session renews as, which decides what quality Tidal serves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lane {
    #[default]
    Device,
    App,
    Refused,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct User {
    user_id: u64,
    country_code: Option<String>,
}

/// A token answer. OAuth's own fields are snake_case, unlike the rest of Tidal's API.
#[derive(Deserialize)]
struct Token {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: u64,
    user: Option<User>,
    user_id: Option<u64>,
}

#[derive(Default, Deserialize)]
struct Refusal {
    #[serde(default)]
    error: String,
    #[serde(default)]
    sub_status: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    device_code: String,
    user_code: String,
    verification_uri: Option<String>,
    verification_uri_complete: Option<String>,
    expires_in: u64,
    interval: Option<u64>,
}

/// The code the listener approves, and what to show them.
pub struct DeviceAuth {
    device_code: String,
    expires_in: u64,
    interval: Option<u64>,
    pub code: String,
    pub url: String,
    pub open: String,
}

/// A finished Tidal sign-in, ready to be stored.
pub struct Session {
    pub credentials: Credentials,
    pub username: String,
    /// The listener's name, when the account has one: `username` is an email address, and a
    /// private relay one for an Apple sign-in.
    pub display_name: Option<String>,
}

/// Starts the device flow and returns the code to show.
pub fn begin_auth() -> Result<DeviceAuth> {
    let agent = agent()?;
    let response = agent
        .post(DEVICE_URL)
        .config()
        .http_status_as_error(false)
        .build()
        .send_form([("client_id", DEVICE_CLIENT.0), ("scope", SCOPE)])
        .context("cannot reach Tidal to start the sign-in")?;
    if !response.status().is_success() {
        bail!("Tidal refused to start the sign-in ({})", response.status());
    }
    let device: Device = response.into_body().read_json()?;
    let url = device
        .verification_uri
        .as_deref()
        .map(|url| url.trim_start_matches("https://").to_owned())
        .unwrap_or_else(|| "link.tidal.com".to_owned());
    let open = device
        .verification_uri_complete
        .clone()
        .unwrap_or_else(|| format!("https://link.tidal.com/{}", device.user_code));
    let open = if open.starts_with("http") {
        open
    } else {
        format!("https://{open}")
    };
    Ok(DeviceAuth {
        device_code: device.device_code,
        expires_in: device.expires_in,
        interval: device.interval,
        code: device.user_code,
        url,
        open,
    })
}

/// Waits for the listener to approve the code, then upgrades the session so it is served FLAC.
pub fn poll_auth(device: &DeviceAuth, cancelled: &std::sync::atomic::AtomicBool) -> Result<Session> {
    let agent = agent()?;
    let mut interval = Duration::from_secs(device.interval.unwrap_or(5).max(1));
    let deadline = Instant::now() + Duration::from_secs(device.expires_in);
    loop {
        if Instant::now() >= deadline {
            bail!("the Tidal sign-in code expired");
        }
        std::thread::sleep(interval);
        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
            bail!("Tidal sign-in cancelled");
        }
        let sent = agent
            .post(TOKEN_URL)
            .config()
            .http_status_as_error(false)
            .build()
            .send_form([
                ("client_id", DEVICE_CLIENT.0),
                ("client_secret", DEVICE_CLIENT.1),
                ("device_code", device.device_code.as_str()),
                ("grant_type", DEVICE_GRANT),
                ("scope", SCOPE),
            ]);
        let response = match sent {
            Ok(response) => response,
            Err(error) => {
                eprintln!("tidal: cannot poll the sign-in, trying again: {error}");
                continue;
            }
        };
        let status = response.status();
        if status.is_success() {
            let token: Token = response.into_body().read_json().context(
                "cannot read the Tidal sign-in approval, so the code has to be approved again",
            )?;
            let credentials = credentials_from(token, None)?;
            let credentials = open_session(&agent, credentials)?;
            let (username, display_name) = account(&agent, &credentials);
            return Ok(Session {
                username: username.unwrap_or_else(|| credentials.user_id.clone()),
                display_name,
                credentials,
            });
        }
        let refusal: Refusal = response.into_body().read_json().unwrap_or_default();
        match refusal.error.as_str() {
            "authorization_pending" => {}
            // A busy or failing Tidal names no error, and is given more room too.
            "slow_down" | "" => interval += Duration::from_secs(5),
            "expired_token" => bail!("the Tidal sign-in code expired"),
            "access_denied" => bail!("the Tidal sign-in was refused"),
            other => bail!(
                "Tidal refused the sign-in: {other} ({})",
                refusal.sub_status.unwrap_or_default()
            ),
        }
    }
}

fn agent() -> Result<ureq::Agent> {
    Ok(ureq::Agent::config_builder()
        // The sizing workers can all leave a reusable connection to the same CDN host.
        .max_idle_connections_per_host(SIZERS)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .into())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn credentials_from(token: Token, previous: Option<&Credentials>) -> Result<Credentials> {
    let user_id = token
        .user
        .as_ref()
        .map(|user| user.user_id)
        .or(token.user_id)
        .map(|id| id.to_string())
        .or_else(|| previous.map(|p| p.user_id.clone()))
        .context("Tidal named no account for the session")?;
    let country_code = token
        .user
        .as_ref()
        .and_then(|user| user.country_code.clone())
        .or_else(|| previous.map(|p| p.country_code.clone()))
        .unwrap_or_else(|| "US".to_owned());
    let refresh_token = token
        .refresh_token
        .or_else(|| previous.map(|p| p.refresh_token.clone()))
        .context("Tidal handed out no refresh token")?;
    Ok(Credentials {
        access_token: token.access_token,
        refresh_token,
        expires_at: now() + token.expires_in,
        user_id,
        country_code,
        lane: previous.map_or(Lane::Device, |p| p.lane),
    })
}

/// Tidal refused the credentials, rather than failing on the way.
#[derive(Debug)]
struct Refused;

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tidal refused the session, sign in again")
    }
}

impl std::error::Error for Refused {}

/// Tidal is down, busy or slow, which says nothing about the credentials.
#[derive(Debug)]
struct Unavailable;

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tidal is unavailable for now")
    }
}

impl std::error::Error for Unavailable {}

fn refused(error: &anyhow::Error) -> bool {
    error.is::<Refused>()
}

/// Whether a renewal failed on the way, so the same client is worth asking again later.
fn retryable(error: &anyhow::Error) -> bool {
    error.is::<Unavailable>() || error.is::<ureq::Error>()
}

fn renew_as(agent: &ureq::Agent, stale: &Credentials, client: (&str, &str)) -> Result<Credentials> {
    let response = agent
        .post(TOKEN_URL)
        .config()
        .http_status_as_error(false)
        .build()
        .send_form([
            ("client_id", client.0),
            ("client_secret", client.1),
            ("refresh_token", stale.refresh_token.as_str()),
            ("grant_type", "refresh_token"),
            ("scope", SCOPE),
        ])
        .context("cannot reach Tidal to renew the session")?;
    let status = response.status();
    if !status.is_success() {
        let refusal: Refusal = response.into_body().read_json().unwrap_or_default();
        let reason = format!(
            "Tidal would not renew the session: {} ({status}, {})",
            refusal.error,
            refusal.sub_status.unwrap_or_default()
        );
        if REFUSALS.contains(&refusal.error.as_str()) {
            return Err(anyhow::Error::new(Refused).context(reason));
        }
        if status.is_server_error() || matches!(status.as_u16(), 408 | 429) {
            return Err(anyhow::Error::new(Unavailable).context(reason));
        }
        bail!(reason);
    }
    let token: Token = response
        .into_body()
        .read_json()
        .context("cannot read the renewed Tidal session")?;
    credentials_from(token, Some(stale))
}

/// Renews as the app client unless Tidal has refused the session there. A refusal falls back to
/// the device client for good, and any other answer for this renewal only. The session keeps
/// the country it was opened in, since a renewal names the account's home country instead.
fn renew(agent: &ureq::Agent, stale: &Credentials) -> Result<Credentials> {
    let (renewed, lane) = match stale.lane {
        Lane::Refused => (renew_as(agent, stale, DEVICE_CLIENT)?, Lane::Refused),
        Lane::App | Lane::Device => match renew_as(agent, stale, APP_CLIENT) {
            Ok(renewed) => (renewed, Lane::App),
            Err(error) if refused(&error) => {
                (renew_as(agent, stale, DEVICE_CLIENT)?, Lane::Refused)
            }
            Err(error) if stale.lane == Lane::Device || !retryable(&error) => {
                (renew_as(agent, stale, DEVICE_CLIENT)?, Lane::Device)
            }
            Err(error) => return Err(error),
        },
    };
    Ok(Credentials {
        lane,
        country_code: stale.country_code.clone(),
        ..renewed
    })
}

/// Opens a fresh device sign-in's session, moved to the app client so it is served FLAC. When
/// Tidal refuses it there, the sign-in carries on as the device client.
fn open_session(agent: &ureq::Agent, device: Credentials) -> Result<Credentials> {
    let lane = match renew_as(agent, &device, APP_CLIENT) {
        Ok(upgraded) => {
            let upgraded = Credentials {
                lane: Lane::App,
                ..upgraded
            };
            match session(agent, upgraded) {
                Err(error) if refused(&error) => {
                    eprintln!("tidal: the app client session was refused: {error:#}");
                    Lane::Refused
                }
                opened => return opened,
            }
        }
        Err(error) => {
            eprintln!("tidal: cannot move the session to the app client yet: {error:#}");
            if refused(&error) {
                Lane::Refused
            } else {
                Lane::Device
            }
        }
    };
    session(agent, Credentials { lane, ..device })
}

fn session(agent: &ureq::Agent, mut credentials: Credentials) -> Result<Credentials> {
    let response = api_get(agent, &credentials, "/sessions")?;
    let status = response.status();
    if status.as_u16() == 401 {
        return Err(Refused.into());
    }
    if !status.is_success() {
        bail!("Tidal refused the new session ({status})");
    }
    let value: Value = response
        .into_body()
        .read_json()
        .context("cannot read the Tidal session")?;
    if let Some(country) = value.get("countryCode").and_then(Value::as_str) {
        credentials.country_code = country.to_owned();
    }
    Ok(credentials)
}

/// The account's username and the listener's name, each when Tidal gives one.
fn account(agent: &ureq::Agent, credentials: &Credentials) -> (Option<String>, Option<String>) {
    let value: Value = api_get(
        agent,
        credentials,
        &format!("/users/{}", credentials.user_id),
    )
    .ok()
    .filter(|response| response.status().is_success())
    .and_then(|response| response.into_body().read_json().ok())
    .unwrap_or_default();
    names(&value)
}

fn names(user: &Value) -> (Option<String>, Option<String>) {
    let filled = |key| text(user, key).map(str::trim).filter(|t| !t.is_empty());
    let full = [filled("firstName"), filled("lastName")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    let display = filled("profileName")
        .map(str::to_owned)
        .or_else(|| (!full.is_empty()).then_some(full));
    (filled("username").map(str::to_owned), display)
}

/// What every API call carries. A refusal comes back as a response, for its body to be read.
fn signed<B>(
    request: ureq::RequestBuilder<B>,
    token: &str,
    country: &str,
) -> ureq::RequestBuilder<B> {
    request
        .header("Authorization", format!("Bearer {token}"))
        .header("x-tidal-client-version", CLIENT_VERSION)
        .query("countryCode", country)
        .config()
        .http_status_as_error(false)
        .build()
}

fn api_get(
    agent: &ureq::Agent,
    credentials: &Credentials,
    path: &str,
) -> Result<ureq::http::Response<ureq::Body>> {
    Ok(signed(
        agent.get(format!("{API}{path}")),
        &credentials.access_token,
        &credentials.country_code,
    )
    .call()?)
}

/// One configured Tidal account behind the app's provider contract.
pub struct TidalProvider {
    id: SourceId,
    name: String,
    client: TidalClient,
}

impl TidalProvider {
    pub fn new(config: &SourceConfig, secret: String) -> Result<Self> {
        let credentials: Credentials =
            serde_json::from_str(&secret).context("reading the Tidal credentials")?;
        Ok(Self {
            id: config.id.clone(),
            name: config.name(),
            client: TidalClient {
                agent: agent()?,
                config: config.clone(),
                credentials: Mutex::new(credentials),
            },
        })
    }
}

struct TidalClient {
    agent: ureq::Agent,
    config: SourceConfig,
    credentials: Mutex<Credentials>,
}

impl TidalClient {
    fn user_id(&self) -> String {
        self.credentials.lock().unwrap().user_id.clone()
    }

    /// The access token, renewed first when it is about to run out or is the one Tidal just
    /// `rejected`. `demote` moves an app client session to the device client for good.
    fn access_token(&self, rejected: Option<&str>, demote: bool) -> Result<String> {
        let mut credentials = self.credentials.lock().unwrap();
        let demote = demote && credentials.lane == Lane::App;
        if !demote
            && credentials.expires_at > now() + EXPIRY_MARGIN
            && rejected != Some(credentials.access_token.as_str())
        {
            return Ok(credentials.access_token.clone());
        }
        let mut target = credentials.clone();
        if demote {
            target.lane = Lane::Refused;
        }
        let renewed = renew(&self.agent, &target)?;
        if let Ok(secret) = serde_json::to_string(&renewed)
            && let Err(error) = self.config.rotate_secret(|old| {
                serde_json::from_str::<Credentials>(old).is_ok_and(|saved| {
                    saved.user_id == credentials.user_id
                        && saved.access_token == credentials.access_token
                        && saved.refresh_token == credentials.refresh_token
                })
            }, &secret)
        {
            eprintln!("tidal: cannot keep the renewed session: {error:#}");
        }
        *credentials = renewed;
        Ok(credentials.access_token.clone())
    }

    /// One call, answered once it succeeds. A 401 about the token renews it and asks again,
    /// then once more as the device client. A 401 about one resource leaves the token alone.
    fn exchange(
        &self,
        path: &str,
        send: impl Fn(&str, &str) -> Result<ureq::http::Response<ureq::Body>>,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        let mut rejected: Option<String> = None;
        let mut demoted = false;
        loop {
            let token = self.access_token(rejected.as_deref(), demoted)?;
            let country = self.credentials.lock().unwrap().country_code.clone();
            let response = send(&token, &country)?;
            let status = response.status();
            if status.is_success() {
                return Ok(response);
            }
            let refusal: Value = response.into_body().read_json().unwrap_or_default();
            let sub_status = number(&refusal, "subStatus").unwrap_or(0);
            if status.as_u16() == 401 && (sub_status == 0 || TOKEN_TROUBLE.contains(&sub_status)) {
                if rejected.is_none() {
                    rejected = Some(token);
                    continue;
                }
                if !demoted && self.credentials.lock().unwrap().lane == Lane::App {
                    demoted = true;
                    rejected = Some(token);
                    continue;
                }
                return Err(Refused.into());
            }
            if sub_status == NOT_IN_PLAN {
                bail!(PLAN_REFUSAL);
            }
            let message = text(&refusal, "userMessage").unwrap_or("no reason given");
            // The reason first: the player bar has room for little more.
            bail!(
                "{message} (Tidal {}/{sub_status} for {path})",
                status.as_u16()
            );
        }
    }

    fn get_with_etag(&self, path: &str, query: &[(&str, String)]) -> Result<(Value, Option<String>)> {
        let response = self.exchange(path, |token, country| {
            let mut request = signed(self.agent.get(format!("{API}{path}")), token, country);
            for (key, value) in query {
                request = request.query(*key, value.as_str());
            }
            Ok(request.call()?)
        })?;
        let etag = response
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let value = response
            .into_body()
            .read_json()
            .with_context(|| format!("cannot read the Tidal answer for {path}"))?;
        Ok((value, etag))
    }

    fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        Ok(self.get_with_etag(path, query)?.0)
    }

    fn post_form_with_etag(
        &self,
        path: &str,
        form: &[(&str, &str)],
        etag: Option<&str>,
    ) -> Result<Value> {
        let response = self.exchange(path, |token, country| {
            let mut request = signed(self.agent.post(format!("{API}{path}")), token, country);
            if let Some(etag) = etag {
                request = request.header("If-None-Match", etag);
            }
            Ok(request.send_form(form.iter().copied())?)
        })?;
        let text = response.into_body().read_to_string().unwrap_or_default();
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text)
            .with_context(|| format!("cannot read the Tidal answer for {path}"))
    }

    fn post_form(&self, path: &str, form: &[(&str, &str)]) -> Result<()> {
        self.post_form_with_etag(path, form, None).map(|_| ())
    }

    fn delete_with_etag(&self, path: &str, etag: Option<&str>) -> Result<()> {
        self.exchange(path, |token, country| {
            let mut request = signed(self.agent.delete(format!("{API}{path}")), token, country);
            if let Some(etag) = etag {
                request = request.header("If-None-Match", etag);
            }
            Ok(request.call()?)
        })?;
        Ok(())
    }

    fn delete(&self, path: &str) -> Result<()> {
        self.delete_with_etag(path, None)
    }

    /// Pages a listing until it runs out, with `limit` rows a request.
    fn all(&self, path: &str, limit: usize, extra: &[(&str, &str)]) -> Result<Vec<Value>> {
        let mut rows = Vec::new();
        for _ in 0..100 {
            let offset = rows.len().to_string();
            let limit_text = limit.to_string();
            let mut query: Vec<(&str, String)> = extra
                .iter()
                .map(|(key, value)| (*key, (*value).to_owned()))
                .collect();
            query.push(("limit", limit_text));
            query.push(("offset", offset));
            let page = self.get(path, &query)?;
            let items = items(&page);
            let count = items.len();
            rows.extend(items.iter().cloned());
            if count < limit {
                break;
            }
        }
        Ok(rows)
    }

    /// The bytes a playback answer's manifest names, arriving.
    fn play(&self, mime: &str, encoded: &str) -> Result<AudioStream> {
        match Manifest::read(mime, encoded)? {
            Manifest::File { url, codec } => {
                let response = media(&self.agent, &url, None)?;
                let length = response.body().content_length();
                let agent = self.agent.clone();
                Ok(AudioStream {
                    length,
                    format: format_hint(&codec),
                    body: Box::new(response.into_body().into_reader()),
                    // Without this, opening an MP4 file and seeking wait for the whole download.
                    reopen: Some(Arc::new(move |at| {
                        let response = media(&agent, &url, Some(at))?;
                        Ok(Box::new(response.into_body().into_reader()) as Box<dyn Read + Send>)
                    })),
                    live: false,
                })
            }
            Manifest::Segments {
                init,
                media: urls,
                starts,
                ..
            } => {
                let mut head = media(&self.agent, &init, None)?.into_body().read_to_vec()?;
                set_duration(&mut head, ending(&starts));
                let parts = Parts {
                    agent: self.agent.clone(),
                    sizes: sizes(&self.agent, &urls)
                        .inspect_err(|error| eprintln!("tidal: cannot size the track: {error:#}"))
                        .ok()
                        .map(Arc::new),
                    head: Arc::new(head),
                    urls: Arc::new(urls),
                };
                Ok(AudioStream {
                    length: parts.length(),
                    format: "mp4".to_owned(),
                    body: Box::new(parts.from(0)?),
                    // Without sizes there's no length, and a track with none doesn't reopen.
                    reopen: Some(Arc::new(move |at| {
                        Ok(Box::new(parts.from(at)?) as Box<dyn Read + Send>)
                    })),
                    live: false,
                })
            }
        }
    }
}

/// Asks Tidal's media server for a file, from byte `at` on when it is given.
fn media(
    agent: &ureq::Agent,
    url: &str,
    at: Option<u64>,
) -> Result<ureq::http::Response<ureq::Body>> {
    let mut request = agent.get(url).config().http_status_as_error(false).build();
    if let Some(at) = at {
        request = request.header("Range", format!("bytes={at}-"));
    }
    let response = request.call()?;
    let status = response.status();
    if !status.is_success() || (at.is_some() && status.as_u16() != 206) {
        bail!("Tidal's media server answered {status}");
    }
    Ok(response)
}

/// How many segments are asked for their size at once.
const SIZERS: usize = 8;

/// How long each segment is, from the total a one-byte range request answers with.
fn sizes(agent: &ureq::Agent, urls: &[String]) -> Result<Vec<u64>> {
    let size = |url: &String| -> Result<u64> {
        let response = agent
            .get(url)
            .header("Range", "bytes=0-0")
            .config()
            .timeout_global(Some(Duration::from_secs(10)))
            .build()
            .call()?;
        let total = response
            .headers()
            .get("content-range")
            .and_then(|range| range.to_str().ok()?.rsplit_once('/')?.1.parse().ok())
            .context("Tidal's media server gave no segment size")?;
        // Reading the one-byte range to EOF lets ureq return the connection to its pool.
        if response.status().as_u16() == 206 {
            let _ = response.into_body().with_config().limit(1).read_to_vec();
        }
        Ok(total)
    };
    std::thread::scope(|scope| {
        let share = urls.len().div_ceil(SIZERS).max(1);
        let workers: Vec<_> = urls
            .chunks(share)
            .map(|urls| scope.spawn(move || urls.iter().map(size).collect::<Result<Vec<_>>>()))
            .collect();
        let mut all = Vec::with_capacity(urls.len());
        for worker in workers {
            all.extend(worker.join().expect("sizing doesn't panic")?);
        }
        Ok(all)
    })
}

/// About where a track ends: its last segment taken to be as long as the one before.
fn ending(starts: &[Duration]) -> Duration {
    match starts {
        [.., before, last] => *last + last.saturating_sub(*before),
        _ => Duration::from_secs(60),
    }
}

/// Writes the track's length into an init segment that says 0, as fragmented files do. The
/// decoder takes that for the end, and every seek would land on the start.
fn set_duration(init: &mut [u8], length: Duration) {
    let Some(at) = init.windows(4).position(|name| name == b"mdhd") else {
        return;
    };
    // After the name: version and flags, then created and modified, timescale, duration, the
    // times and duration being twice as wide in version 1.
    let wide = init.get(at + 4) == Some(&1);
    let scale = at + if wide { 24 } else { 16 };
    let Some(ticks) = init
        .get(scale..scale + 4)
        .and_then(|bytes| Some(u32::from_be_bytes(bytes.try_into().ok()?)))
        .map(|scale| (length.as_secs_f64() * f64::from(scale)) as u64)
    else {
        return;
    };
    let ticks = ticks.to_be_bytes();
    let ticks = if wide { &ticks[..] } else { &ticks[4..] };
    if let Some(duration) = init.get_mut(scale + 4..scale + 4 + ticks.len())
        && duration.iter().all(|byte| *byte == 0)
    {
        duration.copy_from_slice(ticks);
    }
}

/// A DASH track's init segment and media segments, read one after another as one file.
#[derive(Clone)]
struct Parts {
    agent: ureq::Agent,
    head: Arc<Vec<u8>>,
    urls: Arc<Vec<String>>,
    /// Each media segment's length, when the server told.
    sizes: Option<Arc<Vec<u64>>>,
}

impl Parts {
    fn length(&self) -> Option<u64> {
        let sizes = self.sizes.as_ref()?;
        Some(self.head.len() as u64 + sizes.iter().sum::<u64>())
    }

    /// The file from byte `at` on.
    fn from(&self, at: u64) -> Result<Segments> {
        let head = self.head.len() as u64;
        if at < head || self.sizes.is_none() {
            let mut start = std::io::Cursor::new(self.head.to_vec());
            start.set_position(at);
            return Ok(Segments {
                parts: self.clone(),
                next: 0,
                current: Some(Box::new(start)),
            });
        }
        let (mut next, mut into) = (0, at - head);
        for size in self.sizes.iter().flat_map(|sizes| sizes.iter()) {
            if into < *size {
                break;
            }
            into -= size;
            next += 1;
        }
        let mut segments = Segments {
            parts: self.clone(),
            next,
            current: None,
        };
        segments.advance(Some(into).filter(|into| *into > 0))?;
        Ok(segments)
    }
}

struct Segments {
    parts: Parts,
    /// The media segment to open next.
    next: usize,
    current: Option<Box<dyn Read + Send>>,
}

impl Segments {
    /// Opens the next segment, from byte `at` of it. False once there are none left.
    fn advance(&mut self, at: Option<u64>) -> Result<bool> {
        let Some(url) = self.parts.urls.get(self.next) else {
            return Ok(false);
        };
        // A connection can drop between segments, so one is asked for twice before giving up.
        let response =
            media(&self.parts.agent, url, at).or_else(|_| media(&self.parts.agent, url, at))?;
        self.current = Some(Box::new(response.into_body().into_reader()));
        self.next += 1;
        Ok(true)
    }
}

impl Read for Segments {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if let Some(current) = &mut self.current {
                let read = current.read(buf)?;
                if read > 0 {
                    return Ok(read);
                }
                self.current = None;
            }
            if !self.advance(None).map_err(std::io::Error::other)? {
                return Ok(0);
            }
        }
    }
}

impl Provider for TidalProvider {
    fn has_playlists(&self) -> bool {
        true
    }

    fn can_add_to_playlists(&self) -> bool {
        true
    }

    fn playlists(&self) -> Result<Vec<crate::provider::Playlist>> {
        library::playlists(self)
    }

    fn playlist(
        &self,
        id: &crate::provider::PlaylistId,
    ) -> Result<(crate::provider::Playlist, Vec<NeutralTrack>)> {
        library::open(self, id)
    }

    fn create_playlist(
        &self,
        name: &str,
        songs: &[TrackId],
    ) -> Result<crate::provider::PlaylistId> {
        library::create_playlist(self, name, songs)
    }

    fn update_playlist(
        &self,
        id: &crate::provider::PlaylistId,
        name: Option<&str>,
        add: &[TrackId],
    ) -> Result<()> {
        library::update_playlist(self, id, name, add)
    }

    fn remove_playlist_entry(
        &self,
        id: &crate::provider::PlaylistId,
        row: &crate::provider::PlaylistRemoval,
    ) -> Result<()> {
        library::remove_playlist_entry(self, id, row)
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
        library::reorder_playlist(self, id, from, to)
    }

    fn delete_playlist(&self, id: &crate::provider::PlaylistId) -> Result<()> {
        library::delete_playlist(self, id)
    }

    fn has_home(&self) -> bool {
        true
    }

    fn home(&self, sink: &mut dyn FnMut(crate::provider::HomeFeed)) -> Result<()> {
        library::home(self, sink)
    }

    fn id(&self) -> &SourceId {
        &self.id
    }

    fn kind(&self) -> SourceKind {
        SourceKind::Tidal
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
        self.client.get("/sessions", &[]).map(|_| ())
    }

    fn albums(&self, which: AlbumList) -> Result<Vec<NeutralAlbum>> {
        let user = self.client.user_id();
        let path = format!("/users/{user}/favorites/albums");
        let rows = self.client.all(
            &path,
            FAVORITES_PAGE,
            &[("order", "DATE"), ("orderDirection", "DESC")],
        )?;
        let mut albums: Vec<NeutralAlbum> =
            rows.iter().filter_map(|row| album(row, &self.id)).collect();
        if which == AlbumList::Random {
            fastrand::shuffle(&mut albums);
        }
        Ok(albums)
    }

    fn album(&self, id: &AlbumId) -> Result<(NeutralAlbum, Vec<NeutralTrack>)> {
        let value = self.client.get(&format!("/albums/{}", id.id), &[])?;
        let album = album(&value, &self.id)
            .with_context(|| format!("cannot read the Tidal album {}", id.id))?;
        let rows = self
            .client
            .all(&format!("/albums/{}/tracks", id.id), PAGE, &[])?;
        let tracks = rows
            .iter()
            .filter_map(|row| track(row, &self.id, Some(&value)))
            .collect();
        Ok((album, tracks))
    }

    fn artists(&self) -> Result<Vec<NeutralArtist>> {
        let user = self.client.user_id();
        let path = format!("/users/{user}/favorites/artists");
        let rows = self.client.all(
            &path,
            FAVORITES_PAGE,
            &[("order", "DATE"), ("orderDirection", "DESC")],
        )?;
        Ok(rows
            .iter()
            .filter_map(|row| artist(row, &self.id))
            .collect())
    }

    fn artist_albums(&self, id: &ArtistId) -> Result<Vec<NeutralAlbum>> {
        let path = format!("/artists/{}/albums", id.id);
        let mut rows = self.client.all(&path, PAGE, &[])?;
        // Tidal lists EPs and singles apart from albums.
        rows.extend(self.client.all(&path, PAGE, &[("filter", "EPSANDSINGLES")])?);
        Ok(rows.iter().filter_map(|row| album(row, &self.id)).collect())
    }

    fn genres(&self) -> Result<Vec<NeutralGenre>> {
        // A saved library has no genre pages; the sidebar hides them by shape.
        Ok(Vec::new())
    }

    fn search(&self, query: &str) -> Result<SearchResults> {
        let value = self.client.get(
            "/search",
            &[
                ("query", query.to_owned()),
                ("types", "TRACKS,ALBUMS,ARTISTS".to_owned()),
                ("limit", "50".to_owned()),
            ],
        )?;
        let albums = value
            .get("albums")
            .and_then(|section| section.get("items"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| album(item, &self.id))
                    .collect()
            })
            .unwrap_or_default();
        let tracks = value
            .get("tracks")
            .and_then(|section| section.get("items"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| track(item, &self.id, None))
                    .collect()
            })
            .unwrap_or_default();
        let artists = value
            .get("artists")
            .and_then(|section| section.get("items"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| artist(item, &self.id))
                    .collect()
            })
            .unwrap_or_default();
        Ok(SearchResults { artists, albums, tracks, videos: Vec::new() })
    }

    fn starred(&self) -> Result<SearchResults> {
        let user = self.client.user_id();
        let rows = self.client.all(
            &format!("/users/{user}/favorites/tracks"),
            FAVORITES_PAGE,
            &[("order", "DATE"), ("orderDirection", "DESC")],
        )?;
        let tracks = rows
            .iter()
            .filter_map(|row| track(row, &self.id, None))
            .collect();
        Ok(SearchResults {
            artists: Vec::new(),
            // Saved albums have their own library page.
            albums: Vec::new(),
            tracks,
            videos: Vec::new(),
        })
    }

    fn set_rating(&self, _album: &AlbumId, _rating: u8) -> Result<()> {
        bail!("Tidal has no album ratings")
    }

    fn set_starred(&self, item: ItemRef<'_>, on: bool) -> Result<()> {
        let user = self.client.user_id();
        let (kind, field, id) = match item {
            ItemRef::Track(id) => ("tracks", "trackIds", id.as_str()),
            ItemRef::Album(id) => ("albums", "albumIds", id.as_str()),
        };
        let path = format!("/users/{user}/favorites/{kind}");
        if on {
            self.client.post_form(&path, &[(field, id)])
        } else {
            self.client.delete(&format!("{path}/{id}"))
        }
    }

    fn scrobble(&self, _track: &TrackId, _submission: bool) -> Result<()> {
        // Tidal has no scrobble endpoint; listens still count locally.
        Ok(())
    }

    /// The key is the image's URL on Tidal's public image server.
    fn public_cover(&self, cover: Option<&CoverKey>, _album: &AlbumId) -> Option<String> {
        cover.map(|c| c.id.clone())
    }

    fn cover(&self, cover: &CoverKey, _size: u32) -> Result<Vec<u8>> {
        let response = media(&self.client.agent, &cover.id, None)?;
        Ok(response
            .into_body()
            .with_config()
            .limit(64 << 20)
            .read_to_vec()?)
    }

    fn audio(&self, track: &NeutralTrack) -> Result<AudioStream> {
        let value = self.client.get(
            &format!("/tracks/{}/playbackinfopostpaywall", track.id.as_str()),
            &[
                ("audioquality", "LOSSLESS".to_owned()),
                ("playbackmode", "STREAM".to_owned()),
                ("assetpresentation", "FULL".to_owned()),
            ],
        )?;
        if text(&value, "assetPresentation") == Some("PREVIEW") {
            bail!(PLAN_REFUSAL);
        }
        self.client.play(
            text(&value, "manifestMimeType").unwrap_or_default(),
            text(&value, "manifest").context("Tidal sent no manifest")?,
        )
    }
}

fn format_hint(codecs: &str) -> String {
    let codecs = codecs.to_ascii_lowercase();
    if codecs.contains("flac") || codecs.is_empty() {
        "flac".to_owned()
    } else if codecs.contains("mp4a") || codecs.contains("aac") {
        "mp4".to_owned()
    } else if codecs.contains("mp3") {
        "mp3".to_owned()
    } else {
        "mp4".to_owned()
    }
}

fn items(page: &Value) -> &[Value] {
    page.get("items")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn unwrap_item(value: &Value) -> &Value {
    value
        .get("item")
        .filter(|item| item.is_object())
        .unwrap_or(value)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn number(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(|value| {
        value
            .as_u64()
            .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
    })
}

fn id_of(value: &Value) -> Option<String> {
    value.get("id").and_then(|id| {
        id.as_u64()
            .map(|id| id.to_string())
            .or_else(|| id.as_str().map(str::to_owned))
    })
}

fn image(uuid: Option<&str>, size: u32) -> Option<String> {
    let uuid = uuid?;
    if uuid.starts_with("https://") {
        return Some(uuid.to_owned());
    }
    Some(format!(
        "https://resources.tidal.com/images/{}/{size}x{size}.jpg",
        uuid.replace('-', "/")
    ))
}

fn album(value: &Value, source: &SourceId) -> Option<NeutralAlbum> {
    let wrapper = value;
    let value = unwrap_item(value);
    let id = id_of(value)?;
    let title = text(value, "title")?;
    let artist = value
        .get("artist")
        .and_then(|artist| text(artist, "name"))
        .or_else(|| {
            value
                .get("artists")
                .and_then(Value::as_array)
                .and_then(|artists| artists.first())
                .and_then(|artist| text(artist, "name"))
        })
        .unwrap_or_default()
        .to_owned();
    let cover = text(value, "cover")
        .and_then(|uuid| image(Some(uuid), 640))
        .map(|url| CoverKey::new(source.clone(), url));
    Some(NeutralAlbum {
        credits: credits(value, source),
        id: AlbumId::new(source.clone(), id),
        name: title.to_owned(),
        artist,
        year: text(value, "releaseDate")
            .and_then(|date| date.get(..4))
            .and_then(|year| year.parse().ok()),
        song_count: number(value, "numberOfTracks").unwrap_or(0) as u32,
        duration: number(value, "duration").unwrap_or(0) as u32,
        cover,
        starred: text(wrapper, "created").map(str::to_owned),
        user_rating: 0,
        disc_titles: Vec::new(),
        genre: None,
    })
}

/// Who a song or album is by: Tidal's list of them, or the one it names.
fn credits(value: &Value, source: &SourceId) -> Vec<Credit> {
    let several = value.get("artists").and_then(Value::as_array).filter(|list| !list.is_empty());
    let artists: Vec<&Value> = several.map_or_else(|| value.get("artist").into_iter().collect(), |list| list.iter().collect());
    artists
        .into_iter()
        .filter_map(|artist| Some(Credit {
            id: ArtistId::new(source.clone(), id_of(artist)?),
            name: text(artist, "name")?.to_owned(),
        }))
        .collect()
}

fn artist(value: &Value, source: &SourceId) -> Option<NeutralArtist> {
    let value = unwrap_item(value);
    let id = id_of(value)?;
    let name = text(value, "name")?.to_owned();
    let cover = text(value, "picture")
        .or_else(|| text(value, "selectedAlbumCoverFallback"))
        .and_then(|uuid| image(Some(uuid), 320))
        .map(|url| CoverKey::new(source.clone(), url));
    Some(NeutralArtist {
        id: ArtistId::new(source.clone(), id),
        name,
        album_count: number(value, "albumCount").unwrap_or(0) as u32,
        cover,
    })
}

fn track(value: &Value, source: &SourceId, album_context: Option<&Value>) -> Option<NeutralTrack> {
    let wrapper = value;
    let value = unwrap_item(value);
    if value.get("type").and_then(Value::as_str) == Some("video")
        || value.get("type").and_then(Value::as_str) == Some("Music Video")
    {
        return None;
    }
    let id = id_of(value)?;
    let mut title = text(value, "title")?.to_owned();
    if let Some(version) = text(value, "version")
        && !title.contains(version)
    {
        title = format!("{title} ({version})");
    }
    let album_value = value
        .get("album")
        .filter(|album| album.is_object())
        .or(album_context);
    let album_title = album_value
        .and_then(|album| text(album, "title"))
        .unwrap_or_default()
        .to_owned();
    let album_id = album_value.and_then(id_of).unwrap_or_default();
    let artist = value
        .get("artist")
        .and_then(|artist| text(artist, "name"))
        .or_else(|| {
            value
                .get("artists")
                .and_then(Value::as_array)
                .and_then(|artists| artists.first())
                .and_then(|artist| text(artist, "name"))
        })
        .unwrap_or_default()
        .to_owned();
    let cover = album_value
        .and_then(|album| text(album, "cover"))
        .or_else(|| text(value, "cover"))
        .and_then(|uuid| image(Some(uuid), 640))
        .map(|url| CoverKey::new(source.clone(), url));
    Some(NeutralTrack {
        credits: credits(value, source),
        id: TrackId::new(source.clone(), id),
        title,
        artist,
        album: album_title,
        track: number(value, "trackNumber").map(|number| number as u32),
        disc_number: number(value, "volumeNumber").map(|number| number as u32),
        duration: number(value, "duration").unwrap_or(0) as u32,
        cover,
        album_id: AlbumId::new(source.clone(), album_id),
        starred: text(wrapper, "created").map(str::to_owned),
        playlist_entry: None,
        location: None,
        format: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tidal's media server, near enough: files by path, with ranges. The first request for a
    /// whole file stalls for good after `stall` bytes.
    fn serve(files: Vec<(String, Vec<u8>)>, stall: Option<usize>) -> String {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                let (mut out, files) = (connection.unwrap(), files.clone());
                std::thread::spawn(move || {
                    let mut lines = BufReader::new(out.try_clone().unwrap()).lines();
                    let path = lines.next().unwrap().unwrap();
                    let path = path.split(' ').nth(1).unwrap().to_owned();
                    let from = lines
                        .map_while(|line| line.ok().filter(|line| !line.is_empty()))
                        .find_map(|line| {
                            let line = line.to_ascii_lowercase();
                            let (from, to) = line.strip_prefix("range: bytes=")?.split_once('-')?;
                            let to = to.parse::<usize>().map_or(usize::MAX, |to| to + 1);
                            Some((from.parse::<usize>().ok()?, to))
                        });
                    let data = &files.iter().find(|(name, _)| *name == path).unwrap().1;
                    let (status, body) = match from {
                        Some((from, to)) => {
                            ("206 Partial Content", &data[from..to.min(data.len())])
                        }
                        None => ("200 OK", &data[..]),
                    };
                    let (length, total) = (body.len(), data.len());
                    write!(
                        out,
                        "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nContent-Range: bytes 0-0/{total}\r\nConnection: close\r\n\r\n"
                    )
                    .unwrap();
                    match stall.filter(|_| from.is_none()) {
                        Some(stall) => {
                            out.write_all(&body[..stall]).unwrap();
                            std::thread::sleep(Duration::from_secs(3600));
                        }
                        None => out.write_all(body).unwrap(),
                    }
                });
            }
        });
        base
    }

    fn client() -> TidalClient {
        TidalClient {
            agent: agent().unwrap(),
            config: SourceConfig::new(SourceKind::Tidal, SERVER, "test", false),
            credentials: Mutex::new(stored()),
        }
    }

    fn encode(manifest: &str) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(manifest)
    }

    /// Runs `work`, failing rather than hanging when it waits on a download that never ends.
    fn promptly<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || sender.send(work()).ok());
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("playback waited for the whole download")
    }

    #[test]
    fn an_aac_file_starts_before_it_has_all_arrived() {
        // Made as long as a song by an empty box, which opening the file has to look past.
        let mut data = include_bytes!("../tests/fixtures/silence.m4a").to_vec();
        let arrived = data.len();
        data.extend_from_slice(&(4u32 << 20).to_be_bytes());
        data.extend_from_slice(b"free");
        data.resize(arrived + (4 << 20), 0);
        let base = serve(vec![("/a.mp4".into(), data)], Some(arrived + (256 << 10)));
        let manifest = encode(&format!(
            r#"{{"codecs":"mp4a.40.2","encryptionType":"NONE","urls":["{base}/a.mp4"]}}"#
        ));
        let samples = promptly(move || {
            let audio = client()
                .play("application/vnd.tidal.bts", &manifest)
                .unwrap();
            crate::stream::decoder(audio).unwrap().take(1000).count()
        });
        assert_eq!(samples, 1000);
    }

    #[test]
    fn a_segmented_track_plays_through_and_seeks_both_ways() {
        use rodio::Source as _;
        let file = include_bytes!("../tests/fixtures/tone-fragmented.mp4");
        // Each media segment starts at its `moof` box, whose length comes before the name.
        let mut cuts: Vec<usize> = file
            .windows(4)
            .enumerate()
            .filter(|(_, name)| name == b"moof")
            .map(|(at, _)| at - 4)
            .collect();
        let count = cuts.len();
        assert!(count >= 3);
        cuts.insert(0, 0);
        cuts.push(file.len());
        let files = cuts
            .windows(2)
            .enumerate()
            .map(|(n, cut)| (format!("/{n}.mp4"), file[cut[0]..cut[1]].to_vec()))
            .collect();
        let base = serve(files, None);
        let manifest = encode(&format!(
            r#"<MPD mediaPresentationDuration="PT6S"><Period><AdaptationSet>
            <Representation id="0" codecs="mp4a.40.2" bandwidth="48000">
            <SegmentTemplate timescale="1" initialization="{base}/0.mp4"
              media="{base}/$Number$.mp4" startNumber="1">
            <SegmentTimeline><S d="2" r="{}"/></SegmentTimeline></SegmentTemplate>
            </Representation></AdaptationSet></Period></MPD>"#,
            count - 1
        ));
        let (whole, ahead, back) = promptly(move || {
            let open = || {
                let audio = client().play("application/dash+xml", &manifest).unwrap();
                crate::stream::decoder(audio).unwrap()
            };
            let after = |seeks: &[u64]| {
                let mut track = open();
                for at in seeks {
                    track.try_seek(Duration::from_secs(*at)).unwrap();
                    assert!(track.by_ref().take(4410).any(|s| s.abs() > 0.01));
                }
                track.count() + if seeks.is_empty() { 0 } else { 4410 }
            };
            (after(&[]), after(&[4]), after(&[5, 1]))
        });
        let seconds = |samples: usize| samples as f32 / 44_100.;
        assert!((seconds(whole) - 6.).abs() < 0.2, "{}", seconds(whole));
        assert!((seconds(ahead) - 2.).abs() < 0.2, "{}", seconds(ahead));
        assert!((seconds(back) - 5.).abs() < 0.2, "{}", seconds(back));
    }

    #[test]
    fn segment_sizes_share_a_few_connections() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::{TcpListener, TcpStream};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        const SEGMENTS: usize = 60;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let opened = connections.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let server = std::thread::spawn(move || {
            for connection in listener.incoming() {
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                opened.fetch_add(1, Ordering::SeqCst);
                let mut out = connection.unwrap();
                std::thread::spawn(move || {
                    // One answer for each request, for as long as the client keeps asking.
                    for line in BufReader::new(out.try_clone().unwrap()).lines() {
                        let Ok(line) = line else { return };
                        let answer = "HTTP/1.1 206 Partial Content\r\nContent-Length: 1\r\nContent-Range: bytes 0-0/1234\r\n\r\nx";
                        if line.is_empty() && out.write_all(answer.as_bytes()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let urls: Vec<String> = (0..SEGMENTS).map(|n| format!("http://{address}/{n}.mp4")).collect();
        let found = promptly(move || sizes(&agent().unwrap(), &urls).unwrap());
        stop.store(true, Ordering::SeqCst);
        TcpStream::connect(address).unwrap();
        server.join().unwrap();
        assert_eq!(found, [1234; SEGMENTS]);
        let connections = connections.load(Ordering::SeqCst);
        assert!(connections <= SIZERS, "{connections} connections for {SEGMENTS} segments");
    }

    #[test]
    fn a_protected_track_is_refused() {
        let manifest = encode(r#"{"codecs":"flac","encryptionType":"OLD_AES","urls":["x"]}"#);
        let refused = client().play("application/vnd.tidal.bts", &manifest);
        assert!(refused.err().unwrap().to_string().contains("encrypted"));
    }

    #[test]
    fn format_hints_follow_the_codecs() {
        assert_eq!(format_hint("flac"), "flac");
        assert_eq!(format_hint("mp4a.40.2"), "mp4");
        assert_eq!(format_hint(""), "flac");
    }

    #[test]
    fn reads_token_credentials() {
        let token: Token = serde_json::from_value(serde_json::json!({
            "scope": "r_usr w_usr w_sub", "token_type": "Bearer", "clientName": "TV",
            "access_token": "a", "refresh_token": "r", "expires_in": 3600, "user_id": 7,
            "user": {"userId": 7, "countryCode": "GB", "username": "a@privaterelay.appleid.com"}
        }))
        .unwrap();
        let credentials = credentials_from(token, None).unwrap();
        assert_eq!(credentials.user_id, "7");
        assert_eq!(credentials.refresh_token, "r");
        assert_eq!(credentials.country_code, "GB");
        assert_eq!(credentials.lane, Lane::Device);
    }

    fn stored() -> Credentials {
        Credentials {
            access_token: "a".into(),
            refresh_token: "r".into(),
            expires_at: u64::MAX,
            user_id: "7".into(),
            country_code: "GB".into(),
            lane: Lane::App,
        }
    }

    #[test]
    fn a_renewal_keeps_what_it_leaves_out() {
        let token: Token =
            serde_json::from_value(serde_json::json!({"access_token": "b", "expires_in": 3600}))
                .unwrap();
        let renewed = credentials_from(token, Some(&stored())).unwrap();
        assert_eq!(renewed.access_token, "b");
        assert_eq!(renewed.refresh_token, "r");
        assert_eq!(renewed.user_id, "7");
        assert_eq!(renewed.lane, Lane::App);
    }

    #[test]
    fn renewal_failures_are_told_apart_through_their_context() {
        let gone = anyhow::Error::new(Refused).context("invalid_grant");
        assert!(refused(&gone) && !retryable(&gone));
        let busy = anyhow::Error::new(Unavailable).context("503");
        assert!(retryable(&busy) && !refused(&busy));
        let offline =
            anyhow::Error::new(ureq::Error::ConnectionFailed).context("cannot reach Tidal");
        assert!(retryable(&offline) && !refused(&offline));
    }

    #[test]
    fn a_401_about_one_track_does_not_renew_the_session() {
        let client = client();
        let calls = std::cell::Cell::new(0);
        let error = client
            .exchange("/tracks/1", |token, country| {
                assert_eq!((token, country), ("a", "GB"));
                calls.set(calls.get() + 1);
                Ok(ureq::http::Response::builder()
                    .status(401)
                    .body(ureq::Body::builder().data(
                        r#"{"status":401,"subStatus":4005,"userMessage":"Asset is not ready"}"#,
                    ))
                    .unwrap())
            })
            .unwrap_err();
        assert_eq!(calls.get(), 1);
        assert!(error.to_string().contains("Asset is not ready"));
    }

    #[test]
    fn only_a_refusal_over_the_plan_blames_the_plan() {
        for (sub_status, plan) in [(4033, true), (4032, false), (4005, false)] {
            let refusal = format!(r#"{{"status":403,"subStatus":{sub_status},"userMessage":"No"}}"#);
            let error = client()
                .exchange("/tracks/1", |_, _| {
                    Ok(ureq::http::Response::builder()
                        .status(403)
                        .body(ureq::Body::builder().data(refusal.clone()))
                        .unwrap())
                })
                .unwrap_err();
            assert_eq!(error.to_string() == PLAN_REFUSAL, plan, "{sub_status}: {error}");
        }
    }

    #[test]
    fn an_account_shows_its_name_over_its_email() {
        let relay = serde_json::json!({
            "username": "x@privaterelay.appleid.com", "firstName": "Sam", "lastName": null
        });
        assert_eq!(
            names(&relay),
            (
                Some("x@privaterelay.appleid.com".into()),
                Some("Sam".into())
            )
        );
        assert_eq!(names(&Value::Null), (None, None));
    }

    /// `cargo test -- --ignored` reaches Tidal and prints a code to approve.
    #[test]
    #[ignore]
    fn live_begin_auth_reaches_tidal() {
        let device = begin_auth().unwrap();
        assert!(!device.code.is_empty());
        println!("open {} and enter {}", device.open, device.code);
    }

    #[test]
    fn maps_a_track_with_its_album() {
        let value = serde_json::json!({
            "id": 42, "title": "Song", "duration": 180, "trackNumber": 2, "volumeNumber": 1,
            "artist": {"id": 7, "name": "Artist"},
            "album": {"id": 9, "title": "Album", "cover": "1111-2222-3333-4444"}
        });
        let source = SourceId::new("tidal-1");
        let track = track(&value, &source, None).unwrap();
        assert_eq!(track.id, TrackId::new(source.clone(), "42"));
        assert_eq!(track.album_id, AlbumId::new(source, "9"));
        assert_eq!(track.title, "Song");
        assert_eq!(track.disc_number, Some(1));
        assert!(track.cover.is_some());
    }

    #[test]
    fn maps_favorite_wrappers() {
        let value = serde_json::json!({
            "created": "2026-01-01T00:00:00.000+0000",
            "item": {"id": 5, "title": "Saved", "artists": [{"name": "Someone"}]}
        });
        let source = SourceId::new("tidal-1");
        let track = track(&value, &source, None).unwrap();
        assert_eq!(
            track.starred.as_deref(),
            Some("2026-01-01T00:00:00.000+0000")
        );
        assert_eq!(track.artist, "Someone");
    }
}
