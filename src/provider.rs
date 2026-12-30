//! Provider-neutral models, ids and the contract every music source implements.
//!
//! Nothing in this module names a service. `subsonic.rs` maps its wire format into
//! these types, and a later Spotify or Tidal provider maps its own the same way.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::Read;

/// The stable slug of one configured music source, such as `subsonic-1a2b3c4d`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SourceId(String);

impl SourceId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for SourceId {
    fn from(id: &str) -> Self {
        Self(id.to_owned())
    }
}

impl From<String> for SourceId {
    fn from(id: String) -> Self {
        Self(id)
    }
}

/// Which service a source talks to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    #[default]
    Subsonic,
    Spotify,
    Tidal,
    YouTube,
    AppleMusic,
    Local,
}

impl SourceKind {
    pub fn slug(self) -> &'static str {
        match self {
            SourceKind::Subsonic => "subsonic",
            SourceKind::Spotify => "spotify",
            SourceKind::Tidal => "tidal",
            SourceKind::YouTube => "youtube",
            SourceKind::AppleMusic => "apple",
            SourceKind::Local => "local",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            SourceKind::Subsonic => "Subsonic",
            SourceKind::Spotify => "Spotify",
            SourceKind::Tidal => "Tidal",
            SourceKind::YouTube => "YouTube Music",
            SourceKind::AppleMusic => "Apple Music",
            SourceKind::Local => "Local library",
        }
    }

    /// The plan a listener needs before this service hands out audio. Only for the sign-in
    /// screens, where there's no account to ask about yet: once there is one, the service
    /// refusing to play a song is what says so.
    pub fn playback_notice(self) -> Option<&'static str> {
        match self {
            SourceKind::Subsonic | SourceKind::Local => None,
            SourceKind::Spotify => Some("Playback needs Spotify Premium"),
            SourceKind::Tidal => Some("Playback needs a paid Tidal plan"),
            SourceKind::YouTube => None,
            SourceKind::AppleMusic => Some("Playback needs Apple Music + Widevine CDM"),
        }
    }
}

/// What a provider's library is made of, which decides which lists fill its pages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // Spotify and Tidal construct `Saved` when their providers land.
pub enum LibraryShape {
    /// Everything the service has, as on a Subsonic server.
    #[default]
    Catalog,
    /// What the listener saved, as on Spotify and Tidal.
    Saved,
}

/// The album views Lollypop offers, as a provider lists them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AlbumList {
    All,
    Newest,
    Recent,
    Frequent,
    Random,
}

/// An item a favorite action can act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemRef<'a> {
    Track(&'a TrackId),
    Album(&'a AlbumId),
}

/// Generates an id type whose source rides with the provider's own id.
macro_rules! id_type {
    ($name:ident) => {
        #[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name {
            pub source: SourceId,
            pub id: String,
        }

        impl $name {
            pub fn new(source: SourceId, id: impl Into<String>) -> Self {
                Self {
                    source,
                    id: id.into(),
                }
            }

            pub fn source(&self) -> &SourceId {
                &self.source
            }

            #[allow(dead_code)]
            pub fn as_str(&self) -> &str {
                &self.id
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.id)
            }
        }
    };
}

id_type!(TrackId);
id_type!(AlbumId);
id_type!(ArtistId);
id_type!(GenreId);
id_type!(CoverKey);
id_type!(PlaylistId);

/// Stable artwork identity, including songs with no album ID.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ArtworkKey {
    Album(AlbumId),
    Cover(CoverKey),
}

impl ArtworkKey {
    pub fn new(album: &AlbumId, cover: &CoverKey) -> Self {
        if album.as_str().is_empty() {
            Self::Cover(cover.clone())
        } else {
            Self::Album(album.clone())
        }
    }
}

/// A saved list of songs, in its order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Playlist {
    pub id: PlaylistId,
    pub name: String,
    pub song_count: u32,
    /// Seconds.
    pub duration: u32,
    pub cover: Option<CoverKey>,
    /// Whether this account may change it (it's someone else's on a shared server).
    pub editable: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiscTitle {
    pub disc: u32,
    pub title: String,
}

