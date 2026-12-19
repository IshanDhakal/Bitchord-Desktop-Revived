# The wiped-disk sandbox

The hosted sandbox this repo is developed in wipes its disk between
sessions and always comes back identical. Everything outside the repo is
gone each session: the Rust toolchain, `gh`, `~/gtk-local`, `/tmp`. The
repo comes back with the clone — which is why everything the environment
needs lives in the repo.

## First commands of a session

```bash
git clone https://github.com/LoserDenji/Bitchord-Desktop-Revived && cd bitchord
./scripts/bootstrap.sh
. scripts/env.sh
```

One sanity check, then start working:

```bash
cargo --version && gh --version && test -d ~/gtk-local/usr/lib/x86_64-linux-gnu/pkgconfig
```

Do NOT spend turns probing the environment (`which cargo`, `pkg-config
--exists`, hunting for GTK): the sandbox is deterministic and this file is
the truth.

## What bootstrap installs

- Rust via rustup, `--profile minimal`, into `~/.cargo`. A pinned
  toolchain (rust-toolchain.toml) is fetched by rustup on first use.
- `gh` into `~/.local/bin` (env.sh puts it on PATH). There is no GitHub
  token in the sandbox: any gh command that needs auth won't run. For
  read-only lookups use the public REST API (`curl`, unauthenticated,
  60 requests/hour); pushes and hand-off go through git itself — work is
  handed over as patches per the top of AGENTS.md, not through gh.
- `~/gtk-local`: the GTK/webkit/ALSA prefix extracted from
  `apt-get download` debs, with the `.so` symlink fixes and the stub `.pc`
  files. Nothing is installed system-wide; sudo is never used.

## Sandbox-specific gotchas (confirmed, not guesses)

- **Test binaries OOM while linking.** Default debuginfo makes the final
  test binary too big for the sandbox's memory and the linker gets killed.
  Build tests without it, from the first build (switching mid-way
  recompiles the world — cargo fingerprints include the flag):

  ```bash
  CARGO_PROFILE_TEST_DEBUG=false cargo test --no-run
  cargo test
  ```

  The durable alternative is `[profile.test] debug = false` in Cargo.toml
  (costs backtrace line info in tests). Never retry a killed link with
  debuginfo on.
- **The workspace filesystem is 9p.** File leases don't work on it, so the
  AppImage file-lease test can never pass here. That failure is the
  environment, not the code — skip it and note that in the PR.
- **Expected durations** (don't kill a command for being "slow"):
  bootstrap ~3–5 min; cold `cargo test --no-run` on the order of ten
  minutes; `cargo check --tests` a couple of minutes after that. Never
  `cargo clean` to fix a slow build.
- Running the app for real (docs/headless.md) needs Xvfb, which isn't
  preinstalled either — fetch it the same way (apt-get download xvfb, its
  missing .so deps by `ldd`, into ~/gtk-local) or stick to
  `cargo check` / `cargo test`.

## If a runtime library is missing at launch

The loader names it: `apt-get download <the package that ships it>`,
`dpkg-deb -x` it into `~/gtk-local`, re-run the `.so` loop (the bootstrap
is idempotent — re-running the whole script also works).

## Learned-something rule

Anything new about this sandbox (a missing package, a new workaround, a
timing) goes into this file in the same commit. The next session starts
from zero and only the repo survives.
