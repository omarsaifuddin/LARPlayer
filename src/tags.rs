//! Read and write tags in audio files with lofty, and find a server's file on this PC.

use anyhow::{Context, Result, bail};
use lofty::config::WriteOptions;
use lofty::prelude::*;
use lofty::tag::Tag;
use lofty::tag::items::Timestamp;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

/// The tags LARPlayer edits. On writing, `None` leaves a tag as it is and an empty
/// string removes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fields {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub genre: Option<String>,
    pub year: Option<u16>,
    pub track: Option<u32>,
    pub track_total: Option<u32>,
    pub disc: Option<u32>,
    pub disc_total: Option<u32>,
    /// What Picard writes, so other tools recognise the match.
    pub musicbrainz_release: Option<String>,
    pub musicbrainz_recording: Option<String>,
}

/// The tag editor's text for one song, as typed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Form {
    pub album: String,
    pub album_artist: String,
    pub year: String,
    pub genre: String,
    pub disc: String,
    pub track: String,
    pub title: String,
    pub artist: String,
}

/// The tags to write for one song: only what changed since `before`. Text is written as
/// typed (cleared clears the tag); a number that doesn't parse is left alone.
pub fn changes(before: &Form, after: &Form) -> Fields {
    let text = |a: &str, b: &str| (a != b).then(|| b.trim().to_string());
    fn number<T: std::str::FromStr>(a: &str, b: &str) -> Option<T> {
        if a == b { None } else { b.trim().parse().ok() }
    }
    Fields {
        title: text(&before.title, &after.title),
        artist: text(&before.artist, &after.artist),
        album: text(&before.album, &after.album),
        album_artist: text(&before.album_artist, &after.album_artist),
        genre: text(&before.genre, &after.genre),
        year: number(&before.year, &after.year),
        track: number(&before.track, &after.track),
        disc: number(&before.disc, &after.disc),
        ..Default::default()
    }
}

#[cfg(test)] // the tests check writes with it
pub fn read(path: &Path) -> Result<Fields> {
    let file = lofty::read_from_path(path).with_context(|| format!("reading {}", path.display()))?;
    let Some(tag) = file.primary_tag().or(file.first_tag()) else { return Ok(Fields::default()) };
    let text = |key| tag.get_string(key).map(str::to_string);
    Ok(Fields {
        title: tag.title().map(|t| t.into_owned()),
        artist: tag.artist().map(|t| t.into_owned()),
        album: tag.album().map(|t| t.into_owned()),
        album_artist: text(ItemKey::AlbumArtist),
        genre: tag.genre().map(|t| t.into_owned()),
        year: tag.date().map(|d| d.year),
        track: tag.track(),
        track_total: tag.track_total(),
        disc: tag.disk(),
        disc_total: tag.disk_total(),
        musicbrainz_release: text(ItemKey::MusicBrainzReleaseId),
        musicbrainz_recording: text(ItemKey::MusicBrainzRecordingId),
    })
}

