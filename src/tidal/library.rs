//! TIDAL's saved playlists and personalized home page.
use super::*;
use crate::provider::{HomeFeed, Playlist, PlaylistId, Shelf, ShelfItem};

const MIX: &str = "mix:";

fn card(source: &SourceId, value: &Value) -> Option<Playlist> {
    let v = value.get("playlist").unwrap_or_else(|| unwrap_item(value));
    let artwork = text(v, "squareImage")
        .filter(|id| !id.is_empty())
        .or_else(|| text(v, "image").filter(|id| !id.is_empty()));
    Some(Playlist {
        id: PlaylistId::new(source.clone(), text(v, "uuid")?),
        name: text(v, "title")?.to_owned(),
        song_count: number(v, "numberOfTracks").unwrap_or_default() as u32,
        duration: number(v, "duration").unwrap_or_default() as u32,
        cover: image(artwork, 640).map(|url| CoverKey::new(source.clone(), url)),
        editable: false,
    })
}

fn mix(source: &SourceId, value: &Value) -> Option<Playlist> {
    let url = ["MEDIUM", "LARGE", "SMALL"]
        .iter()
        .find_map(|size| text(&value["images"][*size], "url"));
    Some(Playlist {
        id: PlaylistId::new(source.clone(), format!("{MIX}{}", id_of(value)?)),
        name: text(value, "title")?.to_owned(),
        cover: url.map(|url| CoverKey::new(source.clone(), url)),
        ..Default::default()
    })
}

