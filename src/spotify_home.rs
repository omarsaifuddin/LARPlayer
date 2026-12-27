//! Spotify's home page, browse categories, playlists and radio, ported from Sonora's Spotify
//! provider (`crates/spotify/src/feeds.rs`, `playlists.rs` and `connect/sequence.rs`,
//! https://github.com/sonorahq/sonora, GPL-3.0 or later), mapped onto LARPlayer's types.

use std::collections::{HashMap, HashSet};

use anyhow::{Context as _, Result, ensure};
use spotifyapis::Session as ApiSession;
use spotifyapis::proto::casita::{Heading, Shelf as CasitaShelf};
use spotifyapis::proto::extended_metadata::{
    Album as AlbumMessage, Artist as ArtistMessage, ExtensionKind, MetadataMessage,
    SearchGenreMetadata, Track as TrackMessage,
};
use spotifyapis::proto::list_read_service::{AttributeKind, Attributes, ListEntity, ListProjection, ListQuery};
use spotifyapis::proto::playlist_v2;

use crate::provider::{
    CoverKey, Genre, GenreId, HomeFeed, Playlist, PlaylistId, PlaylistRemoval, RadioSeed, Shelf,
    ShelfItem, SourceId, Track, TrackId,
};
use crate::spotify::{album_from_message, artist_from_message, image_cdn, track_from_message};

const SPOKEN_WORD_SHELVES: [&str; 2] = [
    "spotify:section:0JQ5DAwD41iU1g70AywV44", // Podcasts
    "spotify:section:0JQ5DAwD41iU1g70AywW88", // Audiobooks
];
const SPOKEN_WORD_DIRECTORIES: [&str; 2] = [
    "spotify:genre:0JQ5DArNBzkmxXHCqFLx3j", // Podcasts
    "spotify:genre:0JQ5DArNBzkmxXHCqFLx3q", // Audiobooks
];
const MADE_FOR_YOU: &str = "0JQ5DAt0tbjZptfcdMSKl3";
const ITEMS_PER_SHELF: usize = 10;
const RADIO_TRACKS: usize = 50;
const PLAYLIST_PREFIX: &str = "spotify:playlist:";
const TRACK_PREFIX: &str = "spotify:track:";
const PLAYLIST_WRITE_BATCH: usize = 100;
const BATCH: usize = 500;
const BROWSE_CARD_FIELDS: [AttributeKind; 3] = [
    AttributeKind::Name,
    AttributeKind::OwnerUsername,
    AttributeKind::PictureSizes,
];
const PLAYLIST_DETAIL_FIELDS: [AttributeKind; 4] = [
    AttributeKind::Name,
    AttributeKind::OwnerUsername,
    AttributeKind::Capabilities,
    AttributeKind::PictureSizes,
];

/// A titled shelf of catalogue references in Spotify's order.
type SectionUris = (String, Vec<String>);

/// The home page: Spotify's shortcuts lead (what was played lately), then its shelves, then
/// the Made For You page's shelves (Daily Mixes, Discover Weekly and the like) that aren't
/// already on it.
pub async fn home(
    session: &ApiSession,
    source: &SourceId,
    sink: &mut dyn FnMut(HomeFeed),
) -> Result<()> {
    let (shortcuts, sections) = casita(session).await?;
    let uris: HashSet<&str> = shortcuts
        .iter()
        .chain(sections.iter().flat_map(|(_, uris)| uris))
        .map(String::as_str)
        .collect();
    let mut known = cards(session, source, uris, HashMap::new()).await?;
    let mut feed = HomeFeed {
        listen_again: resolve_cards(&shortcuts, &known),
        quick_picks: Vec::new(),
        shelves: shelf_cards(sections, &known),
    };
    ensure!(!feed.is_empty(), "Spotify Home has no readable cards");
    sink(feed.clone());
    match page_sections(session, source, MADE_FOR_YOU, Some(ITEMS_PER_SHELF)).await {
        Ok(page) => {
            let missing: HashSet<&str> = page
                .sections
                .iter()
                .flat_map(|(_, uris)| uris)
                .map(String::as_str)
                .filter(|uri| !known.contains_key(*uri))
                .collect();
            let more = cards(session, source, missing, page.playlists).await?;
            known.extend(more);
            appended(&mut feed, shelf_cards(page.sections, &known));
            sink(feed);
        }
        Err(error) => eprintln!("Spotify: Made For You didn't load: {error:#}"),
    }
    Ok(())
}

