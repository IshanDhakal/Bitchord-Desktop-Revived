<div align="center">
  <h1>BitChord</h1>
  <p><strong>A fast, native YouTube Music desktop app — rebuilt in Rust.</strong></p>
  <p>Built with egui and rodio. No Electron, no embedded browser player, and light on memory while playing.</p>

<p>
    <a href="https://github.com/LoserDenji/Bitchord-Desktop-Revived/releases/latest"><img src="https://img.shields.io/github/v/release/LoserDenji/Bitchord-Desktop-Revived?style=flat-square&color=a855f7&labelColor=0d1117" alt="Latest release"></a>
    <a href="https://github.com/LoserDenji/Bitchord-Desktop-Revived/releases"><img src="https://img.shields.io/github/downloads/LoserDenji/Bitchord-Desktop-Revived/total?style=flat-square&color=a855f7&labelColor=0d1117" alt="Downloads"></a>
    <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-333?style=flat-square&labelColor=0d1117" alt="Platforms">
    <a href="LICENSE"><img src="https://img.shields.io/github/license/LoserDenji/Bitchord-Desktop-Revived?style=flat-square&color=333&labelColor=0d1117" alt="License: GPL-3.0"></a>
    <a href="https://discord.gg/bn2u89xUeH"><img src="https://img.shields.io/badge/Discord-Join%20Server-5865F2?style=flat-square&labelColor=0d1117&logo=discord&logoColor=white" alt="Discord"></a>
  </p>
  join my very kool server : https://discord.gg/bn2u89xUeH

  <p>
    <a href="https://github.com/LoserDenji/Bitchord-Desktop-Revived/releases/latest">Download</a> ·
    <a href="#features">Features</a> ·
    <a href="#installation">Installation</a> ·
    <a href="#building-from-source">Build from source</a>
  </p>
</div>

> BitChord is an independent, unofficial client. It is not affiliated with, endorsed by, or connected to YouTube, Google, or Apple.