/// Write `fields` into the file at `path`. A copy is tagged and then renamed over the
/// original, so a failed write (a full disk, a dropped network share) never leaves the
/// original half-written.
pub fn write(path: &Path, fields: &Fields) -> Result<()> {
    let ext = path.extension().context("missing audio extension")?.to_string_lossy();
    // Same folder (so the rename is atomic) and same extension (lofty goes by it).
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let copy = loop {
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = path.with_file_name(format!(".larplayer-tmp-{}-{id}.{ext}", std::process::id()));
        match std::fs::File::create_new(&candidate) {
            Ok(_) => break candidate,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    };
    let tagged = (|| -> Result<()> {
        std::fs::copy(path, &copy).with_context(|| format!("copying {}", path.display()))?;
        let mut file = lofty::read_from_path(&copy)?;
        if file.primary_tag().is_none() {
            let kind = file.primary_tag_type();
            file.insert_tag(Tag::new(kind));
        }
        let tag = file.primary_tag_mut().context("this format can't hold tags")?;
        apply(tag, fields);
        tag.save_to(&mut OpenOptions::new().read(true).write(true).open(&copy)?, WriteOptions::default())?;
        std::fs::rename(&copy, path).with_context(|| format!("replacing {}", path.display()))
    })();
    if tagged.is_err() {
        std::fs::remove_file(&copy).ok();
    }
    tagged.with_context(|| format!("tagging {}", path.display()))
}

fn apply(tag: &mut Tag, f: &Fields) {
    macro_rules! text {
        ($value:expr, $set:ident, $remove:ident) => {
            match $value.as_deref() {
                Some("") => tag.$remove(),
                Some(v) => tag.$set(v.to_string()),
                None => {}
            }
        };
    }
    text!(f.title, set_title, remove_title);
    text!(f.artist, set_artist, remove_artist);
    text!(f.album, set_album, remove_album);
    text!(f.genre, set_genre, remove_genre);
    for (value, key) in [
        (&f.album_artist, ItemKey::AlbumArtist),
        (&f.musicbrainz_release, ItemKey::MusicBrainzReleaseId),
        (&f.musicbrainz_recording, ItemKey::MusicBrainzRecordingId),
    ] {
        match value.as_deref() {
            Some("") => tag.remove_key(key),
            Some(v) => {
                tag.insert_text(key, v.to_string());
            }
            None => {}
        }
    }
    if let Some(year) = f.year {
        tag.set_date(Timestamp { year, ..Default::default() });
    }
    if let Some(n) = f.track {
        tag.set_track(n);
    }
    if let Some(n) = f.track_total {
        tag.set_track_total(n);
    }
    if let Some(n) = f.disc {
        tag.set_disk(n);
    }
    if let Some(n) = f.disc_total {
        tag.set_disk_total(n);
    }
}

/// Map only an exact library-relative path or an explicitly mapped server path.
/// Interpret both separators even when the server and client use different OSes.
fn locate(folder: &Path, root: &Path, prefix: &str, path: &str) -> Option<PathBuf> {
    let path = path.replace('\\', "/");
    let prefix = prefix.replace('\\', "/");
    let absolute = path.starts_with('/') || path.as_bytes().get(1) == Some(&b':');
    let relative = if absolute {
        if prefix.is_empty() {
            // Absolute paths are only usable directly inside this selected root.
            let child = Path::new(&path).strip_prefix(folder).ok()?;
            child.to_str()?
        } else {
            path.strip_prefix(prefix.trim_end_matches('/'))?.strip_prefix('/')?
        }
    } else {
        &path
    };
    let mut file = root.to_owned();
    for part in relative.split('/') {
        if matches!(part, "" | "." | "..") || part.contains(':') {
            return None;
        }
        file.push(part);
    }
    let target = file.canonicalize().ok()?;
    (target.starts_with(root) && target.is_file()).then_some(target)
}

/// Local IDs are native relative paths. A server mapping uses Some("") for no prefix.
pub fn resolve_files(folder: &Path, prefix: Option<&str>, paths: &[String]) -> Result<Vec<Option<PathBuf>>> {
    check_root(folder)?;
    let root = folder.canonicalize()?;
    let mut seen = std::collections::HashSet::new();
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let file = match prefix {
            Some(prefix) => locate(folder, &root, prefix, path),
            None => {
                let relative = Path::new(path);
                if relative.components().any(|part| !matches!(part, std::path::Component::Normal(_))) {
                    None
                } else {
                    root.join(relative).canonicalize().ok().filter(|p| p.starts_with(&root) && p.is_file())
                }
            }
        };
        if let Some(target) = &file && !seen.insert(target.clone()) {
            bail!("Two tracks point to the same file. Check the library mapping before saving.");
        }
        files.push(file);
    }
    Ok(files)
}

