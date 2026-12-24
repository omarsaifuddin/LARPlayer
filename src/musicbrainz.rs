//! Identify an album on MusicBrainz and match its tracks to the album's songs.
//! https://musicbrainz.org/doc/MusicBrainz_API

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const API: &str = "https://musicbrainz.org/ws/2";
/// MusicBrainz asks apps to say who they are and how to reach whoever runs them.
const AGENT: &str = concat!(
    "LARPlayer/", env!("CARGO_PKG_VERSION"), " ( omar@saifuddin.ca; ", env!("CARGO_PKG_REPOSITORY"), " )"
);

/// A release found by a search: enough to tell editions apart.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub date: String,
    pub country: String,
    pub label: String,
    /// Track count per disc.
    pub discs: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub year: Option<u16>,
    /// Tracks of each disc, in order.
    pub discs: Vec<Vec<MbTrack>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MbTrack {
    pub title: String,
    pub artist: String,
    pub recording: String,
}

pub fn search(album: &str, artist: &str) -> Result<Vec<Candidate>> {
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let mut query = format!("release:{}", quote(album));
    if !artist.trim().is_empty() {
        query += &format!(" AND artist:{}", quote(artist));
    }
    candidates_from(&get("release/", &[("query", &query), ("limit", "15")])?)
}

pub fn release(id: &str) -> Result<Release> {
    release_from(&get(&format!("release/{id}"), &[("inc", "recordings artist-credits labels")])?)
}

/// MusicBrainz allows about one request a second and answers 503 when pushed; space the
/// requests out and retry a busy answer a few times.
fn get(path: &str, query: &[(&str, &str)]) -> Result<Value> {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .user_agent(AGENT)
        .build()
        .into();
    for _ in 0..4 {
        {
            let mut last = LAST.lock().unwrap();
            if let Some(at) = *last {
                std::thread::sleep(Duration::from_millis(1100).saturating_sub(at.elapsed()));
            }
            *last = Some(Instant::now());
        }
        let mut response = agent.get(format!("{API}/{path}")).query_pairs(query.iter().copied()).query("fmt", "json").call()?;
        match response.status().as_u16() {
            200 => return Ok(response.body_mut().read_json()?),
            503 => std::thread::sleep(Duration::from_millis(1500)),
            code => bail!("MusicBrainz answered {code}"),
        }
    }
    bail!("MusicBrainz is busy, try again in a minute")
}

fn credit(v: &Value) -> String {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|c| format!("{}{}", c["name"].as_str().unwrap_or(""), c["joinphrase"].as_str().unwrap_or("")))
        .collect()
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn candidates_from(r: &Value) -> Result<Vec<Candidate>> {
    let releases = r["releases"].as_array().context("not a MusicBrainz search result")?;
    Ok(releases
        .iter()
        .map(|rel| Candidate {
            id: text(&rel["id"]),
            title: text(&rel["title"]),
            artist: credit(&rel["artist-credit"]),
            date: text(&rel["date"]),
            country: text(&rel["country"]),
            label: rel["label-info"][0]["label"]["name"].as_str().unwrap_or("").to_string(),
            discs: rel["media"].as_array().into_iter().flatten().map(|m| m["track-count"].as_u64().unwrap_or(0) as u32).collect(),
        })
        .collect())
}

fn release_from(r: &Value) -> Result<Release> {
    let album_artist = credit(&r["artist-credit"]);
    let discs = r["media"]
        .as_array()
        .context("not a MusicBrainz release")?
        .iter()
        .map(|medium| {
            medium["tracks"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| MbTrack {
                    title: text(&t["title"]),
                    artist: Some(credit(&t["artist-credit"])).filter(|a| !a.is_empty()).unwrap_or_else(|| album_artist.clone()),
                    recording: text(&t["recording"]["id"]),
                })
                .collect()
        })
        .collect();
    Ok(Release {
        id: text(&r["id"]),
        title: text(&r["title"]),
        artist: album_artist,
        year: r["date"].as_str().and_then(|d| d.get(..4)?.parse().ok()),
        discs,
    })
}

/// Pair each song with a track of the release: the best title matches first (so songs
/// whose disc numbers are wrong still land on the right disc), then, when the counts
/// agree, whatever is left in order. Gives the (disc, track number, track) per song.
pub fn assign<'r>(titles: &[&str], release: &'r Release) -> Vec<Option<(u32, u32, &'r MbTrack)>> {
    let tracks: Vec<(u32, u32, &MbTrack)> = release
        .discs
        .iter()
        .enumerate()
        .flat_map(|(d, disc)| disc.iter().enumerate().map(move |(n, t)| (d as u32 + 1, n as u32 + 1, t)))
        .collect();
    let mut pairs: Vec<(f32, usize, usize)> = titles
        .iter()
        .enumerate()
        .flat_map(|(s, title)| tracks.iter().enumerate().map(move |(t, track)| (similarity(title, &track.2.title), s, t)))
        .filter(|(score, ..)| *score >= 0.6)
        .collect();
    pairs.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut out = vec![None; titles.len()];
    let mut taken = vec![false; tracks.len()];
    for (_, s, t) in pairs {
        if out[s].is_none() && !taken[t] {
            out[s] = Some(tracks[t]);
            taken[t] = true;
        }
    }
    if titles.len() == tracks.len() {
        let mut free = tracks.iter().zip(&taken).filter(|(_, taken)| !**taken).map(|(t, _)| *t);
        for slot in out.iter_mut().filter(|slot| slot.is_none()) {
            *slot = free.next();
        }
    }
    out
}