/// Spotify's music categories to browse, each opened with `page`.
pub async fn landing(session: &ApiSession, source: &SourceId) -> Result<Vec<Genre>> {
    let response = session.browse().await?;
    let structure = response.structure.context("Spotify Browse has no structure")?;
    let mut targets = Vec::new();
    let mut directories = HashMap::new();
    for section in structure.sections {
        if section
            .metadata
            .is_some_and(|section| SPOKEN_WORD_SHELVES.contains(&section.uri.as_str()))
        {
            continue;
        }
        let Some(shelf) = section.shelf else {
            continue;
        };
        let directory = shelf
            .heading
            .and_then(|heading| heading.text)
            .and_then(|heading| Some((heading.action?.uri, heading.title)));
        if directory
            .as_ref()
            .is_some_and(|(uri, _)| SPOKEN_WORD_DIRECTORIES.contains(&uri.as_str()))
        {
            continue;
        }
        targets.extend(shelf.items.into_iter().filter_map(|item| {
            (item.entity_uri.starts_with("spotify:page:") && music_browse_target(&item.target_uri))
                .then_some(item.target_uri)
        }));
        if let Some((uri, name)) = directory
            && music_browse_target(&uri)
        {
            targets.push(uri.clone());
            directories.insert(uri, name);
        }
    }
    let mut names: HashMap<String, SearchGenreMetadata> =
        metadata(session, &targets, ExtensionKind::SearchGenreMetadata).await?;
    let mut seen = HashSet::new();
    let genres: Vec<Genre> = targets
        .into_iter()
        .filter(|uri| seen.insert(uri.clone()))
        .filter_map(|uri| {
            let id = uri.strip_prefix("spotify:genre:")?.to_owned();
            let name = names
                .remove(&uri)
                .map(|data| data.name)
                .filter(|name| !name.trim().is_empty())
                .or_else(|| directories.remove(&uri))?;
            Some(Genre {
                id: GenreId::new(source.clone(), id),
                name,
                ..Genre::default()
            })
        })
        .collect();
    ensure!(!genres.is_empty(), "Spotify Browse has no readable music categories");
    Ok(genres)
}

fn music_browse_target(uri: &str) -> bool {
    uri.starts_with("spotify:genre:") && !SPOKEN_WORD_DIRECTORIES.contains(&uri)
}

/// One category's page, as its shelves.
pub async fn page(session: &ApiSession, source: &SourceId, id: &str) -> Result<Vec<Shelf>> {
    let page = page_sections(session, source, id, None).await?;
    let uris: HashSet<&str> = page
        .sections
        .iter()
        .flat_map(|(_, items)| items.iter().map(String::as_str))
        .collect();
    let cards = cards(session, source, uris, page.playlists).await?;
    Ok(shelf_cards(page.sections, &cards))
}

/// Spotify's root list interleaves folder markers with owned and followed playlists.
pub async fn playlists(session: &ApiSession, source: &SourceId) -> Result<Vec<Playlist>> {
    const PAGE: i32 = 100;
    let mut query = ListQuery {
        uri: format!("spotify:user:{}:rootlist", session.username()),
        page: Some(PAGE),
        offset: 0,
    };
    let projection = ListProjection {
        items: &[AttributeKind::Uri],
        referenced: &[
            AttributeKind::Name,
            AttributeKind::OwnerUsername,
            AttributeKind::Capabilities,
            AttributeKind::PictureSizes,
            AttributeKind::ApproximateLength,
        ],
        ..Default::default()
    };
    let mut playlists = Vec::new();
    let mut seen = HashSet::new();
    let mut revision = None;
    let username = session.username();
    loop {
        let (page, version) = session.get_list(&query, projection).await
            .context("cannot read the Spotify playlist library")?;
        ensure!(revision.get_or_insert(version.clone()) == &version,
            "Spotify playlists changed while loading. Reopen Playlists to refresh.");
        let count = page.items.len() as i32;
        playlists.extend(
            library_cards(source, username, page).filter(|card| seen.insert(card.id.clone())),
        );
        if count < PAGE {
            return Ok(playlists);
        }
        query.offset += count;
    }
}

fn library_cards<'a>(
    source: &'a SourceId,
    username: &'a str,
    mut page: ListEntity,
) -> impl Iterator<Item = Playlist> + 'a {
    page.items.into_iter().filter_map(move |item| {
        let uri = item.attributes?.uri;
        let id = uri.strip_prefix(PLAYLIST_PREFIX)?;
        let attrs = page.meta_items.remove(&uri)?.attributes?;
        playlist_card(source, id, attrs, Some(username))
    })
}

