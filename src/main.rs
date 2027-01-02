// Release builds are GUI apps on Windows, so no console window opens with them;
// the login/logout commands borrow the terminal they're run from instead.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod config;
mod apple;
mod audio_tap;
mod buckets;
mod discord;
mod input;
mod aero;
#[cfg(windows)]
mod aero_layer;
mod particles;
mod icons;
mod local;
#[cfg(any(target_os = "windows", target_os = "linux"))]
mod liquid_glass;
mod lyrics;
#[cfg(target_os = "macos")]
mod mac_backdrop;
#[cfg(target_os = "macos")]
mod mac_lyrics;
#[cfg(target_os = "macos")]
mod mac_xrb;
#[cfg(target_os = "macos")]
mod mac_media;
#[cfg(windows)]
mod win_media;
mod musicbrainz;
mod palette;
mod provider;
mod queue;
mod scrobble;
mod soloist;
mod sources;
mod spotify;
mod spotify_home;
mod stream;
mod subsonic;
mod tags;
mod tidal;
mod youtube;
mod youtube_home;
mod youtube_webview;
mod ui;
mod update;
mod xrb;

use anyhow::Result;
use sources::Sources;
use std::io::{BufRead, IsTerminal};

const USAGE: &str = "usage:
  LARPlayer                                        open the player
  LARPlayer login <server-url> <user> [--api-key]  connect to a Navidrome/Subsonic server
  LARPlayer logout                                 forget the active source and its password";

fn main() -> Result<()> {
    if let Some(cdm) = widevine::hosted() {
        return widevine::host(&cdm);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(all(windows, not(debug_assertions)))]
    if !args.is_empty() {
        attach_console();
    }
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] => ui::run(),
        ["login", server, user, rest @ ..] => login(server, user, rest.contains(&"--api-key"))?,
        ["logout"] => logout()?,
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
    Ok(())
}

#[cfg(all(windows, not(debug_assertions)))]
fn attach_console() {
    unsafe extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    // SAFETY: plain Win32 call; failing (no parent console) just leaves output unattached.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// Reads the secret from the terminal, or from stdin when piped.
fn login(server: &str, user: &str, api_key: bool) -> Result<()> {
    let server = config::normalize_server(server);
    let secret = if std::io::stdin().is_terminal() {
        rpassword::prompt_password(if api_key { "API key: " } else { "Password: " })?
    } else {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        // PowerShell can put a byte-order mark in front of piped text.
        line.trim_start_matches('\u{feff}')
            .trim_end_matches(['\r', '\n'])
            .to_string()
    };
    let mut sources = Sources::load();
    sources.sign_in_subsonic(&server, user, &secret, api_key)?;
    println!("Connected to {server}");
    Ok(())
}

fn logout() -> Result<()> {
    let mut sources = Sources::load();
    let Some(id) = sources.active_id().cloned() else {
        println!("Not signed in to any source");
        return Ok(());
    };
    let name = sources
        .provider(&id)
        .map(|provider| provider.name().to_owned())
        .unwrap_or_else(|| id.to_string());
    sources.remove(&id)?;
    println!("Logged out of {name}");
    Ok(())
}
