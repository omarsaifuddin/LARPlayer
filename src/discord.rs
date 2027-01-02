//! Discord rich presence: "Listening to" the song, with its artist, album and time left.
//! Speaks Discord's local IPC directly (https://discord.com/developers/docs/topics/rpc): a
//! pipe, a handshake, then a SET_ACTIVITY frame whenever the song or its position changes.

use crate::provider::{AlbumId, ArtworkKey, CoverKey, Provider, SourceKind};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The Discord application the presence is shown as, unless settings name another: its name
/// is the app named in "Listening to ...", and its art assets hold the theme icons
/// (`album`, `xmb` for the ribbon, `aero`, from assets/larplayer-*.svg).
pub const DEFAULT_APP_ID: &str = "1582510026080260370";

/// The app id to show as, the song with when it started (None clears the presence), and
/// the song's source, to ask for its cover.
type Update = (String, Option<(Playing, u64)>, Option<Arc<dyn Provider>>);

#[derive(Clone, Debug, PartialEq)]
pub struct Playing {
    pub title: String,
    pub artist: String,
    pub source_kind: Option<SourceKind>,
    pub show_album: bool,
    pub album: String,
    /// Seconds into the song and its length.
    pub position: u64,
    pub duration: u64,
    /// The Discord art asset for the theme: full icon when there's no cover (`large_image`),
    /// and circular badge (`small_art`) on the cover's corner when there is.
    pub art: &'static str,
    pub small_art: &'static str,
    pub album_id: AlbumId,
    pub cover: Option<CoverKey>,
    /// The listener lets their own server's cover links, and so its address, go to Discord.
    pub source_covers: bool,
    /// Without one, look the album up on iTunes.
    pub look_up_cover: bool,
}

/// What was last handed over, and the thread that talks to Discord.
static SHOWN: LazyLock<Mutex<(Option<Update>, Sender<Update>)>> = LazyLock::new(|| {
    let (tx, rx) = channel();
    std::thread::spawn(move || run(rx));
    Mutex::new((None, tx))
});

