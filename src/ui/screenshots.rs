//! Offline Now Playing scenes for scripts/screenshots.ps1.
use super::*;
use std::sync::OnceLock;

// The script starts one isolated test process per window. Keep the progress bar
// and lyric highlight still while the real theme layers animate.
pub(super) static POSITION: OnceLock<Duration> = OnceLock::new();

#[test]
#[ignore = "opens a GPUI window; run via scripts/screenshots.ps1"]
fn capture() {
    let folder = PathBuf::from(std::env::var_os("LARPLAYER_CONFIG_DIR").unwrap());
    std::fs::create_dir(&folder).expect("expected a fresh screenshot profile");
    let name = std::env::var("LARPLAYER_SCREENSHOT").unwrap();
    let (theme, song) = name.rsplit_once('-').unwrap();
    let mut settings = Settings {
        check_updates: false,
        discord: false,
        lyrics_online: false,
        pause_unfocused: false,
        sidebar: SidebarMode::Rail,
        volume: 0.69,
        shuffle: Shuffle::Albums,
        ..Settings::default()
    };
    match theme {
        "ribbon" | "ribbon-classic" => {
            settings.theme = Theme::Xrb;
            settings.xrb.harmony = true;
            if theme == "ribbon-classic" {
                settings.xrb.style = config::XrbStyle::Classic;
            }
        }
        "aero-aurora" | "aero-skyline" => {
            settings.theme = Theme::Aero;
            settings.aero.album = true;
            if theme == "aero-skyline" {
                settings.aero.style = AeroStyle::Skyline;
                (settings.aero.back_hue, settings.aero.streak_hue) = AeroStyle::Skyline.hues();
            }
        }
        "album-colours" => settings.theme = Theme::Album,
        "stereo98" => {
            settings.theme = Theme::Stereo98;
            settings.sidebar = SidebarMode::Full;
        }
        _ => panic!("unknown screenshot theme {theme}"),
    }
    let seconds = match song {
        "colour" => {
            settings.now_playing_tab = NowPlayingTab::UpNext;
            45
        }
        "monochrome" => 91,
        _ => panic!("unknown screenshot song {song}"),
    };
    settings.save().unwrap();
    POSITION.set(Duration::from_secs(seconds)).unwrap();
    run();
}

pub(super) fn prepare(main: &mut Main, cx: &mut Context<Main>) {
    main.audio = None;
    main.view = View::NowPlaying;
    let colour = main.settings.now_playing_tab == NowPlayingTab::UpNext;
    let (title, artist, duration, variant) = if colour {
        ("Graces of Heaven", "aran", 378, "colour")
    } else {
        ("Disconnect", "Hollow Crown", 198, "monochrome")
    };

    // Both original Ribbon shots have an unobstructed 420px cover. Always
    // sample the first release so subsequent runs don't recompress the input.
    let original = std::process::Command::new("git")
        .args([
            "show",
            &format!(
                "8d767acfa9e5b388cfe0c5f7d3b07763bf8ab51e:assets/screenshots/ribbon-{variant}.webp"
            ),
        ])
        .output()
        .unwrap();
    assert!(
        original.status.success(),
        "first release missing from Git history"
    );
    let art = image::load_from_memory(&original.stdout)
        .unwrap()
        .crop_imm(87, 73, 420, 420);
    let key = CoverKey::new("readme".into(), title);
    let mut bytes = std::io::Cursor::new(Vec::new());
    art.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    for side in [NP_COVER_MAX, 52.] {
        let edge = main.cover_edge(side);
        let (cover, pixels) = prepared_cover(bytes.get_ref().clone(), edge).unwrap();
        COVER_PIXELS.with_borrow_mut(|cache| cache.insert(cover.image.id, pixels));
        main.covers
            .insert((key.clone(), edge), CoverState::Ready(cover), cx);
    }
    let song = Track {
        id: TrackId::new("readme".into(), title),
        title: title.into(),
        artist: artist.into(),
        album: title.into(),
        album_id: AlbumId::new("readme".into(), title),
        duration,
        cover: Some(key),
        starred: colour.then(String::new),
        ..Default::default()
    };
    if colour {
        let mut tracks = vec![song];
        for (title, artist, album, duration) in [
            ("Comet Coaster", "DJ Noriken, aran", "Comet Coaster", 150),
            ("Gate One", "aran", "Gate One", 138),
            ("GRiDGALAXY - Nhato Remix", "aran, Nhato", "ARCHVS", 317),
            ("Decadence 2189", "aran", "Decadence 2189", 221),
            ("Chaotic Neutral", "aran", "Chaotic Neutral", 148),
            ("Omen of Light", "aran", "Omen of Light", 178),
            ("à la mode", "aran", "à la mode", 133),
            ("Maholova", "aran", "Maholova", 140),
            ("The Vividness of Memory", "aran", "Bright Colors", 367),
            ("KALACAKLA", "aran, lapix", "ARCHVS", 271),
        ] {
            tracks.push(Track {
                id: TrackId::new("readme".into(), title),
                title: title.into(),
                artist: artist.into(),
                album: album.into(),
                duration,
                ..Default::default()
            });
        }
        let playlist = main
            .buckets
            .create("This Is aran", &tracks, vec![])
            .unwrap()
            .as_playlist();
        main.queue.play_playlist(playlist, tracks, 0);
    } else {
        let lrc =
            std::fs::read_to_string(std::env::var_os("LARPLAYER_SCREENSHOT_LRC").unwrap()).unwrap();
        let lyrics = crate::lyrics::parse(&lrc).expect("expected Disconnect lyrics");
        assert!(lyrics.synced);
        main.lyrics
            .insert(song.id.clone(), Some(Some(Arc::new(lyrics))));
        main.queue.play(vec![song], 0);
    }
}
