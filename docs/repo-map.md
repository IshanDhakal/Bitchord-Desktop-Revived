## Repo map

- `src/ui/mod.rs` — `App`, the update loop, launch state and dev hooks
  (the `dev_var()` helper they all read is `src/ui/dev.rs`).
- `src/ui/pages.rs` — the pages, and the Settings sheet: `SettingsTab`'s
  13 tabs in 4 groups, its `groups()` and every section.
- `src/ui/` — `nowplaying.rs` (the big overlay), `mini.rs` (the mini
  player), `karaoke.rs` (synced lyrics), `palette.rs` (the command palette
  and the section checklist below), `storage.rs` (Settings › Storage),
  `dialogs.rs`, `widgets.rs`, `glass.rs` / `island_glass.rs` (the Liquid
  Glass surfaces, and the player island's own backdrop), `shell.rs`
  (sidebar, top bar, player bar), `hero.rs` (Home's carousel),
  `titlebar.rs`, `macos_menu.rs`, `dev.rs` (screenshots, scripts, probes).
- `src/backend.rs` — the network side: a small tokio runtime, the `Req`/
  `Resp` channel the UI drains once per frame, and playback resolution.
  `src/ytm.rs` parses YouTube Music's pages, `src/ytmapi.rs` is its
  InnerTube transport; a stream resolves down a ladder — `innertube.rs`
  (the visionOS client, no challenges), `webmusic.rs` (the signed-in web
  client, its URL challenges solved by `jsc.rs`'s embedded QuickJS),
  `ytdlp.rs` last resort (`node.rs` fetches Node for it). `stream.rs` is
  the parallel seek-aware buffer, `hls.rs` segment audio, `dash.rs` the
  addons' Dolby Atmos / hi-res FLAC, `opus.rs` WebM Opus.
- `src/audio.rs` the rodio engine; `src/audio/` the EQ, limiter, tempo
  (speed with the pitch kept or not), the visualizer's spectrum tap, and
  Windows' exclusive outputs (WASAPI, ASIO).
- `src/providers.rs` the JioSaavn stand-in (Mochy's
  TrackMatcher matching), `src/hires.rs` the hi-res addon protocol (the
  same one the Android app's module sources speak), `src/sources.rs` the
  user's own sources file — each with YouTube as the fallback.
- `src/lyrics.rs` every lyrics source the Better Lyrics extension uses;
  `src/translate.rs` romanization and translation. `src/theme.rs`,
  `src/preset.rs`, `src/shader.rs` theming, presets and the animated
  background (GLSL and WGSL twins); `src/renderer.rs` the OpenGL/wgpu
  choice.
- `src/login.rs` the webview sign-ins (Google, Spotify, Discord),
  `src/turnstile.rs` the Cloudflare check, `src/vault.rs` the OS
  credential store, `src/proxy.rs` the network proxy, `src/media.rs` /
  `src/tray.rs` / `src/notify.rs` the OS media, tray and notification
  integrations, `src/discord*.rs` / `src/lastfm.rs` presence and
  scrobbling.
- `src/destination.rs` "Play on" devices — `src/airplay/` classic RAOP and
  AirPlay 2 speakers. `src/connect.rs` BitChord LAN Connect,
  `src/mochy_link/` the Mochy Link phone pairing; `src/ui/connect.rs` /
  `src/ui/steer.rs` their page and steering.
- `src/recognize/` "Recognize song": loopback capture, Shazam's
  fingerprint (a SongRec 0.8.2 port — GPL v3, keep its attribution) and its
  match endpoint. `src/canvas.rs` / `src/motion.rs` Apple's animated
  covers; `src/video.rs` music videos.
- `src/jam.rs` the jam client; `src/deeplink.rs` the single-instance
  hand-off and `bitchord://` links; `src/i18n.rs` + `locales/` the
  interface's languages (below); `src/transfer/` the Spotify transfer;
  `src/update/` the updater; `src/downloads.rs`, `src/cache.rs`,
  `src/local.rs`, `src/listening.rs` (with `src/recommend.rs`'s Home rows)
  the local data.
- `server/` the jam relay — a separate crate with its own workspace and
  lock, a Cloudflare Worker (`npx wrangler deploy`); audio never passes
  through it, only small JSON control messages do. Its end-to-end smoke
  test is the standalone `server/smoke` crate, run against
  `npx wrangler dev`. Neither is built by desktop cargo commands or CI.
- `site/` the project's site, plus `site/discord` the Discord card's
  artwork (bundled, and fetched from this repo's raw files) and
  `site/jam` the jam invite pages; `docs/readme` the README images;
  `installer/`, `linux/`, `macos/` packaging; `flake.nix` the Nix build;
  `build.rs` Windows resources and the locale embedding.
- `vendor/souvlaki` and `vendor/winit` — patched copies wired in through
  `[patch]` in `Cargo.toml`; their fixes live there, not on crates.io (see
  the notes in souvlaki's `mpris/dbus/controls.rs` and winit's
  `platform_impl/linux/x11/window.rs`). `vendor/egui-prismglass` is the
  design-system crate at 0.5.0, upstream git `main` only (crates.io stops
  at 0.4.1) — see AGENTS.md before touching its version.

A new Settings section must be added to `sections()` in
`src/ui/palette.rs` **and** drawn as `(ui, "Name")` — or `(ui, tr!("id"))`
whose en-US message is the name — in one of the files the
`sections_are_in_settings` test `include_str!`s: pages, keybinds,
presence, storage, transfer, transition. That test is the checklist; it
fails naming exactly what's missing. A `setting_row(ui, …)` inside a
section doesn't count.