/// An artist a song or album is by, to open their page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Credit {
    pub id: ArtistId,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Album {
    /// `artist` one by one, when the source says who they are.
    pub credits: Vec<Credit>,
    pub id: AlbumId,
    pub name: String,
    pub artist: String,
    pub year: Option<i32>,
    pub song_count: u32,
    pub duration: u32,
    pub cover: Option<CoverKey>,
    pub starred: Option<String>,
    pub user_rating: u8,
    pub disc_titles: Vec<DiscTitle>,
    pub genre: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub credits: Vec<Credit>,
    pub id: TrackId,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub track: Option<u32>,
    pub disc_number: Option<u32>,
    /// Seconds.
    pub duration: u32,
    pub cover: Option<CoverKey>,
    pub album_id: AlbumId,
    pub starred: Option<String>,
    /// The source's own path for the file, when it exposes one. The tag editor needs it.
    pub location: Option<String>,
    /// The occurrence in a playlist, distinct from a song or video ID.
    pub playlist_entry: Option<String>,
    /// The codec hint the source gives the player, when it gives one.
    pub format: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Artist {
    pub id: ArtistId,
    pub name: String,
    pub album_count: u32,
    pub cover: Option<CoverKey>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Genre {
    pub id: GenreId,
    pub name: String,
    pub album_count: u32,
    pub song_count: u32,
}

/// One card of a home or mood shelf: whatever the service put in that row, so a track or an
/// artist sits beside albums and playlists (Sonora's `GenreItem`).
#[derive(Clone, Debug, PartialEq)]
pub enum ShelfItem {
    Album(Album),
    Playlist(Playlist),
    Artist(Artist),
    Track(Track),
}

/// A titled row of a service's home or mood page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shelf {
    pub title: String,
    pub items: Vec<ShelfItem>,
}

/// A streaming service's home page, as Sonora's `HomeFeed` takes it: what the listener played
/// lately (in every shape the service lists it), its quick picks, and its shelves.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HomeFeed {
    pub listen_again: Vec<ShelfItem>,
    pub quick_picks: Vec<Track>,
    pub shelves: Vec<Shelf>,
}

/// How many cards the Quick picks deck holds.
pub const DECK_LIMIT: usize = 30;

impl HomeFeed {
    fn extra_picks(&self) -> impl Iterator<Item = &Track> {
        let played: std::collections::HashSet<&TrackId> = self.listen_again.iter()
            .take(DECK_LIMIT)
            .filter_map(|item| match item {
                ShelfItem::Track(track) => Some(&track.id),
                _ => None,
            })
            .collect();
        self.quick_picks.iter()
            .filter(move |track| !played.contains(&track.id))
            .take(DECK_LIMIT.saturating_sub(self.listen_again.len()))
    }

    /// Reserve space for the deck without cloning offscreen artwork and tracks.
    pub fn deck_len(&self) -> usize {
        self.listen_again.len().min(DECK_LIMIT) + self.extra_picks().count()
    }

    /// The Quick picks deck: what was played lately, then the picks not already among it
    /// (Sonora's `Home::merge`).
    pub fn deck(&self) -> Vec<ShelfItem> {
        self.listen_again.iter().take(DECK_LIMIT).cloned()
            .chain(self.extra_picks().cloned().map(ShelfItem::Track))
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.listen_again.is_empty() && self.quick_picks.is_empty() && self.shelves.is_empty()
    }
}

/// What a radio station is started from.
#[derive(Clone, Debug, PartialEq)]
pub enum RadioSeed {
    Track(TrackId),
    Album(AlbumId),
    Playlist(PlaylistId),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchResults {
    pub artists: Vec<Artist>,
    pub albums: Vec<Album>,
    pub tracks: Vec<Track>,
    pub videos: Vec<Track>,
}

/// Snapshot captured when the listener chose a row to remove.
pub struct PlaylistRemoval {
    pub index: usize,
    pub tracks: Vec<TrackId>,
    pub entry: Option<String>,
}

impl PlaylistRemoval {
    pub fn new(playlist: &PlaylistId, tracks: &[Track], index: usize) -> Option<Self> {
        let row = tracks.get(index)?;
        let multi_source = playlist.source().as_str() == crate::buckets::BUCKET_SOURCE_ID;
        if !multi_source && tracks.iter().any(|t| t.id.source() != playlist.source()) { return None; }
        Some(Self {
            index,
            tracks: tracks.iter().map(|t| t.id.clone()).collect(),
            entry: row.playlist_entry.clone(),
        })
    }