/// Shows `playing` (None clears it). Cheap to call every frame: only a new song, a seek, or
/// a pause reaches Discord. An empty `app_id` means [`DEFAULT_APP_ID`].
pub fn show(app_id: &str, playing: Option<Playing>, source: Option<Arc<dyn Provider>>) {
    let app_id = match app_id.trim() {
        "" => DEFAULT_APP_ID,
        id => id,
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let mut shown = SHOWN.lock().unwrap();
    // When the song started, by the wall clock: drifts by under a second between frames.
    let next = playing.map(|mut p| {
        let start = now.saturating_sub(p.position);
        p.position = 0;
        (p, start)
    });
    let same = shown.0.as_ref().is_some_and(|(id, _, _)| id == app_id)
        && match (shown.0.as_ref().and_then(|(_, p, _)| p.as_ref()), &next) {
        (Some((a, a_start)), Some((b, b_start))) => {
            a == b && a_start.abs_diff(*b_start) <= 2
        }
        (None, None) => true,
        _ => false,
    };
    if !same {
        let update = (app_id.to_owned(), next, source);
        shown.0 = Some(update.clone());
        let _ = shown.1.send(update);
    }
}

fn run(rx: Receiver<Update>) {
    let mut pipe = None;
    let mut connected_as = String::new();
    let mut latest: Update = Default::default();
    let mut covers = HashMap::new();
    loop {
        // With Discord not running (or not yet), try again every so often with the latest.
        match rx.recv_timeout(Duration::from_secs(15)) {
            Ok(next) => latest = next,
            Err(RecvTimeoutError::Timeout) if pipe.is_some() => continue,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        // Discord takes five updates per 20 seconds: send the newest of whatever came in.
        while let Ok(next) = rx.try_recv() {
            latest = next;
        }
        // Another app id in settings: hang up, and say hello again as that one.
        if latest.0 != connected_as {
            pipe = None;
        }
        // Only once there's a song to show: with the setting off, Discord is never contacted.
        if pipe.is_none() && latest.1.is_some() {
            pipe = connect(&latest.0);
            connected_as = latest.0.clone();
        }
        if let Some(p) = &mut pipe {
            let cover = latest.1.as_ref().and_then(|(p, _)| cover(p, latest.2.as_deref(), &mut covers));
            if set_activity(p, latest.1.as_ref(), cover.as_deref()).is_err() {
                pipe = None;
            }
        }
        std::thread::sleep(Duration::from_secs(4));
    }
}

/// The song's cover address: its source's public link, else iTunes' for the album. Asked
/// once per album and choice of where to look.
fn cover(
    p: &Playing,
    source: Option<&dyn Provider>,
    found: &mut HashMap<(ArtworkKey, bool, bool), String>,
) -> Option<String> {
    let identity = match &p.cover {
        Some(cover) => Some(ArtworkKey::new(&p.album_id, cover)),
        None if !p.album_id.as_str().is_empty() => Some(ArtworkKey::Album(p.album_id.clone())),
        None => None,
    };
    let key = identity.map(|id| (id, p.source_covers, p.look_up_cover));
    if let Some(cached) = key.as_ref().and_then(|k| found.get(k)) {
        return Some(cached.clone());
    }
    let url = source
        .filter(|s| may_link(s.kind(), p.source_covers))
        .and_then(|s| s.public_cover(p.cover.as_ref(), &p.album_id))
        .or_else(|| p.look_up_cover.then(|| itunes_cover(&p.artist, &p.album)).flatten())?;
    if let Some(key) = key {
        found.insert(key, url.clone());
    }
    Some(url)
}

/// Whether `kind`'s own cover links may go to Discord. A server's carry its address, so only
/// when the listener said so.
fn may_link(kind: SourceKind, server_covers: bool) -> bool {
    server_covers || kind != SourceKind::Subsonic
}

/// https://performance-partners.apple.com/search-api: the album whose artist matches.
fn itunes_cover(artist: &str, album: &str) -> Option<String> {
    let found: Value = ureq::get("https://itunes.apple.com/search")
        .query("term", format!("{artist} {album}"))
        .query("entity", "album")
        .query("limit", "10")
        .call()
        .ok()?
        .body_mut()
        .read_json()
        .ok()?;
    let artist = artist.to_lowercase();
    found["results"]
        .as_array()?
        .iter()
        .find(|r| r["artistName"].as_str().is_some_and(|a| a.to_lowercase() == artist))?["artworkUrl100"]
        .as_str()
        .map(|url| url.replace("100x100bb", "512x512bb"))
}

fn activity(p: &Playing, start: u64, cover: Option<&str>) -> Value {
    // Discord takes image addresses up to 256 characters.
    let mut assets = match cover.filter(|c| c.len() <= 256) {
        Some(cover) => json!({
            "large_image": cover, "small_image": p.small_art, "small_text": "LARPlayer",
        }),
        None => json!({ "large_image": p.art }),
    };
    // Discord renders state below the title, then large_text below state.
    let artist = artist_line(&p.artist, p.source_kind);
    let album = p.album.trim();
    let state = if p.show_album && !album.is_empty() && !album.eq_ignore_ascii_case(p.title.trim()) {
        assets["large_text"] = artist.into();
        text(album)
    } else {
        artist
    };
    json!({
        "type": 2, // Listening
        "status_display_type": 2, // "Listening to <song>" in the member list
        "details": text(&p.title),
        "state": state,
        "timestamps": { "start": start * 1000, "end": (start + p.duration) * 1000 },
        "assets": assets,
    })
}

fn set_activity(pipe: &mut Pipe, playing: Option<&(Playing, u64)>, cover: Option<&str>) -> io::Result<()> {
    let activity = playing.map(|(p, start)| activity(p, *start, cover));
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    write_frame(pipe, 1, &json!({
        "cmd": "SET_ACTIVITY",
        "args": { "pid": std::process::id(), "activity": activity },
        "nonce": nonce.to_string(),
    }))?;
    read_frame(pipe).map(drop)
}

fn artist_line(artist: &str, source: Option<SourceKind>) -> String {
    let line = artist.trim();
    let Some(source) = source else {
        return text(line);
    };
    let name = source.name();
    if line.is_empty() {
        return name.to_owned();
    }
    // Keep the service visible even on long artist credits.
    let line: String = line.chars().take(128 - 3 - name.chars().count()).collect();
    format!("{} · {name}", line.trim_end())
}

/// Discord wants 2 to 128 characters.
fn text(s: &str) -> String {
    let s: String = s.chars().take(128).collect();
    format!("{s:<2}")
}

fn connect(app_id: &str) -> Option<Pipe> {
    (0..10).find_map(|n| {
        let mut pipe = open(n).ok()?;
        write_frame(&mut pipe, 0, &json!({ "v": 1, "client_id": app_id })).ok()?;
        // 1 is the READY dispatch; a bad app id gets 2, CLOSE.
        (read_frame(&mut pipe).ok()?.0 == 1).then_some(pipe)
    })
}

#[cfg(windows)]
type Pipe = std::fs::File;

#[cfg(windows)]
fn open(n: u32) -> io::Result<Pipe> {
    std::fs::OpenOptions::new().read(true).write(true).open(format!(r"\\?\pipe\discord-ipc-{n}"))
}

#[cfg(unix)]
type Pipe = std::os::unix::net::UnixStream;

// ponytail: Flatpak and Snap Discord put the socket under app/com.discordapp.Discord or
// snap.discord; add those dirs if someone runs one.
#[cfg(unix)]
fn open(n: u32) -> io::Result<Pipe> {
    let dir = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
        .into_iter()
        .find_map(std::env::var_os)
        .unwrap_or_else(|| "/tmp".into());
    Pipe::connect(std::path::Path::new(&dir).join(format!("discord-ipc-{n}")))
}

/// A frame: opcode and length, little-endian, then the JSON.
fn write_frame(pipe: &mut impl Write, op: u32, body: &Value) -> io::Result<()> {
    let body = body.to_string();
    let mut frame = Vec::with_capacity(8 + body.len());
    frame.extend(op.to_le_bytes());
    frame.extend((body.len() as u32).to_le_bytes());
    frame.extend(body.as_bytes());
    pipe.write_all(&frame)
}

fn read_frame(pipe: &mut impl Read) -> io::Result<(u32, Value)> {
    let mut head = [0; 8];
    pipe.read_exact(&mut head)?;
    let op = u32::from_le_bytes(head[..4].try_into().unwrap());
    let len = u32::from_le_bytes(head[4..].try_into().unwrap()) as usize;
    let mut body = vec![0; len];
    pipe.read_exact(&mut body)?;
    Ok((op, serde_json::from_slice(&body).unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn album_appears_between_title_and_artist_only_when_requested_and_distinct() {
        let mut p = Playing {
            title: "Charlie Charlie Kirky".into(),
            artist: "Randy Diggs".into(),
            album: "Album".into(),
            source_kind: Some(SourceKind::Tidal),
            show_album: false,
            position: 0,
            duration: 96,
            art: "album",
            small_art: "album-circle",
            album_id: AlbumId::new("tidal".into(), "1"),
            cover: None,
            source_covers: false,
            look_up_cover: false,
        };
        for cover in [Some("https://example.com/cover.jpg"), None] {
            for (source, artist) in [(Some(SourceKind::Tidal), "Randy Diggs · Tidal"), (None, "Randy Diggs")] {
                p.source_kind = source;
                p.album = "Album".into();
                p.show_album = true;
                let full = activity(&p, 0, cover);
                assert_eq!(full["details"], p.title);
                assert_eq!(full["state"], "Album");
                assert_eq!(full["assets"]["large_text"], artist);
                assert_eq!(full["assets"]["large_image"], cover.unwrap_or("album"));
                if cover.is_some() {
                    assert_eq!(full["assets"]["small_image"], "album-circle");
                }

                for (enabled, album) in [(false, "Album"), (true, " charlie charlie kirky "), (true, "")] {
                    p.show_album = enabled;
                    p.album = album.into();
                    let compact = activity(&p, 0, cover);
                    assert_eq!(compact["state"], artist);
                    assert!(compact["assets"].get("large_text").is_none());
                }
            }
        }
    }

    #[test]
    fn a_servers_covers_and_itunes_are_opt_in() {
        let settings = crate::config::Settings::default();
        assert!(settings.discord && !settings.discord_covers && !settings.discord_source_covers);
        assert!(!may_link(SourceKind::Subsonic, false) && may_link(SourceKind::Subsonic, true));
        assert!(may_link(SourceKind::Tidal, false));
    }

    #[test]
    fn artist_line_preserves_the_source() {
        assert_eq!(artist_line("", Some(SourceKind::Tidal)), "Tidal");
        let long = artist_line(&"é".repeat(150), Some(SourceKind::YouTube));
        assert_eq!(long.chars().count(), 128);
        assert!(long.ends_with(" · YouTube Music"));
    }

    #[test]
    fn frames_round_trip() {
        let mut buf = vec![];
        write_frame(&mut buf, 1, &json!({ "cmd": "SET_ACTIVITY" })).unwrap();
        assert_eq!(&buf[..4], &1u32.to_le_bytes());
        let (op, body) = read_frame(&mut buf.as_slice()).unwrap();
        assert_eq!((op, body["cmd"].as_str()), (1, Some("SET_ACTIVITY")));
        assert_eq!(text("a"), "a ");
        assert_eq!(text(&"x".repeat(200)).len(), 128);
    }
}




