# AGENTS.md

## What this is

BitChord Desktop Revived (`bitchord`) is a native desktop music client in
Rust — `egui`/`eframe` 0.37 for the UI, `rodio`/`symphonia` for audio, an
opt-in `wgpu` renderer, embedded `wry` WebViews for sign-ins. It plays from
YouTube Music and the fork's own sources (JioSaavn, hi-res addons — lossless
FLAC and Dolby Atmos from their manifests), plays out to
AirPlay speakers, recognizes what's playing (a Shazam fingerprint port),
pairs with the phone apps (Mochy Link, BitChord LAN Connect), and has
Listen Together / jam sync through its own relay server (`server/`, a
Cloudflare Worker). Every label is localized: 23 languages, English the
source (`locales/`).

It is a **daughter fork of [ytm-rs](https://github.com/grapedjuice/ytm-rs)**
and a sister fork of
[BitChord-PC](https://github.com/TeamBitChord/BitChord-PC) —
the style of the fork has to match Bitchord-PC rather than ytm-rs.

most code comes from upstream, and new upstream commits get ported in
regularly. The fork's own features sit on top and must never be lost.

**Commit as:** `LoserDenji <loserdenji@proton.me>`

Work is handed over as patches: commit on top of the branch, then
`git format-patch -1 <sha>` (applied on the receiving end with `git am`).
One logical change per commit; lowercase prefixes (`feat:`, `fix:`, `perf:`,
`port:`, `docs:`). Ports read `port: <subject> (ytm-rs <short-sha>, #<PR>)`
— see the recent log.

---

## Session start (this disk is wiped between sessions)

The workspace starts empty every session: no Rust toolchain, no `gh`, no
`~/gtk-local`, nothing in `/tmp`. Only the repo survives (via clone), so
everything the environment needs lives in the repo:

```bash
scripts/bootstrap.sh   # once per session, ~3–5 min: Rust (+ clippy), gh, ~/gtk-local
. scripts/env.sh       # in EVERY shell that builds or runs the app
```

Source `. scripts/env.sh` in **every** shell before building or testing, including
one-off commands; the disk is wiped, so a fresh shell has no toolchain or
`~/gtk-local`. The sandbox is the same every time — don't probe it (`which`,
`ls` hunts, `pkg-config --exists`); `docs/sandbox.md` is the source of truth.
Do not install extra packages by hand — if a dependency is missing,
docs/sandbox.md is the source of truth. If you learn a new sandbox quirk or a
faster recipe, add it to docs/sandbox.md in the same commit.

---

## Quick commands

```bash
cargo check              # type-check — fast, needs no .so files
cargo check --tests      # also type-check the tests — the quick loop
cargo clippy --locked --all-targets -- -D warnings   # the lint gate; clippy comes with bootstrap
cargo test --no-run      # compile tests — needs the .so files from bootstrap
CARGO_PROFILE_TEST_DEBUG=false cargo test --locked -j1   # compile and run everything (without -j1 the sandbox OOM-kills the final crate's rustc's)
cargo test module_name:: # one module's tests
cargo build              # target/debug/bitchord — run it with env.sh sourced
```

The clippy gate above is the CI lint contract: run it before handing work over.

The hand-over gate is **clippy + the test line above — never a full
`cargo build`**: `--all-targets` already type-checks the bin, the two
profiles the gate leaves behind fill about 5 GB of `target/`, and the
app's own link on top of them is what runs the disk out. Building the bin
is for actually launching it (docs/headless.md), not for verifying work.

Bootstrap installs the clippy component itself — the rustup `minimal` profile
alone doesn't carry it, and `cargo clippy` without it fails with a missing
component, which has stalled a session.

The Linux build's OpenSSL is vendored — `openssl = { features = ["vendored"] }`
for native-tls — and compiles from source in ~2 min (perl, cc and make are in
the image). Don't chase a system `libssl.so.3` or set `OPENSSL_DIR`/
`OPENSSL_NO_VENDOR` for it: nothing here needs them, and the detour has cost a
session before (docs/sandbox.md has the detail). One image quirk that does
need acting on: a system `libcrypto.a` can hijack the test link with
undefined `ZSTD_*` symbols — docs/sandbox.md has the fix (copy the vendored
archives into `~/gtk-local` and `cargo clean -p openssl-sys`).

CI and release builds pass `--locked`, so keep `Cargo.lock` in sync. Tests
that need the network, a signed-in account or `YTM_*` env vars are
`#[ignore]`d — plain `cargo test` is offline and hermetic; run one with
`cargo test -- --ignored <name> --nocapture` (several want `--release`).

`vendor/egui-prismglass` is the design-system crate at 0.5.0 (upstream git
`main`, rev `9950f3b`) — **0.5.0 is not on crates.io** (registry tops out at
0.4.1), so it is vendored like souvlaki and winit and wired through
`[patch.crates-io]`. Don't "update" it to a registry version, and don't bump
it by guesswork: check crates.io first (`curl -s
https://index.crates.io/eg/ui/egui-prismglass`), and while the registry
still lacks 0.5.x, an upgrade means copying the crate out of upstream git
(`https://github.com/kayoinreality/egui-prismglass`, crates/egui-prismglass
— src, fonts, a rewritten standalone Cargo.toml without the workspace
inheritance or the `[lints]`), then `cargo update -p egui-prismglass` (no
`--locked` on the first call — it must write the lock) and the clippy +
test gates. When 0.5.x publishes, drop the vendor for the registry dep.

---

## The other docs (loaded only on demand — read the one you need)

- `docs/sandbox.md` — the wiped-disk sandbox: what bootstrap installs, the
  OOM flag, the 9p filesystem, expected durations. Read at session start.
- `docs/repo-map.md` — which file owns what, plus the trap for new
  Settings sections. Read before exploring `src/`.
- `docs/headless.md` — running the app under Xvfb, screenshots, and the
  `YTM_SCRIPT` UI driver. Read before launching the app, shooting frames
  or scripting the UI.
- `docs/build.md` — system dependencies, the no-sudo details, and the CI
  contract (versions, packaging, updater). Read before touching CI,
  version bumps or packaging.
- `server/` has its own `AGENTS.md` — a separate crate; desktop cargo
  commands and CI never touch it.

---

## User-facing strings

Every label goes through `tr!("id")` (`src/i18n.rs`); `locales/en-US` is
the source and the fallback, `build.rs` embeds every language, and the
language is picked once at start — a Settings change applies next launch.
Placeholders are Fluent's: `tr!("id", count = n)`.

- Plain `cargo test` enforces it: every `tr!` id used in `src/` must be
  defined in en-US, every en-US id must be used, every language's `.ftl`
  must parse, and no language may carry a message en-US doesn't know.
- Don't translate the other 22 languages here — they're upstream ytm-rs's
  catalogs, ported in (see TRANSLATING.md). A fork-only string goes into
  `locales/en-US` alone; a string upstream also has is fixed upstream.
- `YTM_PSEUDO_LOCALE=1` shows every message accented, bracketed and longer:
  text still plain is text not yet translatable, cut-off text has too
  little room.
- What YouTube Music itself sends (titles, shelf names) is never
  translated — only the app's own words are.

---

## Porting from upstream ytm-rs

0. To read upstream history without paying for it in disk: clone shallow
   (`git clone --depth 1 https://github.com/grapedjuice/ytm-rs.git`),
   and only deepen as far as the log you need
   (`git fetch --deepen 100`, or `--unshallow` for all of it). `git log -S`
   on a shallow clone finds nothing — deepen first, then search.
1. Read the upstream diff: `git -C <ytm-rs> show <commit> -- src/`.
2. Never copy a whole file over the fork's version — the fork's files carry
   BitChord features upstream doesn't have. Apply the change surgically.
3. A cherry-pick's conflicts resolved to the upstream side is the classic
   way features get silently lost; when in doubt, keep the fork's hunk and
   re-apply upstream's change on top of it.
4. Upstream commits assume every *earlier* upstream commit is already in.
   When a ported change references something the fork doesn't have
   (`crate::backdrop`, `find::ListFind`, a struct field…), port the
   supporting piece too, never leave a stub.
5. Prefer commit messages like `fix/feat/port: <upstream message>`
   for hand-ported work; a bare cherry-pick with the upstream message is a
   sign the conflicts weren't resolved by hand.
6. `locales/` ports the same way — never hand-edit a language file here; a
   translation change belongs upstream (see *User-facing strings*).

---

## Porting from BitChord-PC

The sister fork is a TypeScript app (pnpm workspace), not Rust: a port means
re-creating the *look* in egui, not applying a diff. To read it without paying
for it in disk, clone it shallow — `git clone --depth 1
https://github.com/TeamBitChord/BitChord-PC.git` (~70 MB). Where the pieces
live:

- `app/src/shell/` — the player bar, the full-screen player, the quality badge
  (`QualityBadge.tsx`), the lyrics panel and every smaller player piece.
- `app/src/components/` — `Menu.tsx` (the contextual menu that morphs out of
  its trigger), `Dialog.tsx`, `Toaster.tsx`.
- `app/src/styles/tokens.css` — the springs (`--spring-hero/soft/close`) as
  CSS `linear()` stop tables, and `global.css` — the `@keyframes` the
  animations run under.
- `app/src/data/spotify/` + `app/src/playback/` — the Spotify canvas and the
  animated art download.

Port the timings 1:1 — read the seconds, the easing curves and the delays
straight out of their CSS (the `linear()` stops embed verbatim as `[f32; N]`
tables, read between the stops; the keyframes' percentages name the curve's
waypoints) and keep their glyph geometry (an svg's own viewBox and width/height
are the size it wears). Their interplay rules come along: what hides while
something else shows, what gates on Reduce motion (`motion-reduce:` classes),
what wins when two states meet. Commit messages read
`port: <subject> (BitChord-PC)`.

A port from either side lands on the fork's own carriers — egui idioms, not
DOM: animations go through `theme::speed()` (a zero is Reduce motion — land at
once, never stall), painter-range transforms (`arrive.rs` is the pattern) and
`ctx.data` state, never through a timer. Where egui can't express a piece of
theirs at the call sites (their anchor button hides under its menu; egui
callers paint their own buttons), take the nearest read and say so in the
commit.

Already ported: the now-playing flight (`fullScreenTransition`), the quality
wave and the Mixing ripple; the quality badge, the lyrics panel's Spotify
canvas and the menu morph once those PRs land.

---

## The fork's own behavior contracts

Deliberate divergences a port or a cleanup must not quietly take out
(they read like bugs if you don't know they're asked for):

- **Liquid for everything.** Every glass surface the material system builds
  (`ui/glass.rs`'s `tokens()`) wears `EdgeStyle::Beveled` — the classic
  Liquid Glass machined 3D rim — never 0.5's flat Prism hairline. The
  `every_material_wears_the_liquid_bevel` test in `ui/glass.rs` is the
  checklist: a new `Material` constructor that doesn't take the bevel fails
  it, not the UI. egui-prismglass 0.5 defaults the tokens' `edge` to
  `Beveled`, but the field is public and a preset or a port could set it —
  this is the contract that says it stays liquid.
- **Pages that wear no art sit on a static fill, not the animated
  background.** `shell::background` paints the Kawarp pass only where a
  page's own artwork is worn (`App::page_wears_art`: artist, album,
  playlist — and Now playing the track's); home, search and the rest are
  flat black (the theme's floor in light mode), with `page_line_color`
  matching. The idle backdrop over those pages never changes colour, and
  the per-frame pass over it was the homepage lag that only "disable
  heavy blur" used to hide.
- **A panel's backdrop blur is skipped where the page behind it is flat**
  (`glass::set_page_backdrop_flat`, mirrored by `shell::background`):
  a frost of one colour reads exactly as the fallback film, so the
  sidebar and the queue drawer don't pay for the grab pass there. The
  island, dialogs, menus and cards always keep their blur.
- **Now playing's spectrum drops out the instant its close flight
  begins** (`nowplaying::overlay`): its strip is pinned to the sheet's
  foot and floored at 160 pt, so easing out over the 100 ms sink would
  tower over the 56 pt minibar pill the sheet collapses into. The rest
  of the close animation is untouched.

---

## Fixing PR review comments

- **Commit and push first, then resolve threads.** Resolving review threads
  without a visible commit looks like the comments were closed with no code
  change. Make the fix, commit it, push it, then resolve the threads.
- **One logical change per commit.** Do not bundle unrelated fixes (for
  example a retry, a seek fix, a reopen fix and a lint allow) into one
  "resolve review" commit. Split by concern.
- **Do not weaken tests or lints to pass the gate.** Do not add crate-level
  `#![allow(warnings)]` / `#![allow(clippy::all)]` / `#![allow(deprecated)]`
  to hide pre-existing diagnostics, and do not make a test skip just to make
  it pass. Fix the cause. If a lint is pre-existing upstream debt, document
  it and track it for removal instead of silencing the whole crate.

---

## Code style

**Match the surrounding code.** Follow the naming, structure and comment
style of the files you are touching. Don't reformat code you aren't
changing — no drive-by rewraps, no import sorting, no `cargo fmt` over
whole files. The diff should read as only the change that was asked for.

**Don't trade features for speed.** Keep every existing animation and
visual. A frame is only "spared" when nothing the listener sees is lost.

**Comments say why, not what.** A comment earns its line by explaining
something the code can't: the reason for a wait, a guard, a reorder.
Read like this:

```rust
// wait until the cover is in, otherwise the open spring jumps
let cover = app.cover_loaded(&song);

// paused while the player covers the page, so the bars stop eating frames
let playing = is_playing && !obscured;
```

Not like this:

```rust
/// NOTE: This function is responsible for retrieving the `cover` resource
/// and subsequently performing the initialization routine.
```

The second kind restates the code and rots the moment the code moves;
the first kind is the reason the line exists.