/// A playlist and its songs, in order.
pub async fn playlist(
    session: &ApiSession,
    source: &SourceId,
    id: &str,
) -> Result<(Playlist, Vec<Track>)> {
    let projection = ListProjection {
        list: &PLAYLIST_DETAIL_FIELDS,
        items: &[AttributeKind::Uri],
        referenced: &[],
    };
    // Without a page size Spotify answers the whole list, as Sonora reads a playlist.
    let (entity, _) = session
        .get_list(&ListQuery::playlist(id, None), projection)
        .await
        .context("cannot read the Spotify playlist")?;
    let card = entity
        .attributes
        .and_then(|attributes| playlist_card(source, id, attributes, Some(session.username())));
    let mut uris = Vec::new();
    let mut raw_indices = Vec::new();
    for (raw_ix, item) in entity.items.into_iter().enumerate() {
        if let Some(uri) = item.attributes.map(|a| a.uri)
            && uri.starts_with(TRACK_PREFIX)
        {
            uris.push(uri);
            raw_indices.push(raw_ix);
        }
    }
    let mut tracks = ordered_tracks(session, source, &uris).await?;
    let mut by_uri: HashMap<&str, std::collections::VecDeque<usize>> = HashMap::new();
    for (uri, raw_ix) in uris.iter().zip(raw_indices) {
        by_uri.entry(uri.as_str()).or_default().push_back(raw_ix);
    }
    for track in &mut tracks {
        let uri = format!("{TRACK_PREFIX}{}", track.id.id);
        if let Some(raw_ix) = by_uri.get_mut(uri.as_str()).and_then(|q| q.pop_front()) {
            track.playlist_entry = Some(raw_ix.to_string());
        }
    }
    let mut card = card.unwrap_or_else(|| Playlist {
        id: PlaylistId::new(source.clone(), id),
        name: "Playlist".into(),
        ..Playlist::default()
    });
    card.song_count = tracks.len() as u32;
    card.duration = tracks.iter().map(|t| t.duration).sum();
    Ok((card, tracks))
}

/// Creates a new Spotify playlist, appends `songs`, and links it into the user's rootlist.
pub async fn create_playlist(
    session: &ApiSession,
    source: &SourceId,
    name: &str,
    songs: &[TrackId],
) -> Result<PlaylistId> {
    let name = name.trim();
    ensure!(!name.is_empty(), "Playlist name cannot be empty");
    ensure!(
        songs.iter().all(|s| s.source() == source),
        "All tracks must belong to this Spotify account"
    );
    let mut ops = vec![playlist_v2::rename(name)];
    for chunk in songs.chunks(PLAYLIST_WRITE_BATCH) {
        ops.push(playlist_v2::append(
            chunk.iter().map(|s| format!("{TRACK_PREFIX}{}", s.id)),
        ));
    }
    let reply = session
        .create_playlist(&playlist_v2::changes(None, ops), "")
        .await
        .context("cannot create the Spotify playlist")?;
    let id = reply
        .uri
        .strip_prefix(PLAYLIST_PREFIX)
        .unwrap_or(reply.uri.as_str())
        .to_owned();
    let root_op = playlist_v2::append([reply.uri.as_str()]);
    session
        .edit_rootlist(&playlist_v2::changes(None, [root_op]), "")
        .await
        .context("created the Spotify playlist but could not add it to your library")?;
    Ok(PlaylistId::new(source.clone(), id))
}

/// Renames a Spotify playlist and/or appends tracks to it.
pub async fn update_playlist(
    session: &ApiSession,
    source: &SourceId,
    id: &PlaylistId,
    name: Option<&str>,
    add: &[TrackId],
) -> Result<()> {
    ensure!(id.source() == source, "Playlist belongs to another source");
    ensure!(
        add.iter().all(|s| s.source() == source),
        "All tracks must belong to this Spotify account"
    );
    let mut ops = Vec::new();
    if let Some(name) = name {
        let trimmed = name.trim();
        ensure!(!trimmed.is_empty(), "Playlist name cannot be empty");
        ops.push(playlist_v2::rename(trimmed));
    }
    for chunk in add.chunks(PLAYLIST_WRITE_BATCH) {
        ops.push(playlist_v2::append(
            chunk.iter().map(|s| format!("{TRACK_PREFIX}{}", s.id)),
        ));
    }
    if ops.is_empty() {
        return Ok(());
    }
    session
        .edit_playlist(&id.id, &playlist_v2::changes(None, ops), "")
        .await
        .context("cannot update the Spotify playlist")
}

