//! YouTube Music's home page, moods and radio, ported from Sonora's YouTube provider
//! (`crates/youtube/src/genres.rs` and `radio.rs`, https://github.com/sonorahq/sonora, GPL-3.0
//! or later), mapped onto LARPlayer's provider types.

use anyhow::{Context as _, Result};
use serde_json::{Value, json};
use ytmusic::nav::Nav as _;
use ytmusic::{Client, YtMusic, parse};

use crate::provider::{
    Artist, ArtistId, Genre, GenreId, HomeFeed, Shelf, ShelfItem, SourceId, Track,
};
use crate::youtube::{cover, map_album, map_playlist, map_track};

const HOME: &str = "FEmusic_home";
const LISTEN_AGAIN: &str = "Listen again";
const QUICK_PICKS: &str = "Quick picks";
const FROM_LIBRARY: &str = "From your library";
/// The shelves that open the page after Listen again, in this order; every other shelf keeps
/// YouTube's order behind.
const LEADING: [&str; 2] = [FROM_LIBRARY, "Recaps"];
/// A shelf of music videos: LARPlayer plays audio only, so it is left out.
const VIDEOS: &str = "Music videos for you";
/// How many lots of shelves the home feed is followed for; the web client stops around here.
const PAGES: usize = 8;
const CATEGORIES: &str = "FEmusic_moods_and_genres";
const CATEGORY: &str = "FEmusic_moods_and_genres_category";
const ARTIST_PAGE: &str = "MUSIC_PAGE_TYPE_ARTIST";
const SEPARATOR: &str = " • ";
/// The `params` YouTube Music sends to ask for a playlist's radio rather than the playlist.
const RADIO_PARAMS: &str = "wAEB";

/// The home feed. YouTube hands it out a few shelves at a time behind a continuation, and the
/// web client asks for the next lot as the page scrolls, so this follows the chain until it
/// ends or `PAGES` is reached. Listen again and Quick picks are lifted out wherever they turn
/// up; every other shelf keeps its place. A lot that fails ends the feed with what came before.
///
/// The page opens with Listen again, Quick picks and the `LEADING` shelves: those are sent as
/// soon as each lot brings one, with nothing else beside them, and only once all are in does the
/// rest come, in one message at the end, so the page settles quickly and then fills below.
pub async fn home(api: &YtMusic, source: &SourceId, sink: &mut dyn FnMut(HomeFeed)) -> Result<()> {
    let mut answer = api
        .execute("browse", Client::Music, json!({ "browseId": HOME }))
        .await?;
    if api.is_authenticated() && is_logged_out(&answer) {
        // InnerTube silently serves the generic signed-out pop feed when Google's short-lived
        // PSIDTS cookies drift. Rotate once and retry before giving up.
        let _ = api.rotate_cookies().await;
        answer = api
            .execute("browse", Client::Music, json!({ "browseId": HOME }))
            .await?;
        anyhow::ensure!(
            !is_logged_out(&answer),
            "YouTube Music session expired — sign in again to load your personalized feed"
        );
    }
    let mut whole = HomeFeed::default();
    gather(&answer, source, &mut whole);
    let mut opening = !opened(&whole);
    sink(arranged(&whole, opening));
    for page in 2..=PAGES {
        let Some(token) = continuation(&answer).map(str::to_owned) else {
            break;
        };
        answer = match api
            .execute("browse", Client::Music, json!({ "continuation": token }))
            .await
        {
            Ok(answer) => answer,
            Err(error) => {
                eprintln!("YouTube Music: home page {page} didn't load: {error:#}");
                break;
            }
        };
        gather(&answer, source, &mut whole);
        if opening {
            sink(arranged(&whole, true));
        }
        opening = opening && !opened(&whole);
    }
    sink(arranged(&whole, false));
    Ok(())
}

