<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/larplayer-wordmark-light.svg">
    <img alt="LARPlayer" src="assets/larplayer-wordmark-dark.svg" width="360">
  </picture>
</p>

<h2 align="center">Aesthetic LARPware For The New Age</h2> 

A desktop music player in Rust and [GPUI](https://github.com/zed-industries/gpui) made for LARP. Supports local files, Subsonic, and external providers. Its
behaviour follows [Lollypop](https://gitlab.gnome.org/World/lollypop) and [Sonora](https://github.com/sonorahq/sonora).

## Themes that follow the music

LARPlayer takes its colours from the album that's playing, down to the glass icons and sliders. On Windows, the minimize,
maximize and close buttons follow the theme too.

| Ribbon (Modern) | Ribbon (Classic) |
|---|---|
| ![Modern waves in red behind the Graces of Heaven queue](assets/screenshots/ribbon-colour.webp) | ![Classic ribbon in red behind the Graces of Heaven queue](assets/screenshots/ribbon-classic-colour.webp) |
| ![Modern waves in grey behind synced lyrics for Disconnect](assets/screenshots/ribbon-monochrome.webp) | ![Classic ribbon in grey behind synced lyrics for Disconnect](assets/screenshots/ribbon-classic-monochrome.webp) |

Aero carries the album colour through to its glass icons and sliders. With a monochrome cover,
Aurora falls back to green and Skyline to blue. Default stays grey.

| Aero (Aurora) | Default |
|---|---|
| ![Red Aurora with soap bubbles bending the Graces of Heaven cover](assets/screenshots/aero-aurora-colour.webp) | ![Default in grey with the Disconnect cover and lyrics](assets/screenshots/album-colours-monochrome.webp) |

| Aero (Aurora) | Aero (Skyline) |
|---|---|
| ![Green Aurora with the Disconnect cover and lyrics](assets/screenshots/aero-aurora-monochrome.webp) | ![Blue Skyline with the Disconnect cover and lyrics](assets/screenshots/aero-skyline-monochrome.webp) |

## Before you add a streaming service

LARPlayer isn't made, endorsed or supported by Spotify, Tidal, Google or any other company named
here, and it isn't one of their partner apps. It talks to their services the way their own apps
do, and signs in to Spotify and Tidal with those apps' own client IDs. 

That being said:

- **You need a subscription for Tidal or Spotify.** Playing music needs Spotify Premium or a paid Tidal plan, and
  LARPlayer plays only what that plan includes.
- LARPLayer has no functionality to circumvent, bypass or break encryption/DRM protections on copyrighted material and never will. 
- **It can stop working at any time**, when a service changes something or blocks it.
- **It may go against a service's terms**, and a service can act against an account over that.
  Read the terms and decide for yourself: you use LARPlayer at your own risk.

LARPlayer comes with NO warranty, and its authors accept no liability for what comes of using it,
as far as the law allows (sections 15 and 16 of the [licence](COPYING)). Product names and
trademarks belong to their owners. If you have ideas for a feature or feedback, please feel free
to create an issue on this repo or contact via email.

## What leaves your computer

LARPlayer has no server of its own and collects nothing about you: no analytics or crash
reports. It talks to these:

| Where | What It Sends | When |
|---|---|---|
| The music sources you add | Your sign-in, your searches and what you play | While you use them |
| Spotify, through its own player Soloist | Your Soloist key, your sign-in and what you play. LARPlayer downloads Soloist from Spotify and keeps it up to date, and it shows up as a device called LARPlayer on your network and in your Spotify apps while it runs | Only if you set it up, for accounts Spotify doesn't let play in other apps |
| Discord, through its app on your computer | The song's title and artist, how far in you are, and its cover's public link on Spotify, Tidal or YouTube Music. The album and the source too, if you turn those on | While a song plays. **On** unless you turn it off |
| Discord | A public link to the cover on your own server. **The link contains the server's address** | Only if you turn on *Show covers from your Subsonic server* |
| Apple (itunes.apple.com) | The song's artist and album, to find a cover for Discord | Only if you turn on *find the cover on iTunes* |
| LRCLIB (lrclib.net) | The song's artist, title, album and length, to find its lyrics | When the song's source has no lyrics. **On** unless you turn it off |
| MusicBrainz | The artist and album you're tagging | When you press *Find on MusicBrainz* |
| GitHub (api.github.com) | A request for the latest release, with nothing about you | When LARPlayer starts, **on** unless you turn it off, and when you press *Check now* |

The Discord switches are in Settings → Integrations, and the lyrics one is in Settings → Playback. The update check is in Settings → Interface.

## Check a download

Releases are built on GitHub from the tagged source and signed with
[Sigstore](https://www.sigstore.dev). To check that a file really came from here, with the
[GitHub CLI](https://cli.github.com):

```sh
gh attestation verify LARPlayer-<version>-x64.msi -R omarsaifuddin/LARPlayer
```

Windows and macOS don't read those signatures, so both warn about an unknown developer the first
time. On Windows, choose **More info → Run anyway**. On macOS, open LARPlayer once, then choose
**Open Anyway** in System Settings → Privacy & Security.

## Installing on Linux

### Prebuilt binary (x86_64)

Download `LARPlayer-<version>-x86_64-unknown-linux-gnu` from the
[Releases](https://github.com/omarsaifuddin/LARPlayer/releases) page, mark it executable, and run
it:

```sh
chmod +x LARPlayer-<version>-x86_64-unknown-linux-gnu
./LARPlayer-<version>-x86_64-unknown-linux-gnu
```

Runtime dependencies: `glibc`, ALSA/PipeWire, D-Bus, Fontconfig, `libxcb`, `libxkbcommon`,
`libxkbcommon-x11`, Wayland, and a Vulkan loader + GPU driver (`vulkan-radeon`, `vulkan-intel`, or
`nvidia-utils`). Optional: `webkit2gtk-4.1` for browser sign-in windows (loaded via `dlopen`), and
`gnome-keyring` or `kwallet` for Secret Service credential storage.

### Arch / CachyOS (PKGBUILD)

Prebuilt and source PKGBUILDs are in `packaging/aur/`:

```sh
cd packaging/aur/larplayer-bin   # or packaging/aur/larplayer to build from source
makepkg -si
```

This installs `/usr/bin/larplayer` along with the desktop entry, icon, and licence.

## Building LARPlayer

Needs the latest stable Rust (GPUI tracks it), CMake and a C compiler for bundled libopus.
On Windows, install the MSVC toolchain and Windows SDK.

On Debian/Ubuntu, install the build dependencies (also listed in [ci.yml](.github/workflows/ci.yml)):

```sh
sudo apt-get install -y \
  build-essential pkg-config cmake \
  libasound2-dev libfontconfig1-dev libfreetype-dev \
  libx11-dev libxcb1-dev libxcursor-dev libxi-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
  libvulkan-dev libdbus-1-dev
```

Then build the release binary:

```sh
cargo build --release --locked --bin LARPlayer
```

The executable is written to `target/release/LARPlayer`. To add it to your app launcher, copy
`assets/linux/larplayer.desktop` to `~/.local/share/applications/` and `assets/larplayer.svg` to
`~/.local/share/icons/hicolor/scalable/apps/`.

The Windows installer requires the .NET SDK to fetch WiX.

```powershell
./scripts/build-msi.ps1   # target\installer\LARPlayer-<version>-x64.msi
```

It installs for all users into Program Files with a Start menu shortcut; a newer version
replaces an older one. Bump `version` in `Cargo.toml` for each release you hand out.

On macOS, Finder opens Terminal for a bare executable. Build a proper app bundle instead:

```sh
scripts/bundle-macos.sh                 # target/release/LARPlayer.app
scripts/bundle-macos.sh --dev-secrets   # testing bundle that skips the Keychain
```

Open `target/release/LARPlayer.app` from Finder or with `open`; it has the normal Cmd+Q,
Cmd+M and Cmd+H app-menu shortcuts. Rebuild the bundle after each build to pick up the new
binary.

Once a track starts, LARPlayer publishes its title, artist, album and playback
position to macOS Now Playing. Use the media keys, headset controls or Control
Center while LARPlayer is in the background. In the player, Space toggles
playback, Cmd+Left and Cmd+Right change tracks, and Left and Right seek ten
seconds. Settings → Shortcuts keeps your custom bindings.

## Use

Run `LARPlayer` and sign in to your server. To simply browse and look around, use Navidrome's public demo
(`demo.navidrome.org`, user `demo`, password `demo`). The same works from a terminal:

```sh
LARPlayer login https://music.example.com myuser             # prompts for the password
LARPlayer login https://music.example.com myuser --api-key   # Navidrome 0.65+ API key
LARPlayer logout
```

Shortcuts, as in Lollypop: space or `c` play/pause, `x` play, `v` stop, `n` next, `p` previous,
Left/Right seek 10 s, Ctrl+F search, Escape leaves the search box.

The server address and user go in `config.json` in your config folder (`%APPDATA%\LARPlayer` on
Windows). The password or API key goes in the OS credential store (Windows Credential Manager,
macOS Keychain, Secret Service on Linux). More than one server can be stored: the source menu at
the bottom of the sidebar switches between them, and playback keeps running across a switch.
Tidal, Spotify and YouTube Music accounts can be added from the same menu, and their sign-ins go
in the credential store too. Cancelling a sign-in discards it. Removing a source clears that
account's queued tracks and credentials. If `config.json` is ever damaged, LARPlayer keeps the
accounts it can still read, and a copy of the damaged file beside it.

If Spotify won't let your account play in other apps, LARPlayer offers to use Soloist, Spotify's
own background player. It needs Spotify Premium and a key you get from
[Spotify's site](https://developer.spotify.com/dashboard/soloist). Soloist keeps the key and its
sign-in in its own folder (`%LOCALAPPDATA%\LARPlayer\soloist` on Windows), and choosing **Spotify's
own player… → Stop using Soloist** in the source menu deletes them.

While testing, set `LARPLAYER_DEV_SECRETS=1` (or use `scripts/bundle-macos.sh --dev-secrets`) to
keep passwords and tokens in a plain-text `dev-secrets.json` in the config folder instead of the
OS credential store. It is written with owner-only permissions and is meant for local development
only; delete it and launch without the variable to go back to the credential store.
`LARPLAYER_CONFIG_DIR` points a second copy at its own config folder.

## Editing tags

Album page → **Edit tags**: edit by hand, or **Find on MusicBrainz** and pick the matching
edition. To save, LARPlayer needs to reach your server's music files, through a share or mapped
drive. Enter that folder in the editor, and in Navidrome turn on **Report Real Path** for the
LARPlayer player (Settings → Players) so it says where each file is. After saving, LARPlayer asks
Navidrome to rescan (this needs an admin account).

## Test

```sh
cargo test --workspace      # offline
cargo test -- --ignored     # the live services; some need your own signed-in accounts
```

## Credits

LARPlayer builds on some other people's awesome works:

- [LiquidGlass](https://github.com/ybouane/liquidglass) by ybouane (MIT) is the glass in the Aero
  theme: its own shaders, running unchanged.
- [PlayStation-3-XMB](https://github.com/linkev/PlayStation-3-XMB) by linkev (MIT) is the wave
  behind the Ribbon theme, which is inspired by the PS3's XMB.
- [Sonora](https://github.com/sonorahq/sonora) (GPL-3.0-or-later) is where the Spotify, Tidal and
  YouTube Music support started.
- [Lollypop](https://gitlab.gnome.org/World/lollypop) is where I borrowed a lot of behavioural elements of a music player that I enjoy.
- [GPUI](https://github.com/zed-industries/gpui) by Zed Industries (Apache-2.0) draws everything,
  and [gpui-liquid-glass](https://github.com/1234igor/gpui-liquid-glass) by 1234igor (MIT) is the
  glass on macOS.

Two libraries made for LARPlayer:
[gpui-webgl](https://github.com/omarsaifuddin/gpui-webgl) runs WebGL and WGSL shaders inside a GPUI
window, LiquidGlass's and the ribbon's among them, and
[gpui-paint-surface](https://github.com/omarsaifuddin/gpui-paint-surface) teaches GPUI to draw an
app's own GPU textures without copying them.

## Licence

LARPlayer is licensed under **GPL-3.0-or-later**: see [COPYING](COPYING). [NOTICE](NOTICE) has the
licences of the projects above, and installed copies carry those of every library in the program.