> **BitChord Desktop Revived is a fork of [ytm-rs](https://github.com/grapedjuice/ytm-rs) by [grapedjuice](https://github.com/grapedjuice)** — most of the code it runs, from the playback engine and UI to the jam sync and installers, comes from ytm-rs, and this project wouldn't exist without it. It continues the desktop line of [BitChord-PC-Continued](https://github.com/jackychan4891/BitChord-PC-Continued) by [jackychan4891](https://github.com/jackychan4891), in the style of the [BitChord Android app](https://github.com/kushagrasinghx/BitChord) by kushagrasinghx. See [Acknowledgements](#acknowledgements) for the full credits.

## Screenshots (thx [unwrten](https://github.com/unwrten))

<table>
  <tr>
    <td width="50%"><img src="https://private-user-images.githubusercontent.com/113845412/727868408-16b02cf5-984b-4b61-a2de-2eac61bdbfce.png?jwt=eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJpc3MiOiJnaXRodWIuY29tIiwiYXVkIjoicmF3LmdpdGh1YnVzZXJjb250ZW50LmNvbSIsImtleSI6ImtleTUiLCJleHAiOjE3OTYyOTA0OTksIm5iZiI6MTc5NjI5MDE5OSwicGF0aCI6Ii8xMTM4NDU0MTIvNzI3ODY4NDA4LTE2YjAyY2Y1LTk4NGItNGI2MS1hMmRlLTJlYWM2MWJkYmZjZS5wbmc_WC1BbXotQWxnb3JpdGhtPUFXUzQtSE1BQy1TSEEyNTYmWC1BbXotQ3JlZGVudGlhbD1BS0lBVkNPRFlMU0E1M1BRSzRaQSUyRjIwMjYxMjAzJTJGdXMtZWFzdC0xJTJGczMlMkZhd3M0X3JlcXVlc3QmWC1BbXotRGF0ZT0yMDI2MTIwM1QwOTI5NTlaJlgtQW16LUV4cGlyZXM9MzAwJlgtQW16LVNpZ25hdHVyZT1mMzJiN2NhZDg0ZjI4NjdhOWYxNjBlY2I3ZjhjYTdhNmNiNjVlODA2N2VkMTc5YjQzYzQ4NjJlZmFkY2FlMTA2JlgtQW16LVNpZ25lZEhlYWRlcnM9aG9zdCZyZXNwb25zZS1jb250ZW50LXR5cGU9aW1hZ2UlMkZwbmcifQ.dIRkAEl6Au3JMe1P0N8DK-3vArL5L-bUabGpjUuwMBs" alt="Full player with artwork, lyrics and controls"></td>
    <td width="50%"><img src="https://private-user-images.githubusercontent.com/113845412/727868410-1c886aa4-fcf3-461f-ad8a-f2060cfbfc00.png?jwt=eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJpc3MiOiJnaXRodWIuY29tIiwiYXVkIjoicmF3LmdpdGh1YnVzZXJjb250ZW50LmNvbSIsImtleSI6ImtleTUiLCJleHAiOjE3OTYyOTA0OTksIm5iZiI6MTc5NjI5MDE5OSwicGF0aCI6Ii8xMTM4NDU0MTIvNzI3ODY4NDEwLTFjODg2YWE0LWZjZjMtNDYxZi1hZDhhLWYyMDYwY2ZiZmMwMC5wbmc_WC1BbXotQWxnb3JpdGhtPUFXUzQtSE1BQy1TSEEyNTYmWC1BbXotQ3JlZGVudGlhbD1BS0lBVkNPRFlMU0E1M1BRSzRaQSUyRjIwMjYxMjAzJTJGdXMtZWFzdC0xJTJGczMlMkZhd3M0X3JlcXVlc3QmWC1BbXotRGF0ZT0yMDI2MTIwM1QwOTI5NTlaJlgtQW16LUV4cGlyZXM9MzAwJlgtQW16LVNpZ25hdHVyZT1lMzJhODUwNDY3YjdmOTI3MTNkNjM1NjRmNDc1YmIyMTgxMjUzMzIzOGUzMDFiYjFhNGM1ODYwOTdiMWI3YjY2JlgtQW16LVNpZ25lZEhlYWRlcnM9aG9zdCZyZXNwb25zZS1jb250ZW50LXR5cGU9aW1hZ2UlMkZwbmcifQ.g5hsqoQ_9oAewgoj0cYs39ZHRQpmB3qL050zhAeSdS0" alt="Browse view with shelves and playback controls"></td>
  </tr>
  <tr>
    <td align="center"><b>Player</b> — artwork, lyrics, queue and playback in one view</td>
    <td align="center"><b>Browse</b> — your music, shelves and navigation</td>
  </tr>
  <tr>
    <td colspan="2"><img src="https://private-user-images.githubusercontent.com/113845412/727868406-6b8be8fd-e6bc-4c5a-9bb1-bc6a4cc6f567.png?jwt=eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJpc3MiOiJnaXRodWIuY29tIiwiYXVkIjoicmF3LmdpdGh1YnVzZXJjb250ZW50LmNvbSIsImtleSI6ImtleTUiLCJleHAiOjE3OTYyOTA0OTksIm5iZiI6MTc5NjI5MDE5OSwicGF0aCI6Ii8xMTM4NDU0MTIvNzI3ODY4NDA2LTZiOGJlOGZkLWU2YmMtNGM1YS05YmIxLWJjNmE0Y2M2ZjU2Ny5wbmc_WC1BbXotQWxnb3JpdGhtPUFXUzQtSE1BQy1TSEEyNTYmWC1BbXotQ3JlZGVudGlhbD1BS0lBVkNPRFlMU0E1M1BRSzRaQSUyRjIwMjYxMjAzJTJGdXMtZWFzdC0xJTJGczMlMkZhd3M0X3JlcXVlc3QmWC1BbXotRGF0ZT0yMDI2MTIwM1QwOTI5NTlaJlgtQW16LUV4cGlyZXM9MzAwJlgtQW16LVNpZ25hdHVyZT01NjdiM2E3OTU0YzQ4YzAzMjZmMDRhODY5ZDc4ZDUyZWZiZWZlOTg4ZmI0YWFjNDA2MWI0ZjY0MzM3YWViNTY2JlgtQW16LVNpZ25lZEhlYWRlcnM9aG9zdCZyZXNwb25zZS1jb250ZW50LXR5cGU9aW1hZ2UlMkZwbmcifQ.TolxKKJHnQCi3bYM90_C8MJxmfWeE8IM7PrFN875wp4" alt="BitChord interface and playback" width="100%"></td>
  </tr>
  <tr>
    <td colspan="2" align="center"><b>Desktop experience</b> — native UI, fast playback, and quality controls</td>
  </tr>
</table>

## Features

**Playback**
- **YouTube Music, natively** — search, browse, albums, playlists, artist pages, radio, mixes, charts and your library.
- **Lossless / Hi-Res Lossless / Dolby Atmos** — play higher-quality copies from configured hi-res addon sources when a matching copy is available, with YouTube audio as the fallback.
- **Quality controls in the player** — see the active audio quality, prefer Dolby Atmos when available, and revert or upgrade quality from the player menu.
- **Automix and crossfade** — DJ-style transitions between songs, with a mixing state shown in the player during transitions.
- **Playback speed** — play songs faster or slower from a button in the player bar, from 0.5× to 2×. The pitch goes with the speed, like a record, and lyrics stay in time.
- **Queue and playback controls** — shuffle, repeat, autoplay, song radio, next-track prefetch, volume normalization, and output device selection.
- **Downloads** — save songs for offline playback; saved songs are marked in lists.

**Lyrics and interface**
- **Synced lyrics** — timed lyrics with provider fallbacks, timing controls, romanization and translation options.
- **Native Rust desktop UI** — a fast egui/rodio interface with system media controls, tray integration, song notifications while the window is in the background, and keyboard-friendly navigation.
- **Discord Rich Presence** — show what you’re listening to on Discord.
- **Last.fm scrobbling** — connect your Last.fm account in Settings.

**Accounts and library**
- **Google sign-in** — unlock your YouTube Music feed, likes, playlists, history and recommendations.
- **Library and uploads** — access saved music and uploaded tracks where available. Edit your own playlists, with a picture of your own as the cover.
- **Listen Together / jams** — start or join a shared listening session.
- **Spotify transfer** — bring playlists and liked music over from Spotify.

## Installation

Download the latest build from [Releases](https://github.com/LoserDenji/Bitchord-Desktop-Revived/releases/latest).

- **Windows** — download the Windows release asset (`bitchord-setup-<version>.exe`, or `-arm64` on ARM, or `bitchord-portable-<version>.zip`), extract/install it, and run `bitchord.exe`.

  If Windows SmartScreen appears for an unsigned build, choose **More info → Run anyway**.
  
- **macOS** — Download `bitchord-setup-<version>-macos-aarch64.dmg` (Apple silicon) or `-macos-x86_64.dmg` (Intel), open it, and drag **bitchord** to Applications. Requires macOS 11 or later.

The app isn't notarized, so macOS blocks it the first time you open it. To allow it:

- **macOS 15 or later:** open the app once and close the warning. Then go to **System Settings → Privacy & Security**, scroll down to **Security**, click **Open Anyway** next to the message about BitChord, and confirm with your password.
- **macOS 14 or earlier:** right-click the app and pick **Open**.

Or, on any version, run:
```sh
xattr -dr com.apple.quarantine /Applications/bitchord.app
```

Sign-ins are kept in your login Keychain. Jam links don't open the app on macOS yet; type the code on the **Listen together** page instead.
  The build is unsigned, so the first launch needs one extra step: right-click BitChord → **Open**, or allow it under System Settings → Privacy & Security → **Open Anyway**.
  
<div align="center">
  <video src="https://github.com/user-attachments/assets/8d1dba0a-c2f7-45e4-991d-602cc7095af8" width="100%" controls>
  </video>
  <p><em>macOS installation walkthrough</em></p>
</div>

- **Linux** —
```sh
curl -fsSL https://raw.githubusercontent.com/LoserDenji/Bitchord-Desktop-Revived/main/linux/install.sh | sh
```

This installs bitchord for your user (no root) in `~/.local/lib/bitchord`, with a `bitchord` command and an app menu entry. If WebKitGTK, other required libraries or desktop-file-utils (which lets the browser open party links in the app) are missing, it installs them too (that step asks for your password). You can also download `bitchord-<version>-linux-x86_64.tar.gz`, extract it and run `./install.sh`.

On Debian, Ubuntu and their derivatives you can instead download `bitchord_<version>_amd64.deb` and open it, or run `sudo apt install ./bitchord_<version>_amd64.deb`. It doesn't update itself: when a new version is out, the app says so and links to the new `.deb`, which installs over the old one. To uninstall it, run `sudo apt remove bitchord`.

On Arch Linux and its derivatives you can instead download `bitchord-<version>-1-x86_64.pkg.tar.zst` and run `sudo pacman -U ./bitchord-<version>-1-x86_64.pkg.tar.zst`, which also installs the libraries it needs. It doesn't update itself either: when a new version is out, the app says so and links to the new package, which installs over the old one the same way. To uninstall it, run `sudo pacman -R bitchord`.

On Fedora, openSUSE and their derivatives you can instead download `bitchord-<version>-1.x86_64.rpm` and run `sudo dnf install ./bitchord-<version>-1.x86_64.rpm` (on openSUSE, `sudo zypper install --allow-unsigned-rpm ./bitchord-<version>-1.x86_64.rpm`), which also installs the libraries it needs. It doesn't update itself either: when a new version is out, the app says so and links to the new `.rpm`, which installs over the old one the same way (on openSUSE, add `--oldpackage` to go back to an older version, such as the stable release after a nightly). To uninstall it, run `sudo rpm -e bitchord`.

On other x86-64 distributions with glibc 2.35 or newer (Ubuntu 22.04's) you can also download `bitchord-<version>-linux-x86_64.AppImage`, then run `chmod +x "bitchord-<version>-linux-x86_64.AppImage"` followed by `./bitchord-<version>-linux-x86_64.AppImage`, replacing `<version>` with the version you downloaded. It uses your system's libraries, so it needs GTK 3, WebKitGTK 4.1, the other libraries the installer would put in and GStreamer's good plugins (`gst-plugins-good` on Arch; without them sign-in freezes at Google's captcha), and FUSE to start. When an update is available, follow the download link and replace the old AppImage yourself. If the release has no AppImage for your system yet, the notice links to the release page.

Sign-ins are kept in your keyring (GNOME Keyring or KWallet). To uninstall an AppImage, delete the downloaded AppImage file. If you installed with `install.sh`, uninstall that copy with `~/.local/lib/bitchord/install.sh --uninstall`.

On builds that download their own updates, select **Restart to update** to install the download. Closing BitChord or selecting **Restart now** leaves the update uninstalled.

**Updating from 2.0.2 or earlier:** your settings, queue, downloads and sign-ins move to the app's own data folder automatically the first time the new version starts — nothing to do, and nothing is deleted. (Before 2.0.3 the app kept its data, and its Discord and Last.fm links, under the names of its origin project, ytm-rs; it no longer does. Last.fm asks you to link it once more, and Discord presence needs the project's own Discord application, which the maintainers register separately.) If BitChord had taken over `ytm-rs://` links on your machine, the update gives them back to ytm-rs.

## Building from source

You need the [Rust toolchain](https://rustup.rs/).

```sh
git clone https://github.com/LoserDenji/Bitchord-Desktop-Revived.git
cd Bitchord-Desktop-Revived
cargo build --release
```

The built app will be in `target/release/`.

Platform builds may require native dependencies (audio/system libraries and toolchain components used by sign-in or platform integrations). Check the repository’s platform docs and release workflow for the exact prerequisites.

## Logs

The app writes `bitchord.log` beside its settings, keeping the previous run as `bitchord.prev.log` — attach both (secrets removed) to a bug report. Panics, warnings and errors are captured in it on Windows, macOS and Linux. Find it at:

- **Windows** — `%APPDATA%\bitchord\data\bitchord.log` (portable builds: a `data` folder next to the exe; a pre-2.0.3 install: `%APPDATA%\ytm-rs\data\`)
- **macOS** — `~/Library/Application Support/bitchord/data/bitchord.log`
- **Linux** — `~/.local/share/bitchord/data/bitchord.log`

The sign-in windows are separate processes and log to `bitchord-login.log`, `bitchord-spotify.log` and `bitchord-turnstile.log` in the same folder.

Two launch flags help when the tray icon misbehaves (taskbar replacements can keep it from ever showing):

- `bitchord --show` — bring a running copy's window back up (a plain launch does this too).
- `bitchord --no-tray` — start a session where × quits for real instead of hiding to the tray.

## Notes

- Audio and the main interface are native (Rust + egui + rodio). Sign-in and some web flows may open a system webview window.
- Hi-res/Lossless/Atmos playback depends on configured addon sources and whether a matching, playable copy exists for the selected track.
- BitChord Desktop Revived does not bypass subscriptions, DRM, or regional restrictions. Availability depends on the services and sources you use.
- Third-party services (YouTube Music, lyrics providers, Discord, Last.fm, Spotify, addon sources) can change behavior over time.

## Contributing

Bug reports and pull requests are welcome. Please open an issue with clear reproduction steps, platform details, and relevant logs (with secrets/tokens removed).

## License

BitChord Desktop Revived is licensed under [GPL-3.0](LICENSE).

## Star History

<a href="https://www.star-history.com/?repos=loserdenji%2Fbitchord-desktop-revived&type=date&legend=top-left">
 <picture>
   <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/chart?repos=loserdenji/bitchord-desktop-revived&type=date&theme=dark&legend=top-left" />
   <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/chart?repos=loserdenji/bitchord-desktop-revived&type=date&legend=top-left" />
   <img alt="Star History Chart" src="https://api.star-history.com/chart?repos=loserdenji/bitchord-desktop-revived&type=date&legend=top-left" />
 </picture>
</a>

## Acknowledgements

BitChord Desktop Revived stands on the work of others:

- **[ytm-rs](https://github.com/grapedjuice/ytm-rs) by [grapedjuice](https://github.com/grapedjuice)** — the app this is. Most of the code (playback, UI, jam sync, installers, updater) comes from ytm-rs, ported forward and built upon here. The jam relay in `server/` is built on ytm-rs's jam server design.
- **[BitChord-PC-Continued](https://github.com/jackychan4891/BitChord-PC-Continued) by [jackychan4891](https://github.com/jackychan4891)** — the desktop fork line this project continues, which brought the ytm-rs app to BitChord's feature set.
- **[BitChord for Android](https://github.com/kushagrasinghx/BitChord) by kushagrasinghx** — the Liquid Glass icon, the Listen Together relay that parties run on (`api.bitchord.kushagrasingh.in`), and the wire protocol its backend speaks.
- **[nxfu](https://github.com/nxfu)** — the customizable Discord Rich Presence card ([PR #6](https://github.com/LoserDenji/Bitchord-Desktop-Revived/pull/6)), and co-maintainer of this repo.
- **[unwrten](https://github.com/unwrten)** — the screenshots above.
- **[kagefortysix](https://github.com/kagefortysix)** — control from the companion Android app, and the mini player's transparent card lyrics with romanization and translation ([PR #126](https://github.com/LoserDenji/Bitchord-Desktop-Revived/pull/126)).
- **[alfarisauliarahman](https://github.com/alfarisauliarahman)** — the native macOS menu bar ([PR #72](https://github.com/LoserDenji/Bitchord-Desktop-Revived/pull/72)) and fixes for garbled lyrics and stretched artist banners ([PR #73](https://github.com/LoserDenji/Bitchord-Desktop-Revived/pull/73)).
- **[FumoRin](https://github.com/FumoRin)** — Listen Together fixes ([PR #39](https://github.com/LoserDenji/Bitchord-Desktop-Revived/pull/39)) and CJK/non-Latin font rendering on Linux ([PR #38](https://github.com/LoserDenji/Bitchord-Desktop-Revived/pull/38)).
- **[Megh-Rana](https://github.com/Megh-Rana)** — the Devanagari font fallback ([PR #49](https://github.com/LoserDenji/Bitchord-Desktop-Revived/pull/49)).
- **[aaditya079](https://github.com/aaditya079)** — the toggle to disable the heavy background blur shaders ([PR #21](https://github.com/LoserDenji/Bitchord-Desktop-Revived/pull/21)).
- **ForkChord** — the extra lyrics sources, the tray and the artist-page hero follow its providers and layout.
- **[Sonora](https://github.com/sonorahq/sonora)** and **[Mochy-Music](https://github.com/realidkroo/Mochy-Music)** — optimization and feature inspirations, and the recommendation and gacha systems.
- **[egui](https://github.com/emilk/egui)** for the interface, **[rodio](https://github.com/RustAudio/rodio)** and Symphonia for audio playback and decoding, and the maintainers of every crate in `Cargo.toml`.
- Recognize song fingerprints audio with code from [SongRec](https://github.com/marin-m/SongRec) (GPL-3.0).
- A Linux CI fix came from GitHub Copilot ([PR #3](https://github.com/LoserDenji/Bitchord-Desktop-Revived/pull/3)); CodeRabbit reviewed pull requests.

Lyrics, metadata, playback, and integrations depend on the upstream libraries and third-party services used by this project.