/// Removes one pinned track occurrence from a Spotify playlist.
pub async fn remove_playlist_entry(
    session: &ApiSession,
    source: &SourceId,
    id: &PlaylistId,
    row: &PlaylistRemoval,
) -> Result<()> {
    ensure!(id.source() == source, "Playlist belongs to another source");
    let projection = ListProjection {
        list: &PLAYLIST_DETAIL_FIELDS,
        items: &[AttributeKind::Uri],
        referenced: &[],
    };
    let (entity, revision) = session
        .get_list(&ListQuery::playlist(&id.id, None), projection)
        .await
        .context("cannot read the Spotify playlist before removing a track")?;
    let editable = entity
        .attributes
        .as_ref()
        .is_some_and(|a| is_editable(a, Some(session.username())));
    ensure!(editable, "This Spotify playlist is not editable");
    let raw_items: Vec<(usize, String)> = entity
        .items
        .into_iter()
        .enumerate()
        .filter_map(|(ix, item)| {
            let uri = item.attributes?.uri;
            uri.starts_with(TRACK_PREFIX).then_some((ix, uri))
        })
        .collect();
    let current_ids: Vec<&str> = raw_items
        .iter()
        .filter_map(|(_, uri)| uri.strip_prefix(TRACK_PREFIX))
        .collect();
    let expected_ids: Vec<&str> = row.tracks.iter().map(|t| t.as_str()).collect();
    ensure!(
        current_ids == expected_ids,
        "Playlist changed. Reopen it before removing a track."
    );
    let target = row.tracks.get(row.index).context("missing playlist row")?;
    let expected_uri = format!("{TRACK_PREFIX}{}", target.id);
    let raw_ix = row
        .entry
        .as_deref()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&ix| raw_items.iter().any(|(r, u)| *r == ix && *u == expected_uri))
        .or_else(|| raw_items.get(row.index).map(|(r, _)| *r))
        .context("Playlist entry no longer matches. Reopen the playlist.")?;
    let op = playlist_v2::remove(&expected_uri, raw_ix as i32);
    session
        .edit_playlist(&id.id, &playlist_v2::changes(Some(&revision), [op]), "")
        .await
        .context("cannot remove the track from the Spotify playlist")
}

/// Reorders one track within a Spotify playlist.
pub async fn reorder_playlist(
    session: &ApiSession,
    source: &SourceId,
    id: &PlaylistId,
    from: usize,
    to: usize,
) -> Result<()> {
    ensure!(id.source() == source, "Playlist belongs to another source");
    if from == to {
        return Ok(());
    }
    let projection = ListProjection {
        list: &PLAYLIST_DETAIL_FIELDS,
        items: &[AttributeKind::Uri],
        referenced: &[],
    };
    let (entity, revision) = session
        .get_list(&ListQuery::playlist(&id.id, None), projection)
        .await
        .context("cannot read the Spotify playlist before reordering")?;
    let editable = entity
        .attributes
        .as_ref()
        .is_some_and(|a| is_editable(a, Some(session.username())));
    ensure!(editable, "This Spotify playlist is not editable");
    let raw_indices: Vec<usize> = entity
        .items
        .into_iter()
        .enumerate()
        .filter_map(|(ix, item)| {
            let uri = item.attributes?.uri;
            uri.starts_with(TRACK_PREFIX).then_some(ix)
        })
        .collect();
    ensure!(
        from < raw_indices.len() && to < raw_indices.len(),
        "Playlist reorder index out of bounds"
    );
    let raw_from = raw_indices[from];
    let raw_to = raw_indices[to];
    let before = if raw_to > raw_from { raw_to + 1 } else { raw_to };
    let op = playlist_v2::move_one(raw_from as i32, before as i32);
    session
        .edit_playlist(&id.id, &playlist_v2::changes(Some(&revision), [op]), "")
        .await
        .context("cannot reorder the Spotify playlist")
}