/// Checks InnerTube's `responseContext.serviceTrackingParams` for `logged_in == "0"`,
/// which YouTube Music returns when it silently falls back to a signed-out generic feed.
fn is_logged_out(answer: &Value) -> bool {
    answer
        .at(&["responseContext", "serviceTrackingParams"])
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|service| {
            service
                .get("params")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
        .any(|param| {
            param.str_at(&["key"]).as_deref() == Some("logged_in")
                && param.str_at(&["value"]).as_deref() == Some("0")
        })
}

/// Whether the shelves the page opens with are all in.
fn opened(feed: &HomeFeed) -> bool {
    !feed.listen_again.is_empty()
        && !feed.quick_picks.is_empty()
        && LEADING
            .iter()
            .all(|title| feed.shelves.iter().any(|shelf| shelf.title == *title))
}

fn gather(answer: &Value, source: &SourceId, feed: &mut HomeFeed) {
    for shelf in parse::find_renderers(answer, "musicCarouselShelfRenderer") {
        match shelf_title(shelf).as_deref() {
            Some(LISTEN_AGAIN) => feed.listen_again = items(shelf, source),
            Some(QUICK_PICKS) => feed.quick_picks = tracks(shelf, source),
            Some(VIDEOS) => {}
            _ => {
                if let Some(shelf) = section(shelf, source) {
                    place(feed, shelf);
                }
            }
        }
    }
}

/// Adds a shelf to the feed, in place of one already there under the same title.
fn place(feed: &mut HomeFeed, shelf: Shelf) {
    match feed.shelves.iter().position(|there| there.title == shelf.title) {
        Some(at) => feed.shelves[at] = shelf,
        None => feed.shelves.push(shelf),
    }
}

/// The feed with the `LEADING` shelves first, in their order; while `opening`, those are the
/// only shelves in it.
fn arranged(feed: &HomeFeed, opening: bool) -> HomeFeed {
    let mut shelves = feed.shelves.clone();
    let mut arranged = Vec::with_capacity(shelves.len());
    for title in LEADING {
        if let Some(at) = shelves.iter().position(|shelf| shelf.title == title) {
            arranged.push(shelves.remove(at));
        }
    }
    if !opening {
        arranged.append(&mut shelves);
    }
    HomeFeed {
        listen_again: feed.listen_again.clone(),
        quick_picks: feed.quick_picks.clone(),
        shelves: arranged,
    }
}

/// The moods and genres YouTube Music lists, each opened with `mood` by its `params`.
pub async fn moods(api: &YtMusic, source: &SourceId) -> Result<Vec<Genre>> {
    let answer = api
        .execute("browse", Client::Music, json!({ "browseId": CATEGORIES }))
        .await?;
    // The page leads with a row picked for the listener, which repeats moods listed below it.
    let mut seen = std::collections::HashSet::new();
    Ok(parse::find_renderers(&answer, "gridRenderer")
        .into_iter()
        .flat_map(|grid| grid.items(&["items"]))
        .filter_map(|item| {
            let button = item.get("musicNavigationButtonRenderer")?;
            Some(Genre {
                id: GenreId::new(
                    source.clone(),
                    button.str_at(&["clickCommand", "browseEndpoint", "params"])?,
                ),
                name: button.run_text(&["buttonText"])?,
                ..Genre::default()
            })
        })
        .filter(|mood| seen.insert(mood.name.clone()))
        .collect())
}

/// One mood or genre's page, as its shelves.
pub async fn mood(api: &YtMusic, source: &SourceId, params: &str) -> Result<Vec<Shelf>> {
    let answer = api
        .execute(
            "browse",
            Client::Music,
            json!({ "browseId": CATEGORY, "params": params }),
        )
        .await?;
    Ok(parse::find_renderers(&answer, "musicCarouselShelfRenderer")
        .into_iter()
        .filter_map(|shelf| section(shelf, source))
        .collect())
}

fn section(shelf: &Value, source: &SourceId) -> Option<Shelf> {
    let title = shelf_title(shelf).unwrap_or_default();
    let items = items(shelf, source);
    (!items.is_empty()).then_some(Shelf { title, items })
}

/// The songs and videos of a shelf, for a row that plays rather than browses.
fn tracks(shelf: &Value, source: &SourceId) -> Vec<Track> {
    items(shelf, source)
        .into_iter()
        .filter_map(|item| match item {
            ShelfItem::Track(track) => Some(track),
            _ => None,
        })
        .collect()
}

/// Every card of a shelf in the order YouTube lists them, whatever each one is.
fn items(shelf: &Value, source: &SourceId) -> Vec<ShelfItem> {
    shelf
        .items(&["contents"])
        .iter()
        .filter_map(|node| item(node, source))
        .collect()
}

fn shelf_title(shelf: &Value) -> Option<String> {
    shelf.run_text(&["header", "musicCarouselShelfBasicHeaderRenderer", "title"])
}

/// What kind of page a browse card leads to.
fn page_type(renderer: &Value) -> Option<&str> {
    renderer.str_at(&[
        "navigationEndpoint",
        "browseEndpoint",
        "browseEndpointContextSupportedConfigs",
        "browseEndpointContextMusicConfig",
        "pageType",
    ])
}

fn track(item: &Value) -> Option<ytmusic::Track> {
    let renderer = item.at(&["musicTwoRowItemRenderer"])?;
    if matches!(
        page_type(renderer),
        Some("MUSIC_PAGE_TYPE_ALBUM" | "MUSIC_PAGE_TYPE_PLAYLIST")
    ) {
        return None;
    }
    let endpoint = renderer.at(&[
        "thumbnailOverlay",
        "musicItemThumbnailOverlayRenderer",
        "content",
        "musicPlayButtonRenderer",
        "playNavigationEndpoint",
        "watchEndpoint",
    ])?;
    let video_id = endpoint.str_at(&["videoId"])?.to_owned();
    let artists = card_artists(renderer.runs(&["subtitle"]));
    let kind = match endpoint.str_at(&[
        "watchEndpointMusicSupportedConfigs",
        "watchEndpointMusicConfig",
        "musicVideoType",
    ]) {
        Some("MUSIC_VIDEO_TYPE_ATV") => ytmusic::TrackKind::Song,
        _ => ytmusic::TrackKind::Video,
    };
    Some(ytmusic::Track {
        video_id: Some(video_id),
        title: renderer.run_text(&["title"])?,
        artists,
        album: None,
        duration: None,
        thumbnails: parse::thumbnails(renderer),
        explicit: parse::explicit(renderer),
        available: true,
        kind,
        set_video_id: None,
        liked: None,
        views: None,
    })
}

/// The token for the next lot of shelves, wherever this page keeps it.
fn continuation(answer: &Value) -> Option<&str> {
    parse::find_renderers(answer, "nextContinuationData")
        .into_iter()
        .find_map(|next| next.str_at(&["continuation"]))
}

/// A shelf card as the item it stands for. A browse card is told apart by where it leads, so a
/// playlist and an album are tried first; a song or a video is what is left with a play button.
fn item(node: &Value, source: &SourceId) -> Option<ShelfItem> {
    if let Some(playlist) = parse::two_row_playlist(node) {
        return Some(ShelfItem::Playlist(map_playlist(source, playlist)));
    }
    if let Some(album) = parse::two_row_album(node) {
        return Some(ShelfItem::Album(map_album(source, album)));
    }
    if let Some(artist) = artist(node, source) {
        return Some(ShelfItem::Artist(artist));
    }
    let track = parse::list_item_track(node).or_else(|| track(node))?;
    Some(ShelfItem::Track(map_track(source, track)))
}

/// The artists under a song or video card. A channel with a page comes as a link; one without,
/// which many videos have, is plain text, so the words before the first separator are taken as
/// the name when no link is there.
fn card_artists(runs: &[Value]) -> Vec<ytmusic::ArtistRef> {
    let linked = parse::artist_runs(runs);
    if !linked.is_empty() {
        return linked;
    }
    runs.iter()
        .filter_map(|run| run.str_at(&["text"]))
        .take_while(|text| *text != SEPARATOR)
        .filter(|text| !matches!(*text, ", " | " & ") && !text.trim().is_empty())
        .filter(|text| *text != "Song" && *text != "Video")
        .map(|text| ytmusic::ArtistRef {
            name: text.to_owned(),
            id: None,
            channel: false,
        })
        .collect()
}

fn artist(node: &Value, source: &SourceId) -> Option<Artist> {
    let renderer = node.at(&["musicTwoRowItemRenderer"])?;
    if page_type(renderer) != Some(ARTIST_PAGE) {
        return None;
    }
    let id = renderer.str_at(&["navigationEndpoint", "browseEndpoint", "browseId"])?;
    if !id.starts_with("UC") {
        return None;
    }
    let thumbnails = parse::thumbnails(renderer);
    Some(Artist {
        id: ArtistId::new(source.clone(), id),
        name: renderer.run_text(&["title"])?,
        album_count: 0,
        cover: cover(source, thumbnails.last().map(|t| t.url.as_str())),
    })
}

/// A track's station: the seed first, then what YouTube's automix picks after it. With `from`
/// it is the next stretch instead. The seed goes with the continuation either way, since on its
/// own the token answers with most of the panel before it again.
pub async fn station(
    api: &YtMusic,
    source: &SourceId,
    video_id: &str,
    from: Option<&str>,
) -> Result<(Vec<Track>, Option<String>)> {
    let body = json!({
        "videoId": video_id,
        "playlistId": format!("RDAMVM{video_id}"),
        "enablePersistentPlaylistPanel": true,
        "tunerSettingValue": "AUTOMIX_SETTING_NORMAL",
    });
    next(api, source, body, from).await
}

/// The radio YouTube Music starts from a whole collection, paged like `station`. `seed` is
/// `RDAMPL` before a playlist's or an album's own playlist id.
pub async fn collection(
    api: &YtMusic,
    source: &SourceId,
    seed: &str,
    from: Option<&str>,
) -> Result<(Vec<Track>, Option<String>)> {
    let body = json!({
        "playlistId": seed,
        "params": RADIO_PARAMS,
        "enablePersistentPlaylistPanel": true,
        "isAudioOnly": true,
        "tunerSettingValue": "AUTOMIX_SETTING_NORMAL",
    });
    next(api, source, body, from).await
}

/// The radio seed of an album: its own playlist's.
pub async fn album_seed(api: &YtMusic, browse_id: &str) -> Result<String> {
    let album = api.album(browse_id).await?.album;
    let playlist = album.playlist_id.context("album has no playlist")?;
    Ok(format!("RDAMPL{playlist}"))
}

async fn next(
    api: &YtMusic,
    source: &SourceId,
    mut body: Value,
    from: Option<&str>,
) -> Result<(Vec<Track>, Option<String>)> {
    let key = match from {
        Some(_) => "playlistPanelContinuation",
        None => "playlistPanelRenderer",
    };
    if let Some(from) = from {
        body["continuation"] = json!(from);
    }
    let response = api.execute("next", Client::Music, body).await?;
    let Some(panel) = parse::find_renderers(&response, key).into_iter().next() else {
        return Ok((Vec::new(), None));
    };
    let tracks = panel
        .items(&["contents"])
        .iter()
        .filter_map(parse::panel_track)
        .map(|track| map_track(source, track))
        .collect();
    let next = panel
        .items(&["continuations"])
        .iter()
        .find_map(|item| item.str_at(&["nextRadioContinuationData", "continuation"]))
        .map(str::to_string);
    Ok((tracks, next))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_signed_out_home_response() {
        let out = json!({
            "responseContext": {
                "serviceTrackingParams": [
                    { "service": "GFEEDBACK", "params": [{ "key": "logged_in", "value": "0" }] }
                ]
            }
        });
        let signed_in = json!({
            "responseContext": {
                "serviceTrackingParams": [
                    { "service": "GFEEDBACK", "params": [{ "key": "logged_in", "value": "1" }] }
                ]
            }
        });
        assert!(is_logged_out(&out));
        assert!(!is_logged_out(&signed_in));
        assert!(!is_logged_out(&json!({})));
    }
}
