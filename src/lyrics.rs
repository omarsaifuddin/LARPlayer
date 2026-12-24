//! A song's lyrics: its lines and, when they're synced, when each is sung. They come from
//! the song's own source (an OpenSubsonic server, a local file's `.lrc` or tags), else from
//! LRCLIB, a free open lyrics database.

use anyhow::Result;
use serde::Deserialize;
use std::time::Duration;

use crate::provider::Track;

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// When it's sung; zero for lyrics that aren't synced.
    pub at: Duration,
    /// Empty for a gap between verses.
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Lyrics {
    pub lines: Vec<Line>,
    pub synced: bool,
}

impl Lyrics {
    /// The line being sung `at` into the song: the last to have started.
    pub fn current(&self, at: Duration) -> Option<usize> {
        if !self.synced {
            return None;
        }
        self.lines.iter().rposition(|line| line.at <= at)
    }

    /// When the line after `ix` starts, if one does.
    pub fn next_start(&self, ix: Option<usize>) -> Option<Duration> {
        self.synced.then(|| self.lines.get(ix.map_or(0, |i| i + 1)).map(|l| l.at)).flatten()
    }

    /// Lines a source gave already split, sorted if they're synced; nothing if they're all
    /// blank.
    pub fn from_lines(mut lines: Vec<Line>, synced: bool) -> Option<Self> {
        if synced {
            lines.sort_by_key(|l| l.at);
        }
        Self { lines, synced }.nonempty()
    }

    fn nonempty(self) -> Option<Self> {
        self.lines.iter().any(|l| !l.text.trim().is_empty()).then_some(self)
    }
}

/// LRC text (`[mm:ss.xx] line`, several stamps to a line allowed, `[offset:ms]` honoured,
/// other tags dropped), or plain text when there are no time stamps.
pub fn parse(text: &str) -> Option<Lyrics> {
    let mut offset = 0i64;
    let mut timed: Vec<(i64, String)> = Vec::new();
    let mut plain: Vec<String> = Vec::new();
    for raw in text.lines() {
        let mut rest = raw.trim();
        let mut stamps = Vec::new();
        while let Some(tag) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            let (inside, after) = tag;
            if let Some(ms) = stamp(inside) {
                stamps.push(ms);
            } else if let Some(value) = inside.strip_prefix("offset:") {
                offset = value.trim().parse().unwrap_or(0);
            } else if !inside.contains(':') {
                break; // not a tag: a line that starts with a bracket
            }
            rest = after.trim_start();
        }
        let words = strip_word_stamps(rest);
        if stamps.is_empty() {
            plain.push(words);
        } else {
            timed.extend(stamps.into_iter().map(|ms| (ms, words.clone())));
        }
    }
    if !timed.is_empty() {
        timed.sort_by_key(|(ms, _)| *ms);
        // A positive offset shows the lines sooner.
        let lines = timed
            .into_iter()
            .map(|(ms, text)| Line { at: Duration::from_millis((ms - offset).max(0) as u64), text })
            .collect();
        return Lyrics { lines, synced: true }.nonempty();
    }
    // Plain: trim blank lines at either end and runs of them inside.
    let mut lines: Vec<Line> = Vec::new();
    for text in plain {
        let blank = text.trim().is_empty();
        if blank && lines.last().is_none_or(|l| l.text.is_empty()) {
            continue;
        }
        lines.push(Line { at: Duration::ZERO, text: if blank { String::new() } else { text } });
    }
    while lines.last().is_some_and(|l| l.text.is_empty()) {
        lines.pop();
    }
    Lyrics { lines, synced: false }.nonempty()
}

/// `mm:ss`, `mm:ss.xx` or `mm:ss.xxx` as milliseconds.
fn stamp(tag: &str) -> Option<i64> {
    let (min, sec) = tag.split_once(':')?;
    let min: i64 = min.trim().parse().ok()?;
    let (whole, frac) = sec.split_once(['.', ':']).unwrap_or((sec, ""));
    let whole: i64 = whole.trim().parse().ok()?;
    if !frac.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let frac = match frac.len() {
        0 => 0,
        1 => frac.parse::<i64>().ok()? * 100,
        2 => frac.parse::<i64>().ok()? * 10,
        _ => frac[..3].parse().ok()?,
    };
    Some(min * 60_000 + whole * 1000 + frac)
}

