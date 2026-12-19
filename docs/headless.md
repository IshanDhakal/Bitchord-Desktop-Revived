# Headless: running, screenshots, UI scripts

## Running the app headless

The app needs a GL context, not a desktop. Xvfb (the usual `xvfb` package)
provides one; Mesa's llvmpipe draws it in software, so no GPU either.

```bash
Xvfb :99 -screen 0 1920x1080x24 &   # if one isn't already up; screen ≥ window
DISPLAY=:99 YTM_BACKGROUND=1 YTM_DATA_DIR=/tmp/profile YTM_SIZE=1400x900 \
  YTM_MUTE=1 ./target/debug/bitchord
```

- `YTM_BACKGROUND` opens the window off-screen, unfocused, off the taskbar,
  and stops eframe from persisting window state — the run leaves no trace
  in the profile.
- `YTM_DATA_DIR` is a separate profile: settings in `<dir>/app.ron`, the
  log in `<dir>/bitchord.log` (rotated to `bitchord.prev.log`), renderer
  choice in `<dir>/renderer`, caches and sign-ins beside them. A fresh
  empty dir is a signed-out first launch — the state screenshots want.
  Without it, everything lands in `~/.local/share/bitchord`. Nothing
  migrates anymore (#37): a pre-2.0.3 install's `ytm-rs` data folder is
  left where it is — only its `ytm-rs://jam/` links are still read, never
  registered — and the Windows installer uninstalls the previous install's
  files itself, with an optional task that clears the data folder too.
- `YTM_LOG=<path>` logs to exactly that path, no rotation — for a test run
  beside a running copy.
- `YTM_SIZE=WxH` sets the window in points (background mode defaults to
  1920x1057; first-launch default is 1200x780, minimum 760x480). The Xvfb
  screen must be at least as big as the window.
- **One copy per user.** The single-instance socket is per-user, not
  per-profile: if any copy is already running, a new launch hands over and
  exits silently — check `pgrep -f target/debug/bitchord` and kill strays
  first. This bites even with different `YTM_DATA_DIR`s.
- Renderer: OpenGL by default; the choice is cached in `<dir>/renderer`
  (`opengl`/`wgpu`). Under Xvfb the log's `gl:` line names llvmpipe —
  that's normal. A failed wgpu start falls back to OpenGL and rewrites the
  file itself.
- Log warnings that are normal on a headless box, not breakage: no D-Bus
  (media controls), no AppIndicator (tray icon), XRandR 0mm, XSETTINGS.
- CLI flags: `--show` (raise the running copy), `--no-tray`. The
  `--login`, `--login-spotify`, `--login-discord` and `--turnstile`
  first-arg forms are the internal webview child processes (the Google,
  Spotify and Discord sign-ins, and the Cloudflare check), each logging to
  its own file; `--reset-install-profile` is the installer's own.
- No sound device only logs. `YTM_MUTE=1` starts silent and never persists
  the volume.
---

## Screenshots

The app shoots **its own framebuffer** (`egui` screenshots) — no OS window
capture, no compositor; works headless under Xvfb.

- `YTM_SCREENSHOT=out.png` — one shot after `YTM_SCREENSHOT_AT` seconds
  (default 8; the wait lets shelves/covers load).
- `YTM_SCREENSHOT_BURST=<n>` (with it) — keeps the n frames from that
  moment in memory, then writes `<stem>_<i>_<ms>.png`, ms being each
  frame's time: a filmstrip of an animation and its pacing.
- `YTM_THEME_TOUR=<step-secs>` (with `YTM_SCREENSHOT`) — steps through
  every theme preset, saving `<stem>_<n>_<id>.png` for each, then quits;
  `YTM_TOUR_ONLY=id,id` limits the tour.
- Inside a `YTM_SCRIPT` (below), `<t>:s:name` saves
  `$YTM_SCRIPT_DIR/name.png` at that moment.

This exact sequence runs end to end — fresh profile, Settings page, one
shot, clean exit (with scripts/env.sh sourced):

```bash
Xvfb :99 -screen 0 1500x1000x24 &    # if not already up
mkdir -p /tmp/shots /tmp/profile
DISPLAY=:99 YTM_DATA_DIR=/tmp/profile YTM_BACKGROUND=1 YTM_SIZE=1400x900 \
  YTM_PAGE=settings YTM_SCRIPT_DIR=/tmp/shots YTM_SCRIPT='5:s:settings;5.5:q' \
  ./target/debug/bitchord     # exits 0; the shot is /tmp/shots/settings.png
```
---

## Driving the UI (no mouse, no keyboard)

`YTM_SCRIPT="<secs>:<step>;…"` plays a script against the window, times in
seconds from the first frame. Steps (see `src/ui/dev.rs`):

| step | does |
| --- | --- |
| `m:x,y` | move the pointer to x,y (points, from the window's top-left) |
| `c:x,y` | click at x,y |
| `d:x,y` | press at x,y (its own step) |
| `u:x,y` | let go at x,y — moves between a `d:` and its `u:` make a drag |
| `r:w,h` | resize the window |
| `t:text` | type text |
| `k:<key>` | press a key (`k:esc`, `k:enter`, `k:ArrowLeft`…) |
| `f:n` | touchpad flick of n px down (scroll), sent the way Wayland sends it |
| `s:name` | screenshot to `$YTM_SCRIPT_DIR/name.png` |
| `q` | quit |

- `YTM_PROBE=1` logs, each time the pointer stops at an `m:x,y`, whether a
  press there would hit the title bar and how many widgets sit under it —
  the way to find coordinates for a script. Take a screenshot, measure,
  probe, click.
- Animations need time: shots land after the number-eases finish, so put
  `s:` steps a second or two after the `c:` that triggers them.

State set up before the first frame (read in `src/ui/mod.rs` / `main.rs`):

- `YTM_PAGE=home|new|explore|library|uploads|songs|liked|history|settings|transfer|jam|connect|album:<id>|mood:<id>|artist:<id>|playlist:<id>|search:<q>` — the page to open at launch.
- `YTM_SEARCH=<q>` only searches; `YTM_SMOKE=<q>` searches and plays the
  first song; `YTM_SMOKE=id:<videoId>,…` queues exactly those (no search);
  `YTM_VIDEO` shows them as video. Playing needs the network.
- `YTM_NOWPLAYING` opens the now-playing overlay; `YTM_NP_TAB=comments|upnext|art`
  its tab; `YTM_NP_TOGGLE_AT=<secs>` clicks the Lyrics/Art chip that many
  seconds in; `YTM_SCROLL=<y>` pre-scrolls a page.
- `YTM_QUEUE` opens the queue drawer; `YTM_SEEK=<secs>` jumps into the
  first track once it starts, `YTM_SEEK_LATER=<secs>@<delay>` seeks again
  that many seconds later; `YTM_MINI=<secs>[,<secs>…]` switches between
  the mini player and the full window at those times (`YTM_MINI_W=<px>`
  tries another width).
- `YTM_APPEARANCE`/`YTM_FONT` override the theme settings;
  `YTM_VISUAL=barebones|high` tries a visuals preset without saving it;
  `YTM_NO_SHADER` replaces the animated background with the flat gradient
  (deterministic shots).
- `YTM_FAKE_POINTER=x,y` parks a synthetic pointer there (hover tests
  without a mouse); `YTM_FAKE_WHEEL=<secs>,<notches>` injects one wheel
  event; `YTM_LOG_WHEEL` logs every wheel event the window sends.
- `YTM_UPLOAD=<file>` uploads that file as if picked;
  `YTM_PROXY_INPUT=<address>` opens Settings › Network on Custom with it
  typed in.
- `YTM_PSEUDO_LOCALE=1` shows every message accented, bracketed and longer
  — plain text is text not yet translatable, cut-off text has too little
  room (see *User-facing strings*).
- `YTM_LYR_OFF=glow,blur,view` leaves those lyric parts out, for memory
  breakdowns; `YTM_CANVAS=<url>` gives every song that HLS URL as its
  animated cover, no Apple ask; `YTM_NATIVE_TITLEBAR` forces the system
  title bar.
- `YTM_REPORT_PLAYS` / `YTM_SAVE_SESSION` give a `YTM_BACKGROUND` run its
  play-reporting and session-saving back; `YTM_WAYLAND` forces the Wayland
  window path, `YTM_WAYLAND_DISPLAY` sets `WAYLAND_DISPLAY` for a headless
  compositor.

The rest of the `YTM_*` hooks (fail injection `YTM_STREAM_FAIL`,
`YTM_STREAM_REFUSE`, `YTM_LYRICS_FAIL`, `YTM_DEVICE_LOST`; pacing
`YTM_FPS`, `YTM_FPS_LOG`, `YTM_NO_VSYNC`; memory `YTM_MEM`; the
keyring-touching `YTM_TEST_KEYRING`; jam `YTM_JAM_*`; transfer
`YTM_TRANSFER_*`; updates `YTM_UPDATE_*`…): `rg 'YTM_' src/` lists every
one, documented where it's read. The screenshot/script/probe machinery
itself is `src/ui/dev.rs`. `YTM_VERSION` and `YTM_DEFAULT_LOG` are
`option_env!` build stamps the release workflow sets, not runtime knobs.