fn modules(page: &Value) -> impl Iterator<Item = &Value> {
    page["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|row| row["modules"].as_array().into_iter().flatten())
}

fn shelves(source: &SourceId, page: &Value) -> Vec<Shelf> {
    modules(page)
        .filter_map(|module| {
            let kind = text(module, "type")?;
            let entries: Vec<_> = items(&module["pagedList"])
                .iter()
                .filter_map(|v| {
                    Some(match kind {
                        "PLAYLIST_LIST" => ShelfItem::Playlist(card(source, v)?),
                        "MIX_LIST" => ShelfItem::Playlist(mix(source, v)?),
                        "TRACK_LIST" => ShelfItem::Track(track(v, source, None)?),
                        "ALBUM_LIST" => ShelfItem::Album(album(v, source)?),
                        "ARTIST_LIST" => ShelfItem::Artist(artist(v, source)?),
                        _ => return None,
                    })
                })
                .collect();
            (!entries.is_empty()).then(|| Shelf {
                title: text(module, "title").unwrap_or("For you").to_owned(),
                items: entries,
            })
        })
        .collect()
}

pub(super) fn playlists(provider: &TidalProvider) -> Result<Vec<Playlist>> {
    let user = provider.client.user_id();
    let rows = provider.client.all(
        &format!("/users/{user}/playlistsAndFavoritePlaylists"),
        50, // The combined library endpoint caps pages below the track endpoint.
        &[],
    )?;
    Ok(rows.iter().filter_map(|v| card(&provider.id, v)).collect())
}

pub(super) fn home(provider: &TidalProvider, sink: &mut dyn FnMut(HomeFeed)) -> Result<()> {
    // Keep each section usable if the other endpoint is temporarily unavailable.
    let mut feed = HomeFeed::default();
    let user = provider.client.user_id();
    // Only ask for the first shelf here. The Playlists page reads every page.
    let library = provider.client.get(
        &format!("/users/{user}/playlistsAndFavoritePlaylists"),
        &[("limit", "16".into())],
    );
    if let Ok(page) = &library
        && !items(page).is_empty()
    {
        feed.shelves.push(Shelf {
            title: "Your playlists".into(),
            items: items(page)
                .iter()
                .filter_map(|v| card(&provider.id, v))
                .map(ShelfItem::Playlist)
                .collect(),
        });
        sink(feed.clone());
    }
    let page = provider
        .client
        .get("/pages/home", &[("deviceType", "BROWSER".into())])?;
    feed.shelves.extend(shelves(&provider.id, &page));
    sink(feed);
    library.map(|_| ())
}

pub(super) fn open(
    provider: &TidalProvider,
    id: &PlaylistId,
) -> Result<(Playlist, Vec<NeutralTrack>)> {
    let source = &provider.id;
    let (mut playlist, tracks): (_, Vec<_>) = if let Some(key) = id.as_str().strip_prefix(MIX) {
        let page = provider.client.get(
            "/pages/mix",
            &[("deviceType", "BROWSER".into()), ("mixId", key.into())],
        )?;
        let header = modules(&page)
            .find_map(|m| mix(source, &m["mix"]))
            .context("missing TIDAL mix header")?;
        let tracks = modules(&page)
            .filter(|m| m["type"] == "TRACK_LIST")
            .flat_map(|m| items(&m["pagedList"]))
            .filter_map(|v| track(v, source, None))
            .collect();
        (header, tracks)
    } else {
        let path = format!("/playlists/{}", id.as_str());
        let playlist = card(source, &provider.client.get(&path, &[])?)
            .context("missing TIDAL playlist details")?;
        let tracks = provider
            .client
            .all(&format!("{path}/tracks"), PAGE, &[])?
            .iter()
            .filter_map(|v| track(v, source, None))
            .collect();
        (playlist, tracks)
    };
    playlist.song_count = tracks.len() as u32;
    playlist.duration = tracks.iter().map(|v| v.duration).sum();
    Ok((playlist, tracks))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn owned_and_followed_playlists_share_the_same_card() {
        let source = SourceId::new("tidal");
        let p = json!({"uuid":"p","numberOfTracks":3,"title":"Three","squareImage":"a-b"});
        let direct = card(&source, &p).unwrap();
        assert_eq!(card(&source, &json!({"playlist": p})), Some(direct.clone()));
        assert_eq!(direct.song_count, 3);
        assert!(!direct.editable);
        assert_eq!(
            direct.cover.unwrap().as_str(),
            "https://resources.tidal.com/images/a/b/640x640.jpg"
        );
    }

    #[test]
    fn shelves_skip_unknown_modules_and_distinguish_mixes() {
        let source = SourceId::new("tidal");
        let page = json!({"rows":[{"modules":[
            {"type":"VIDEO_LIST","pagedList":{"items":[{}]}},
            {"type":"MIX_LIST","title":"Mixes","pagedList":{"items":[{},{"id":"m","title":"Mix"}]}},
            {"type":"PLAYLIST_LIST","title":"Featured","pagedList":{"items":[{"uuid":"m","title":"List"}]}}
        ]}]});
        let shelves = shelves(&source, &page);
        assert_eq!(shelves.len(), 2);
        let ShelfItem::Playlist(p) = &shelves[0].items[0] else {
            panic!()
        };
        assert_eq!(p.id, PlaylistId::new(source, "mix:m"));
    }

    #[test]
    #[ignore = "requires a signed-in TIDAL library with playlists"]
    fn live_tidal_library() -> Result<()> {
        let sources = crate::config::SourcesConfig::load().context("no sources")?;
        let config = sources
            .sources
            .iter()
            .find(|s| s.kind == SourceKind::Tidal)
            .context("no TIDAL source")?;
        let provider = TidalProvider::new(config, config.secret()?)?;
        let mut feed = HomeFeed::default();
        provider.home(&mut |update| feed = update)?;
        let lists = provider.playlists()?;
        let liked = provider.starred()?.tracks;
        let albums = provider.albums(AlbumList::All)?;
        println!(
            "{} saved albums, {} liked tracks",
            albums.len(),
            liked.len()
        );
        assert!(liked.iter().all(|song| song.id.source() == provider.id()));
        println!("{} playlists, {} shelves", lists.len(), feed.shelves.len());
        assert!(feed.shelves.len() > 1);
        let largest = lists
            .iter()
            .max_by_key(|p| p.song_count)
            .context("no playlists")?;
        let (_, tracks) = provider.playlist(&largest.id)?;
        println!(
            "largest playlist: {} of {} tracks",
            tracks.len(),
            largest.song_count
        );
        assert_eq!(tracks.len(), largest.song_count as usize);
        assert!(!tracks.is_empty());
        if let Some(cover) = largest.cover.as_ref() {
            assert!(crate::palette::primary_color(&provider.cover(cover, 320)?).is_some());
            println!("decoded playlist art");
        }
        if let Some(p) = feed
            .shelves
            .iter()
            .flat_map(|s| &s.items)
            .find_map(|item| match item {
                ShelfItem::Playlist(p) if p.id.as_str().starts_with(MIX) => Some(p),
                _ => None,
            })
        {
            let (list, tracks) = provider.playlist(&p.id)?;
            assert_eq!(list.id, p.id);
            println!("mix: {} tracks", tracks.len());
            assert!(!tracks.is_empty());
        }
        Ok(())
    }
}