/// Enhanced LRC's per-word stamps (`<mm:ss.xx>`) taken out of a line.
fn strip_word_stamps(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        match rest[open..].find('>') {
            Some(close) if stamp(&rest[open + 1..open + close]).is_some() => {
                out.push_str(&rest[..open]);
                rest = &rest[open + close + 1..];
            }
            _ => {
                out.push_str(&rest[..=open]);
                rest = &rest[open + 1..];
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrclibHit {
    synced_lyrics: Option<String>,
    plain_lyrics: Option<String>,
    #[serde(default)]
    instrumental: bool,
    duration: Option<f64>,
}

impl LrclibHit {
    fn lyrics(&self) -> Option<Lyrics> {
        if self.instrumental {
            return None;
        }
        self.synced_lyrics.as_deref().and_then(parse).or_else(|| self.plain_lyrics.as_deref().and_then(parse))
    }
}

/// `track`'s lyrics from LRCLIB (lrclib.net): an exact match on artist, title, album and
/// length, else the best search hit within a few seconds of its length, synced first.
/// Only the song's artist, title, album and length are sent.
pub fn lrclib(track: &Track) -> Result<Option<Lyrics>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(12)))
        .http_status_as_error(false)
        .build()
        .into();
    const AGENT: &str = "LARPlayer music player";
    let duration = track.duration.to_string();
    let mut response = agent
        .get("https://lrclib.net/api/get")
        .header("User-Agent", AGENT)
        .query("artist_name", &track.artist)
        .query("track_name", &track.title)
        .query("album_name", &track.album)
        .query("duration", &duration)
        .call()?;
    if response.status() == 200 {
        let hit: LrclibHit = response.body_mut().read_json()?;
        if let Some(found) = hit.lyrics() {
            return Ok(Some(found));
        }
    }
    let mut response = agent
        .get("https://lrclib.net/api/search")
        .header("User-Agent", AGENT)
        .query("artist_name", &track.artist)
        .query("track_name", &track.title)
        .call()?;
    if response.status() != 200 {
        return Ok(None);
    }
    let hits: Vec<LrclibHit> = response.body_mut().read_json()?;
    let near = |h: &&LrclibHit| h.duration.is_none_or(|d| (d - track.duration as f64).abs() <= 3.);
    let best = hits
        .iter()
        .filter(near)
        .find(|h| h.synced_lyrics.is_some())
        .or_else(|| hits.iter().find(near))
        .and_then(LrclibHit::lyrics);
    Ok(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_lrc_with_several_stamps_an_offset_and_word_stamps() {
        let lrc = "[ar:Someone]\n[offset:500]\n[00:12.00]First <00:12.50>line\n[00:05.5][00:20.123]Twice\n\n[01:02]Last";
        let l = parse(lrc).unwrap();
        assert!(l.synced);
        let got: Vec<(u64, &str)> = l.lines.iter().map(|x| (x.at.as_millis() as u64, x.text.as_str())).collect();
        assert_eq!(got, vec![(5000, "Twice"), (11_500, "First line"), (19_623, "Twice"), (61_500, "Last")]);
        assert_eq!(l.current(Duration::from_secs(12)), Some(1));
        assert_eq!(l.current(Duration::from_secs(1)), None);
        assert_eq!(l.next_start(Some(1)), Some(Duration::from_millis(19_623)));
        assert_eq!(l.next_start(Some(3)), None);
    }

    #[test]
    fn plain_text_keeps_verses_apart_and_trims_the_ends() {
        let l = parse("\n\nOne\nTwo\n\n\n\nThree\n\n").unwrap();
        assert!(!l.synced);
        let texts: Vec<&str> = l.lines.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(texts, vec!["One", "Two", "", "Three"]);
        assert_eq!(l.current(Duration::from_secs(5)), None);
        assert!(parse("\n  \n").is_none(), "nothing to show");
        assert_eq!(parse("[intro] not a tag").unwrap().lines[0].text, "[intro] not a tag");
    }

    #[test]
    fn lrclib_prefers_synced_and_skips_instrumentals() {
        let hit: LrclibHit = serde_json::from_str(
            r#"{"syncedLyrics":"[00:01.00]Hi","plainLyrics":"Hi","instrumental":false,"duration":200}"#,
        )
        .unwrap();
        assert!(hit.lyrics().unwrap().synced);
        let quiet: LrclibHit = serde_json::from_str(r#"{"instrumental":true,"plainLyrics":"x"}"#).unwrap();
        assert!(quiet.lyrics().is_none());
    }
}