/// Removes a playlist from the signed-in user's Spotify library (rootlist).
pub async fn delete_playlist(
    session: &ApiSession,
    source: &SourceId,
    id: &PlaylistId,
) -> Result<()> {
    ensure!(id.source() == source, "Playlist belongs to another source");
    const PAGE: i32 = 100;
    let target_uri = format!("{PLAYLIST_PREFIX}{}", id.id);
    let mut query = ListQuery {
        uri: format!("spotify:user:{}:rootlist", session.username()),
        page: Some(PAGE),
        offset: 0,
    };
    let projection = ListProjection {
        items: &[AttributeKind::Uri],
        ..Default::default()
    };
    let mut revision = None;
    let mut found_index = None;
    loop {
        let (page, version) = session
            .get_list(&query, projection)
            .await
            .context("cannot read the Spotify playlist library")?;
        ensure!(
            revision.get_or_insert(version.clone()) == &version,
            "Spotify playlists changed while deleting. Try again."
        );
        let count = page.items.len() as i32;
        for (i, item) in page.items.into_iter().enumerate() {
            if item.attributes.is_some_and(|a| a.uri == target_uri) {
                found_index = Some(query.offset + i as i32);
                break;
            }
        }
        if found_index.is_some() || count < PAGE {
            break;
        }
        query.offset += count;
    }
    let index = found_index.context("Spotify playlist not found in your library")?;
    let op = playlist_v2::remove(&target_uri, index);
    session
        .edit_rootlist(&playlist_v2::changes(revision.as_ref(), [op]), "")
        .await
        .context("cannot remove the Spotify playlist from your library")
}

/// A Spotify station started from `seed`, in Spotify's order. Spotify answers a station whole,
/// so there's no continuation: the player starts a new station from its last song instead.
pub async fn radio(
    session: &ApiSession,
    source: &SourceId,
    device: &str,
    seed: &RadioSeed,
) -> Result<Vec<Track>> {
    let (kind, id) = match seed {
        RadioSeed::Track(id) => ("track", id.as_str()),
        RadioSeed::Album(id) => ("album", id.as_str()),
        RadioSeed::Playlist(id) => ("playlist", id.as_str()),
    };
    let station = format!("spotify:station:{kind}:{id}");
    let uris: Vec<String> = session
        .resolve_sequence(&station, device)
        .await
        .context("cannot resolve Spotify radio")?
        .tracks
        .into_iter()
        .filter_map(|track| track.uri)
        .filter(|uri| uri.starts_with("spotify:track:"))
        .take(RADIO_TRACKS)
        .collect();
    ordered_tracks(session, source, &uris).await
}

/// Reads Casita shelf and shortcut references in Spotify's order.
async fn casita(session: &ApiSession) -> Result<(Vec<String>, Vec<SectionUris>)> {
    let zone = jiff::tz::TimeZone::system();
    let response = session.home(zone.iana_name().unwrap_or("UTC")).await?;
    let feed = response.structure.context("Spotify Home has no sections")?;
    let mut shortcuts = Vec::new();
    let mut sections = Vec::new();
    for section in feed.sections {
        if let Some(shelf) = section.shortcuts {
            shortcuts.extend(uris(shelf));
        }
        if let Some(mut shelf) = section.shelf {
            let title = shelf.heading.take().map(title).unwrap_or_default();
            sections.push((title, uris(shelf)));
        }
        if let Some(single) = section.single
            && let Some(item) = single.item
        {
            let title = single.heading.map(title).unwrap_or_default();
            sections.push((title, vec![item.uri]));
        }
    }
    Ok((shortcuts, sections))
}

fn uris(shelf: CasitaShelf) -> Vec<String> {
    shelf
        .provided
        .and_then(|provided| provided.items)
        .into_iter()
        .flat_map(|items| items.entries)
        .map(|item| item.uri)
        .filter(|uri| uri.starts_with("spotify:"))
        .collect()
}

fn title(heading: Heading) -> String {
    if let Some(text) = heading.text {
        return text.text;
    }
    let Some(enriched) = heading.enriched else {
        return heading
            .with_description
            .map(|heading| heading.title)
            .or_else(|| heading.static_enriched.map(|heading| heading.text))
            .unwrap_or_default();
    };
    enriched
        .entities
        .iter()
        .enumerate()
        .fold(enriched.template, |text, (index, entity)| {
            text.replace(&format!("{{{index}}}"), &entity.name)
        })
}

/// Appends nonempty shelves with new titles and items.
fn appended(feed: &mut HomeFeed, shelves: Vec<Shelf>) {
    let mut titles: HashSet<String> = feed.shelves.iter().map(|s| s.title.clone()).collect();
    let mut shown: HashSet<String> = feed
        .shelves
        .iter()
        .flat_map(|shelf| &shelf.items)
        .map(shelf_key)
        .collect();
    for mut shelf in shelves {
        if titles.contains(&shelf.title) {
            continue;
        }
        shelf.items.retain(|item| shown.insert(shelf_key(item)));
        if !shelf.items.is_empty() {
            titles.insert(shelf.title.clone());
            feed.shelves.push(shelf);
        }
    }
}