/// Dice coefficient over character pairs of the letters and digits: tolerant of
/// punctuation, case, "feat." differences, and works for any script.
fn similarity(a: &str, b: &str) -> f32 {
    let norm = |s: &str| s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<Vec<char>>();
    let (a, b) = (norm(a), norm(b));
    if a.len() < 2 || b.len() < 2 {
        return if a == b && !a.is_empty() { 1. } else { 0. };
    }
    let mut rest: Vec<(char, char)> = b.windows(2).map(|w| (w[0], w[1])).collect();
    let total = (a.len() - 1 + rest.len()) as f32;
    let mut shared = 0;
    for pair in a.windows(2).map(|w| (w[0], w[1])) {
        if let Some(at) = rest.iter().position(|p| *p == pair) {
            rest.swap_remove(at);
            shared += 1;
        }
    }
    2. * shared as f32 / total
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn track(title: &str) -> MbTrack {
        MbTrack { title: title.into(), artist: "Diverse System".into(), recording: format!("rec-{title}") }
    }

    #[test]
    fn interleaved_discs_land_on_the_right_disc_by_title() {
        // The server's order for a two-disc album tagged all disc 1 (seen in testing).
        let songs = ["夏の雨", "Felicidade", "Rainbow", "Magical July", "Feel My Love", "Beyond the Clouds"];
        let release = Release {
            id: "r".into(),
            title: "AD:HOUSE 11".into(),
            artist: "Diverse System".into(),
            year: Some(2023),
            discs: vec![
                vec![track("夏の雨"), track("Rainbow"), track("Feel My Love")],
                vec![track("Felicidade"), track("Magical July (Extended Mix)"), track("Beyond the Clouds")],
            ],
        };
        let got: Vec<_> = assign(&songs, &release).into_iter().map(|a| a.map(|(d, n, _)| (d, n))).collect();
        assert_eq!(got, [Some((1, 1)), Some((2, 1)), Some((1, 2)), Some((2, 2)), Some((1, 3)), Some((2, 3))]);
    }

    #[test]
    fn unmatched_titles_fall_back_to_order_only_when_counts_agree() {
        let release = Release { id: "r".into(), title: "t".into(), artist: "a".into(), year: None, discs: vec![vec![track("One"), track("Two")], vec![track("Three")]] };
        let got: Vec<_> = assign(&["x", "y", "z"], &release).into_iter().map(|a| a.map(|(d, n, _)| (d, n))).collect();
        assert_eq!(got, [Some((1, 1)), Some((1, 2)), Some((2, 1))]);
        assert_eq!(assign(&["x", "Two"], &release).iter().filter(|a| a.is_some()).count(), 1, "counts differ: titles only");
    }

    #[test]
    fn similarity_ignores_case_and_punctuation() {
        assert_eq!(similarity("Rock & Roll Hall of Fame", "rock and roll hall of fame"), similarity("RockRollHallofFame", "rockandrollhalloffame"));
        assert!(similarity("Magical July", "Magical July (Extended Mix)") > 0.6);
        assert!(similarity("Rainbow", "Felicidade") < 0.3);
        assert_eq!(similarity("夏の雨", "夏の雨"), 1.);
    }

    #[test]
    fn parses_search_results_and_releases() {
        let search = json!({"releases": [{"id": "a1", "title": "AD:HOUSE 11", "date": "2023-08-13", "country": "JP",
            "artist-credit": [{"name": "Diverse System", "joinphrase": ""}],
            "label-info": [{"label": {"name": "Diverse System"}}],
            "media": [{"track-count": 13}, {"track-count": 13}]}]});
        let found = candidates_from(&search).unwrap();
        assert_eq!(found[0].discs, [13, 13]);
        assert_eq!(found[0].label, "Diverse System");
        let release = json!({"id": "a1", "title": "AD:HOUSE 11", "date": "2023-08-13",
            "artist-credit": [{"name": "Diverse System", "joinphrase": ""}],
            "media": [{"tracks": [{"title": "夏の雨", "recording": {"id": "r1"}, "artist-credit": [{"name": "Somebody", "joinphrase": " feat. "}, {"name": "Else", "joinphrase": ""}]}]},
                      {"tracks": [{"title": "Felicidade", "recording": {"id": "r2"}}]}]});
        let r = release_from(&release).unwrap();
        assert_eq!(r.year, Some(2023));
        assert_eq!(r.discs[0][0].artist, "Somebody feat. Else");
        assert_eq!(r.discs[1][0].artist, "Diverse System", "falls back to the album artist");
        assert_eq!(r.discs[1][0].recording, "r2");
    }

    /// `cargo test -- --ignored` asks musicbrainz.org.
    #[test]
    #[ignore]
    fn live_finds_the_two_disc_ad_house_11() {
        let found = search("AD:HOUSE 11", "Diverse System").unwrap();
        let two_disc = found.iter().find(|c| c.discs == [13, 13]).expect("a 13 + 13 edition");
        let r = release(&two_disc.id).unwrap();
        assert_eq!(r.discs.iter().map(Vec::len).collect::<Vec<_>>(), [13, 13]);
        assert!(r.discs[1].iter().all(|t| !t.recording.is_empty()));
    }
}
