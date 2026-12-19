# Build & test

### System dependencies (Linux)

CI (ubuntu-24.04) installs:

```
libgtk-3-dev libwebkit2gtk-4.1-dev libasound2-dev \
libayatana-appindicator3-dev libdbus-1-dev pkg-config
```

With sudo, that's all you need — OpenSSL is vendored (the `openssl` crate
builds its own), so there's no `libssl-dev` anymore, and the Linux release
job even checks the built binary doesn't link the system's. The rest of
this section is the no-sudo case (a container, a hosted workspace, the
wiped-disk sandbox), from nothing:

1. `scripts/bootstrap.sh` — installs Rust and gh, builds the local prefix
   `~/gtk-local` (idempotent, safe to re-run)
2. `. scripts/env.sh` — in every shell that builds or runs the app
3. `cargo check --tests` — the quick loop
4. to see it run: `docs/headless.md`

### The exports (scripts/env.sh, committed)

Source `scripts/env.sh` in each shell. Two ways it quietly breaks, both
worth knowing up front:

- `$HOME`, never `~` — a tilde inside double quotes doesn't expand, and
  the flags end up pointing at a directory literally named `~`.
- Keep it **byte-identical everywhere** — cargo hashes `RUSTFLAGS` into
  its fingerprints, so any change recompiles the world.

### Commands

```bash
cargo check              # type-check — fast, needs no .so files
cargo check --tests      # also type-check the tests
cargo test --no-run      # compile tests — needs the .so files above
cargo test               # compile and run everything
cargo test module_name:: # one module's tests
cargo build              # target/debug/bitchord — run with env.sh sourced
```

`cargo check --tests` is the quick loop for fixing compile errors: it
skips linking, so it works even without the runtime libraries. CI and
release builds pass `--locked`, so keep `Cargo.lock` in sync.

Tests that need the network, a signed-in account, or `YTM_*` env vars are
`#[ignore]`d — plain `cargo test` is offline and hermetic. Run one with
`cargo test -- --ignored <name> --nocapture` (several want `--release`);
each one's doc comment says what it needs.

### CI

`.github/workflows/check.yml` runs `cargo test` and `cargo build --release`
on Linux, Windows and macOS. Warnings never fail the build — only errors
do. Windows and macOS need no system packages, so a change that compiles
locally on Linux is nearly always fine there too; what differs is
`#[cfg(windows)]`/`#[cfg(target_os = "macos")]` code, which the compiler
still type-checks for the local target only.

`release.yml` builds on a pushed `v<version>` tag, and nightly on a cron
from `main` whenever app files changed. It enforces two things a local
build doesn't:

- the tag must be `v<Cargo.toml version>`, and `installer/bitchord.iss`'s
  `#define AppVersion` must match it — a version bump touches both files;
- `cargo test` runs on macOS too — a release isn't published without it.

A release is drafted and published only once every artifact is attached,
so the in-app updater never sees a half-full one. Release builds read the
project's Discord/Last.fm credentials from repo variables
(`BITCHORD_DISCORD_CLIENT_ID`, `YTM_DISCORD_ID`, `BITCHORD_LASTFM_API_KEY`,
`BITCHORD_LASTFM_SECRET`, see `CODE_SIGNING.md`); unset, those features
stay off.