fn shelf_key(item: &ShelfItem) -> String {
    match item {
        ShelfItem::Playlist(p) => format!("playlist:{}", p.id.as_str()),
        ShelfItem::Album(a) => format!("album:{}", a.id.as_str()),
        ShelfItem::Track(t) => format!("track:{}", t.id.as_str()),
        ShelfItem::Artist(a) => format!("artist:{}", a.id.as_str()),
    }
}

#[derive(Default)]
struct BrowsePage {
    sections: Vec<SectionUris>,
    playlists: HashMap<String, Playlist>,
}

/// A browse page's ordered sections, with the playlist cards their lists already carry.
async fn page_sections(
    session: &ApiSession,
    source: &SourceId,
    id: &str,
    media_limit: Option<usize>,
) -> Result<BrowsePage> {
    let root = browse_sections(session, source, vec![format!("spotify:genre:{id}")], false)
        .await
        .context("cannot read Spotify Browse page")?
        .pop()
        .context("Spotify omitted the Browse page")?;
    let section_uris = root
        .items
        .into_iter()
        .map(|(uri, _)| uri)
        .filter(|uri| uri.starts_with("spotify:section:"))
        .collect();
    let mut page = BrowsePage::default();
    for mut shelf in browse_sections(session, source, section_uris, true).await? {
        page.playlists.extend(std::mem::take(&mut shelf.playlists));
        page.sections.push(section(shelf, media_limit));
    }
    Ok(page)
}

struct BrowseSection {
    title: String,
    items: Vec<(String, Option<String>)>,
    playlists: HashMap<String, Playlist>,
}

/// Reads the requested Browse sections together, preserving their order.
async fn browse_sections(
    session: &ApiSession,
    source: &SourceId,
    uris: Vec<String>,
    with_cards: bool,
) -> Result<Vec<BrowseSection>> {
    if uris.is_empty() {
        return Ok(Vec::new());
    }
    let queries: Vec<_> = uris
        .into_iter()
        .map(|uri| ListQuery { uri, page: None, offset: 0 })
        .collect();
    let projection = ListProjection {
        list: &[AttributeKind::Name],
        items: if with_cards {
            &[AttributeKind::Uri, AttributeKind::FormatListAttributes]
        } else {
            &[AttributeKind::Uri]
        },
        referenced: if with_cards { &BROWSE_CARD_FIELDS } else { &[] },
    };
    session
        .get_lists(&queries, projection)
        .await?
        .into_iter()
        .map(|reply| {
            let (entity, _) = reply?;
            let title = entity.attributes.map(|a| a.name).unwrap_or_default();
            let items = entity
                .items
                .into_iter()
                .filter_map(|item| {
                    let attributes = item.attributes?;
                    let target = attributes
                        .format_attributes
                        .and_then(|mut a| a.entries.remove("target_uri"));
                    Some((attributes.uri, target))
                })
                .collect();
            let playlists = entity
                .meta_items
                .into_iter()
                .filter_map(|(uri, meta)| {
                    let id = uri.strip_prefix(PLAYLIST_PREFIX)?.to_owned();
                    let card = playlist_card(source, &id, meta.attributes?, None)?;
                    // Incomplete cards are fetched separately.
                    card.cover.is_some().then_some((uri, card))
                })
                .collect();
            Ok(BrowseSection { title, items, playlists })
        })
        .collect()
}

/// Keeps directory links and optionally limits the media on Home shelves.
fn section(section: BrowseSection, media_limit: Option<usize>) -> SectionUris {
    let mut media = 0;
    let items = section
        .items
        .into_iter()
        .filter_map(section_item)
        .filter(|_uri| {
            media += 1;
            media_limit.is_none_or(|limit| media <= limit)
        })
        .collect();
    (section.title, items)
}

fn section_item((uri, _target): (String, Option<String>)) -> Option<String> {
    match uri.split(':').nth(1)? {
        "album" | "artist" | "playlist" | "track" => Some(uri),
        _ => None,
    }
}

/// Shelves in their original order, leaving out those with no readable cards.
fn shelf_cards(sections: Vec<SectionUris>, cards: &HashMap<String, ShelfItem>) -> Vec<Shelf> {
    sections
        .into_iter()
        .filter_map(|(title, uris)| {
            let items = resolve_cards(&uris, cards);
            (!items.is_empty()).then_some(Shelf { title, items })
        })
        .collect()
}

fn resolve_cards(uris: &[String], cards: &HashMap<String, ShelfItem>) -> Vec<ShelfItem> {
    uris.iter().filter_map(|uri| cards.get(uri).cloned()).collect()
}