/// Check the folder exists before searching it, for a clear message.
pub fn check_root(root: &Path) -> Result<()> {
    if !root.is_dir() {
        bail!("{} isn't a folder this PC can see", root.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ext: &str, dir: &Path) -> PathBuf {
        let path = dir.join(format!("song.{ext}"));
        std::fs::copy(format!("tests/fixtures/silence.{ext}"), &path).unwrap();
        path
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("larplayer-test-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn writes_and_reads_back_every_format() {
        let dir = temp_dir("formats");
        for ext in ["flac", "mp3", "m4a", "ogg"] {
            let path = sample(ext, &dir);
            let fields = Fields {
                title: Some("Felicidade".into()),
                artist: Some("Diverse System".into()),
                album: Some("AD:HOUSE 11".into()),
                album_artist: Some("Diverse System".into()),
                genre: Some("House".into()),
                year: Some(2023),
                track: Some(1),
                track_total: Some(13),
                disc: Some(2),
                disc_total: Some(2),
                musicbrainz_release: Some("6f7c0a1e-0000-4000-8000-000000000000".into()),
                musicbrainz_recording: Some("0b0c0a1e-0000-4000-8000-000000000000".into()),
            };
            write(&path, &fields).unwrap();
            assert_eq!(read(&path).unwrap(), fields, "{ext}");
            // Only what's given changes; an empty string clears.
            write(&path, &Fields { disc: Some(1), genre: Some(String::new()), ..Default::default() }).unwrap();
            let again = read(&path).unwrap();
            assert_eq!((again.disc, again.genre, again.title.as_deref()), (Some(1), None, Some("Felicidade")), "{ext}");
            assert!(std::fs::read_dir(&dir).unwrap().all(|entry| {
                !entry.unwrap().file_name().to_string_lossy().starts_with(".larplayer-tmp")
            }));
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_failed_write_leaves_the_original_alone() {
        let dir = temp_dir("failed");
        let path = dir.join("not-audio.flac");
        std::fs::write(&path, b"definitely not a flac file").unwrap();
        assert!(write(&path, &Fields { title: Some("x".into()), ..Default::default() }).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"definitely not a flac file");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn only_edited_fields_are_written() {
        let before = Form { album: "AD:HOUSE 11".into(), year: "2023".into(), disc: "1".into(), track: "1".into(), title: "Felicidade".into(), genre: "House".into(), ..Default::default() };
        assert_eq!(changes(&before, &before), Fields::default());
        let after = Form { disc: "2".into(), title: " Felicidade ".into(), genre: String::new(), year: "twenty".into(), ..before.clone() };
        let fields = changes(&before, &after);
        assert_eq!(fields.disc, Some(2));
        assert_eq!(fields.title.as_deref(), Some("Felicidade"), "trimmed");
        assert_eq!(fields.genre.as_deref(), Some(""), "cleared, so removed");
        assert_eq!(fields.year, None, "not a number: left alone");
        assert_eq!((fields.album, fields.track), (None, None));
    }

    #[test]
    fn locates_relative_and_absolute_server_paths() {
        let root = temp_dir("locate");
        let album = root.join("Diverse System").join("AD-HOUSE 11");
        std::fs::create_dir_all(&album).unwrap();
        std::fs::write(album.join("01.flac"), b"").unwrap();
        let want = Some(album.join("01.flac").canonicalize().unwrap());
        let find = |prefix: &str, path: &str| {
            resolve_files(&root, Some(prefix), &[path.to_owned()]).unwrap().remove(0)
        };
        let relative = "Diverse System/AD-HOUSE 11/01.flac";
        assert_eq!(find("", relative), want);
        let local = resolve_files(&root, None, &[relative.into(), "../01.flac".into()]).unwrap();
        assert_eq!(local, vec![want.clone(), None]);
        assert_eq!(find("", album.join("01.flac").to_str().unwrap()), want);
        assert_eq!(find("/music/library", &format!("/music/library/{relative}")), want);
        assert_eq!(find(r"C:\Music", r"C:\Music\Diverse System\AD-HOUSE 11\01.flac"), want);
        assert_eq!(find("", &format!("/music/library/{relative}")), None);
        assert_eq!(find("/music", &format!("/music2/{relative}")), None);
        assert_eq!(find("", &format!("Missing/{relative}")), None);
        std::fs::write(root.join("01.flac"), b"").unwrap();
        assert_eq!(find("", "OtherArtist/OtherAlbum/01.flac"), None);
        assert_eq!(find("", r"OtherArtist\OtherAlbum\01.flac"), None);
        assert_eq!(find("", "Diverse System/../01.flac"), None);
        assert_eq!(find("", "01.flac"), Some(root.join("01.flac").canonicalize().unwrap()));
        assert!(resolve_files(&root, Some(""), &[relative.into(), relative.into()]).is_err());
        std::fs::remove_dir_all(root).ok();
    }
}