    pub fn matches(&self, latest: &[Track]) -> bool {
        self.tracks.iter().eq(latest.iter().map(|t| &t.id))
    }
}

#[test]
fn playlist_removal_pins_the_occurrence_and_rejects_changed_order() {
    let playlist = PlaylistId::new("a".into(), "p");
    let track = |id: &str, entry: &str| Track {
        id: TrackId::new("a".into(), id), playlist_entry: Some(entry.to_owned()), ..Default::default()
    };
    let mut songs = vec![track("x", "1"), track("y", "2"), track("x", "3")];
    let removal = PlaylistRemoval::new(&playlist, &songs, 2).unwrap();
    assert_eq!(removal.entry.as_deref(), Some("3"));
    assert!(removal.matches(&songs));
    songs.swap(1, 2);
    assert!(!removal.matches(&songs));
    songs[0].id = TrackId::new("b".into(), "x");
    assert!(PlaylistRemoval::new(&playlist, &songs, 0).is_none());
}

/// The bytes of one track as the provider hands them to the decoder.
pub struct AudioStream {
    pub length: Option<u64>,
    pub format: String,
    pub body: Box<dyn Read + Send>,
    /// How to open the same bytes again from an offset, if the source can (an HTTP range
    /// request, a file seek): seeking then jumps straight there. Needs `length`.
    pub reopen: Option<Reopen>,
    /// Continuous broadcast whose read waits for more audio.
    pub live: bool,
}

/// Opens a track's bytes from a byte offset.
pub type Reopen = std::sync::Arc<dyn Fn(u64) -> anyhow::Result<Box<dyn Read + Send>> + Send + Sync>;

/// One configured music source. Blocking: call it from a background task.
pub trait Provider: Send + Sync {
    fn id(&self) -> &SourceId;

    fn kind(&self) -> SourceKind;

    /// What the source switcher shows.
    fn name(&self) -> &str;

    fn shape(&self) -> LibraryShape;

    fn ping(&self) -> Result<()>;

    fn albums(&self, which: AlbumList) -> Result<Vec<Album>>;

    fn album(&self, id: &AlbumId) -> Result<(Album, Vec<Track>)>;

    fn artists(&self) -> Result<Vec<Artist>>;

    fn artist_albums(&self, id: &ArtistId) -> Result<Vec<Album>>;

    fn genres(&self) -> Result<Vec<Genre>>;

    /// The albums of one genre. A provider whose library has no genres answers empty.
    fn genre_albums(&self, _genre: &GenreId) -> Result<Vec<Album>> {
        Ok(Vec::new())
    }

    /// The albums released between `from` and `to`. A provider that does not browse by
    /// year answers empty.
    fn year_albums(&self, _from: u16, _to: u16) -> Result<Vec<Album>> {
        Ok(Vec::new())
    }

    fn search(&self, query: &str) -> Result<SearchResults>;

    fn starred(&self) -> Result<SearchResults>;

    fn set_rating(&self, album: &AlbumId, rating: u8) -> Result<()>;