/// Reuses the playlist cards in hand, then reads the rest of the catalogue references.
async fn cards(
    session: &ApiSession,
    source: &SourceId,
    uris: HashSet<&str>,
    mut playlists: HashMap<String, Playlist>,
) -> Result<HashMap<String, ShelfItem>> {
    playlists.retain(|uri, _| uris.contains(uri.as_str()));
    let of = |kind: &str| -> Vec<String> {
        uris.iter()
            .filter(|uri| uri.strip_prefix("spotify:").and_then(|u| u.split_once(':')).is_some_and(|(k, _)| k == kind))
            .map(|uri| uri.to_string())
            .collect()
    };
    let list_uris: Vec<String> = of("playlist").into_iter().filter(|uri| !playlists.contains_key(uri)).collect();
    let mut cards: HashMap<String, ShelfItem> = playlists
        .into_iter()
        .map(|(uri, playlist)| (uri, ShelfItem::Playlist(playlist)))
        .collect();
    let albums: HashMap<String, AlbumMessage> = metadata(session, &of("album"), ExtensionKind::AlbumV4).await?;
    for (uri, album) in albums {
        if let Some(album) = album_from_message(&uri, &album, source, None) {
            cards.insert(uri, ShelfItem::Album(album));
        }
    }
    let artists: HashMap<String, ArtistMessage> = metadata(session, &of("artist"), ExtensionKind::ArtistV4).await?;
    for (uri, artist) in artists {
        if let Some(artist) = artist_from_message(&uri, &artist, source) {
            cards.insert(uri, ShelfItem::Artist(artist));
        }
    }
    let tracks: HashMap<String, TrackMessage> = metadata(session, &of("track"), ExtensionKind::TrackV4).await?;
    for (uri, track) in tracks {
        if let Some(track) = track_from_message(&uri, &track, source, None) {
            cards.insert(uri, ShelfItem::Track(track));
        }
    }
    let lists: HashMap<String, Attributes> = metadata(session, &list_uris, ExtensionKind::ListMetadataV2).await?;
    for (uri, attributes) in lists {
        if let Some(card) = uri
            .strip_prefix(PLAYLIST_PREFIX)
            .and_then(|id| playlist_card(source, id, attributes, None))
        {
            cards.insert(uri, ShelfItem::Playlist(card));
        }
    }
    Ok(cards)
}

/// One extension for each URI, keeping the ones Spotify answers for.
async fn metadata<M: MetadataMessage>(
    session: &ApiSession,
    uris: &[String],
    kind: ExtensionKind,
) -> Result<HashMap<String, M>> {
    let mut found = HashMap::new();
    for chunk in uris.chunks(BATCH) {
        let payloads = session
            .extended_metadata(chunk.iter().map(|uri| (uri.as_str(), kind)))
            .await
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

/// Tracks for `uris`, in their order.
async fn ordered_tracks(session: &ApiSession, source: &SourceId, uris: &[String]) -> Result<Vec<Track>> {
    let messages = metadata(session, uris, ExtensionKind::TrackV4).await?;
    Ok(crate::spotify::ordered_track_rows(uris, &messages, source))
}

fn is_editable(attributes: &Attributes, username: Option<&str>) -> bool {
    attributes
        .capabilities
        .as_ref()
        .and_then(|caps| caps.can_edit_items)
        .unwrap_or_else(|| {
            username.is_some_and(|u| !attributes.owner_username.is_empty() && attributes.owner_username == u)
        })
}

/// A projected playlist as a card.
fn playlist_card(
    source: &SourceId,
    id: &str,
    attributes: Attributes,
    username: Option<&str>,
) -> Option<Playlist> {
    if attributes.name.is_empty() {
        return None;
    }
    let editable = is_editable(&attributes, username);
    let cover = attributes
        .picture_sizes
        .as_ref()
        .and_then(|sizes| {
            let sizes = &sizes.picture_size;
            ["default", "large", "xlarge", "small"]
                .into_iter()
                .find_map(|target| {
                    sizes
                        .iter()
                        .filter(|size| size.target_name == target)
                        .find_map(|size| playlist_image(&size.url))
                })
                .or_else(|| sizes.iter().rev().find_map(|size| playlist_image(&size.url)))
        })
        .or_else(|| match std::str::from_utf8(&attributes.picture_file_id) {
            Ok(link) if link.starts_with("spotify:image:") => playlist_image(link),
            _ if attributes.picture_file_id.len() == 20 => {
                Some(format!("{}{}", image_cdn(), hex(&attributes.picture_file_id)))
            }
            _ => None,
        });
    Some(Playlist {
        id: PlaylistId::new(source.clone(), id),
        name: attributes.name,
        song_count: attributes.approximate_length.unwrap_or_default().max(0) as u32,
        cover: cover.map(|url| CoverKey::new(source.clone(), url)),
        editable,
        ..Playlist::default()
    })
}

/// A playlist picture's address as an image URL: a plain URL, a `spotify:image:` id, or the
/// four covers of a `spotify:mosaic:`.
fn playlist_image(address: &str) -> Option<String> {
    if let Some(ids) = address.strip_prefix("spotify:mosaic:") {
        let mut ids = ids.split(':');
        let images = [ids.next()?, ids.next()?, ids.next()?, ids.next()?];
        if ids.next().is_some()
            || !images
                .iter()
                .all(|id| id.len() == 40 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            return None;
        }
        return Some(format!("https://mosaic.scdn.co/640/{}", images.concat()));
    }
    if let Some(id) = address.strip_prefix("spotify:image:") {
        return (!id.is_empty()).then(|| format!("{}{id}", image_cdn()));
    }
    address.starts_with("https://").then(|| address.to_owned())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_preserves_playlist_order_and_skips_folder_markers() {
        use spotifyapis::proto::list_read_service::{ListItem, ProjectedMetaItem};
        let source = SourceId::new("spotify");
        let mut page = ListEntity::default();
        for uri in ["spotify:playlist:b", "spotify:start-group:folder", "spotify:playlist:a"] {
            page.items.push(ListItem {
                attributes: Some(Attributes { uri: uri.into(), ..Default::default() }),
            });
            page.meta_items.insert(uri.into(), ProjectedMetaItem {
                attributes: Some(Attributes {
                    name: uri.into(),
                    approximate_length: Some(23),
                    ..Default::default()
                }),
            });
        }
        let cards: Vec<_> = library_cards(&source, "omar", page).collect();
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].id, PlaylistId::new(source.clone(), "b"));
        assert_eq!(cards[1].id, PlaylistId::new(source.clone(), "a"));
        assert_eq!(cards[1].song_count, 23);
        assert!(!cards[0].editable);

        let owned = Attributes {
            name: "Owned".into(),
            owner_username: "omar".into(),
            ..Default::default()
        };
        assert!(playlist_card(&source, "o", owned, Some("omar")).unwrap().editable);

        let collab = Attributes {
            name: "Collab".into(),
            owner_username: "friend".into(),
            capabilities: Some(playlist_v2::Capabilities { can_edit_items: Some(true) }),
            ..Default::default()
        };
        assert!(playlist_card(&source, "c", collab, Some("omar")).unwrap().editable);

        let readonly = Attributes {
            name: "ReadOnly".into(),
            owner_username: "omar".into(),
            capabilities: Some(playlist_v2::Capabilities { can_edit_items: Some(false) }),
            ..Default::default()
        };
        assert!(!playlist_card(&source, "r", readonly, Some("omar")).unwrap().editable);
    }

    #[test]
    fn playlist_pictures_become_image_urls() {
        let id = "ab67706c0000da84".to_owned() + &"0".repeat(24);
        assert_eq!(playlist_image(&format!("spotify:image:{id}")), Some(format!("{}{id}", image_cdn())));
        let tile = "a".repeat(40);
        let mosaic = format!("spotify:mosaic:{tile}:{tile}:{tile}:{tile}");
        assert_eq!(playlist_image(&mosaic), Some(format!("https://mosaic.scdn.co/640/{}", tile.repeat(4))));
        assert_eq!(playlist_image("spotify:mosaic:abc"), None);
        assert_eq!(playlist_image("https://i.scdn.co/x"), Some("https://i.scdn.co/x".into()));
    }

    #[test]
    fn made_for_you_shelves_skip_titles_and_cards_already_shown() {
        let source = SourceId::new("s");
        let pl = |id: &str| ShelfItem::Playlist(Playlist { id: PlaylistId::new(source.clone(), id), ..Playlist::default() });
        let mut feed = HomeFeed { shelves: vec![Shelf { title: "Made For You".into(), items: vec![pl("a")] }], ..HomeFeed::default() };
        appended(&mut feed, vec![
            Shelf { title: "Made For You".into(), items: vec![pl("z")] },
            Shelf { title: "Daily".into(), items: vec![pl("a"), pl("b")] },
            Shelf { title: "Empty".into(), items: vec![pl("a")] },
        ]);
        let titles: Vec<_> = feed.shelves.iter().map(|s| (s.title.as_str(), s.items.len())).collect();
        assert_eq!(titles, vec![("Made For You", 1), ("Daily", 1)]);
    }
}