    fn set_starred(&self, item: ItemRef<'_>, on: bool) -> Result<()>;

    fn scrobble(&self, track: &TrackId, submission: bool) -> Result<()>;

    fn cover(&self, cover: &CoverKey, size: u32) -> Result<Vec<u8>>;

    /// An address anyone may load the album's cover from (a streaming service's image CDN,
    /// Navidrome's public image links), for Discord to show. Never one carrying the login.
    /// May ask the source over the network, so it's called off the UI thread.
    fn public_cover(&self, _cover: Option<&CoverKey>, _album: &AlbumId) -> Option<String> {
        None
    }

    fn audio(&self, track: &Track) -> Result<AudioStream>;

    /// Signs the service's own player, listening on this local port, in as this account.
    fn sign_in_player(&self, _port: u16) -> Result<()> {
        anyhow::bail!("this source has no player of its own")
    }

    /// The song's lyrics, if the source has any of its own.
    fn lyrics(&self, _track: &Track) -> Result<Option<crate::lyrics::Lyrics>> {
        Ok(None)
    }

    /// Whether the source exposes files this app can edit tags in.
    fn edits_files(&self) -> bool {
        true
    }

    /// Whether the source has a home page of its own (recommendations, mixes, what was
    /// played lately), shown first instead of library lists.
    fn has_home(&self) -> bool {
        false
    }

    fn has_moods(&self) -> bool {
        false
    }

    /// The home page, handed to `sink` as it arrives: each call carries the whole feed so far,
    /// so the page draws its first shelves before its last have come.
    fn home(&self, _sink: &mut dyn FnMut(HomeFeed)) -> Result<()> {
        Ok(())
    }

    /// The service's moods and genres to browse, each opened with `mood`.
    fn moods(&self) -> Result<Vec<Genre>> {
        Ok(Vec::new())
    }

    /// One mood or genre's page, as shelves.
    fn mood(&self, _id: &GenreId) -> Result<Vec<Shelf>> {
        Ok(Vec::new())
    }

    /// Whether the source can play a radio of similar tracks.
    fn has_radio(&self) -> bool {
        false
    }

    /// The next tracks of a radio started from `seed`, and where the station goes on from
    /// (none when it has nothing more). `from` is the last answer's continuation.
    fn radio(&self, _seed: &RadioSeed, _from: Option<&str>) -> Result<(Vec<Track>, Option<String>)> {
        anyhow::bail!("this source has no radio")
    }

    /// Whether the source keeps playlists. The rest of the playlist calls only answer when
    /// it does.
    fn has_playlists(&self) -> bool {
        false
    }

    /// Reading playlists need not grant permission to add tracks or create lists.
    fn can_add_to_playlists(&self) -> bool {
        false
    }

    fn playlists(&self) -> Result<Vec<Playlist>> {
        Ok(Vec::new())
    }

    /// A playlist and its songs, in order.
    fn playlist(&self, _id: &PlaylistId) -> Result<(Playlist, Vec<Track>)> {
        anyhow::bail!("this source has no playlists")
    }

    /// A new playlist called `name` holding `songs`, in order.
    fn create_playlist(&self, _name: &str, _songs: &[TrackId]) -> Result<PlaylistId> {
        anyhow::bail!("this source has no playlists")
    }

    /// Remove only the occurrence the user saw.
    fn remove_playlist_entry(&self, _id: &PlaylistId, _row: &PlaylistRemoval) -> Result<()> {
        anyhow::bail!("this source cannot remove playlist entries")
    }

    fn update_playlist(
        &self,
        _id: &PlaylistId,
        _name: Option<&str>,
        _add: &[TrackId],
    ) -> Result<()> {
        anyhow::bail!("this source has no playlists")
    }

    /// Whether `reorder_playlist` is supported for editable playlists on this source.
    fn can_reorder_playlists(&self) -> bool {
        false
    }

    /// Moves the track at `from` to `to` within `id`.
    fn reorder_playlist(&self, _id: &PlaylistId, _from: usize, _to: usize) -> Result<()> {
        anyhow::bail!("this source cannot reorder playlists")
    }

    fn delete_playlist(&self, _id: &PlaylistId) -> Result<()> {
        anyhow::bail!("this source has no playlists")
    }

    /// Whether the source can rate albums.
    fn rates_albums(&self) -> bool {
        true
    }

    /// Prevent in-flight writes from recreating local state after the source is removed.
    fn before_removal(&self) {}

    fn start_scan(&self) -> Result<()> {
        anyhow::bail!("this source cannot scan")
    }

    /// Refreshes the locally cached view of a source library. Defaults to a full scan for
    /// providers whose index is built from local files.
    fn refresh_library(&self) -> Result<()> {
        self.start_scan()
    }

    fn scanning(&self) -> Result<bool> {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_carry_their_source() {
        let a = TrackId::new(SourceId::new("subsonic-a"), "42");
        let b = TrackId::new(SourceId::new("subsonic-b"), "42");
        assert_eq!(a.as_str(), "42");
        assert_eq!(a.source().as_str(), "subsonic-a");
        assert_ne!(a, b);
    }

    #[test]
    fn source_id_is_a_json_string() {
        let id = SourceId::new("subsonic-a");
        assert_eq!(serde_json::to_string(&id).unwrap(), "\"subsonic-a\"");
        assert_eq!(
            serde_json::from_str::<SourceId>("\"subsonic-a\"").unwrap(),
            id
        );
    }

    #[test]
    fn source_kind_serializes_lowercase() {
        assert_eq!(
            serde_json::to_string(&SourceKind::Tidal).unwrap(),
            "\"tidal\""
        );
    }

    #[test]
    fn trait_is_object_safe() {
        fn takes(_: &dyn Provider) {}
        let _ = takes;
    }
}
