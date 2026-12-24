# The wiped-disk sandbox

The hosted sandbox this repo is developed in wipes its disk between
sessions and always comes back identical. Everything outside the repo is
gone each session: the Rust toolchain, `gh`, `~/gtk-local`, `/tmp`. The
repo comes back with the clone — which is why everything the environment
needs lives in the repo.

## First commands of a session

```bash
git clone https://github.com/LoserDenji/Bitchord-Desktop-Revived.git bitchord && cd bitchord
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

- Rust via rustup, `--profile minimal`, into `~/.cargo`, plus the `clippy`
  component (the lint gate is part of every hand-over; the minimal profile
  alone doesn't carry it — a missing-component `cargo clippy` has stalled a
  session before). A pinned toolchain (rust-toolchain.toml) is fetched by
  rustup on first use, after which
  `cargo clippy --locked --all-targets -- -D warnings` runs like a check.
- `gh` into `~/.local/bin` (env.sh puts it on PATH). There is no GitHub
  token in the sandbox: any gh command that needs auth won't run. For
  read-only lookups use the public REST API (`curl`, unauthenticated,
  60 requests/hour); pushes and hand-off go through git itself — work is
  handed over as patches per the top of AGENTS.md, not through gh.
- `~/gtk-local`: the GTK/webkit/ALSA prefix extracted from
  `apt-get download` debs, with the `.so` symlink fixes and the stub `.pc`
  files. Nothing is installed system-wide; sudo is never used.

## Sandbox-specific gotchas (confirmed, not guesses)

- **`cargo test` OOMs on the final crate — at rustc, not just the linker.**
  The last crate starts two big rustc's at once (the bin and its test
  harness; ~1.7 GB each at default debuginfo) and the 4 GB sandbox kills
  one; the linker can go the same way. Test debuginfo off shrinks both, and
  `-j1` serializes the two rustc's (the deps are cached by then, so it
  costs seconds):

  ```bash
  CARGO_PROFILE_TEST_DEBUG=false cargo test --locked -j1
  ```

  `-j` is not part of cargo's fingerprints — the job count can change
  between runs without recompiling anything.

  If the dependencies are already built with debuginfo, relink only the
  final test crate without it:
  `CARGO_INCREMENTAL=0 cargo rustc --bin bitchord --profile test -- -C debuginfo=0`
  (the `-C` flag rides only that crate's rustc, so the dependency test
  profile's fingerprints stay untouched — `CARGO_PROFILE_TEST_DEBUG=false`
  on this command would flip the whole profile and rebuild the very deps it
  means to reuse; `CARGO_INCREMENTAL=0` keeps the relink's own codegen off
  the disk), and run `target/debug/build/bitchord/<hash>/out/bitchord-<hash>`
  directly — under `--profile test` that build out dir is where cargo leaves
  the binary, it is not installed as `target/debug/bitchord`.

  The durable alternative is `[profile.test] debug = false` in Cargo.toml
  (costs backtrace line info in tests). Never retry a killed link with
  debuginfo on.

  Extending `RUSTFLAGS` mid-session (say, adding ld's
  `-Wl,--no-keep-memory` to spare the link) recompiles the whole world —
  fingerprints include it — and on this disk that fills it outright; pick
  the flags once, before the first build.
- **The vendored OpenSSL builds fine — don't chase a system libssl.** The
  Linux build links OpenSSL compiled from source by `openssl-src`
  (Cargo.toml: `openssl = { features = ["vendored"] }`, for native-tls).
  Perl 5.40, gcc 14 and GNU make are all in the image, and the one-off
  vendored build costs ~2 min inside the first `cargo check`. A session
  has been spent hunting a system `libssl.so.3` and hand-setting
  `OPENSSL_DIR`/`OPENSSL_NO_VENDOR` — nothing here needs them; let it
  vendor and get on with it.
- **A system `libcrypto.a` can hijack the vendored one at the test link.**
  This cargo embeds the static lib a `cargo:rustc-link-lib` names into the
  rlib, resolving the name against its `-L` paths — and `env.sh` puts
  `-L /usr/lib/x86_64-linux-gnu` on the line. On an image that ships
  `libssl-dev`, that finds the *system* `libcrypto.a` (Debian builds it
  with zstd and comp enabled), so `openssl-sys` embeds it instead of the
  vendored build and `cargo test` dies at the bin's link with undefined
  `ZSTD_*` symbols — while `cargo clippy`/`cargo check` pass, because
  they never link. CI is unaffected (it runs without `env.sh`'s
  RUSTFLAGS). The fix that works without touching `env.sh`: copy the
  freshly built vendored archives into the prefix that is searched first —
  `out=$(ls -d target/debug/build/openssl-sys*/out target/debug/build/openssl-sys/*/out 2>/dev/null | head -n1); cp "$out"/openssl-build/install/lib/lib{crypto,ssl}.a ~/gtk-local/usr/lib/x86_64-linux-gnu/`
  — the two globs cover both build-dir layouts (cargo ≤1.8x's flat
  `openssl-sys-<hash>/out`, newer cargo's two-level `openssl-sys/<hash>/out`;
  the flat one alone matches nothing on the current toolchain); when several
  `out`s exist, pick one that has `openssl-build/install/lib` — then
  `cargo clean -p openssl-sys` and rerun.
- **The workspace filesystem is 9p.** File leases don't work on it, so the
  AppImage file-lease test can never pass here. That failure is the
  environment, not the code — skip it and note that in the PR.
- **APT package lists start empty, and sudo isn't available.** Plain
  `apt-get download` fails with "Unable to locate package". Bootstrap now
  creates a private apt state under `/tmp`, runs `apt-get update` there, and
  retries with the same options. To do it by hand:

  ```bash
  apt_state=$(mktemp -d)
  mkdir -p "$apt_state/lists/partial" "$apt_state/cache/archives/partial" "$apt_state/dpkg"
  : > "$apt_state/status"
  printf 'deb http://archive.ubuntu.com/ubuntu noble main universe\ndeb http://archive.ubuntu.com/ubuntu noble-updates main universe\n' > "$apt_state/sources.list"
  apt_get=(apt-get -o "Dir::State::lists=$apt_state/lists" -o "Dir::Cache=$apt_state/cache" \
    -o "Dir::State::status=$apt_state/status" -o "Dir::Etc::sourcelist=$apt_state/sources.list" \
    -o "Dir::Etc::sourceparts=-" -o "DPkg::Options::=--admindir=$apt_state/dpkg")
  "${apt_get[@]}" update
  "${apt_get[@]}" download <package>...
  ```

  Bootstrap writes `~/gtk-local/.bootstrap-ready` only after the prefix is
  complete; reruns always repair the `.so` links and stub `.pc` files.
- **Some GTK .pc files need extra -dev debs.** The listed packages are only
  the direct ones; pkg-config also asks for private deps (mount, libselinux,
  libbrotli, graphite2, fontconfig's expat, …) whose .pc files live in
  `libmount-dev`, `libselinux1-dev`, `libblkid-dev`, `libsepol-dev`,
  `libbrotli-dev`, `libgraphite2-dev`, `libfontconfig-dev`, `libfribidi-dev`,
  `libthai-dev`, `libdatrie-dev`, `libexpat1-dev`, `libxft-dev`,
  `x11proto-dev`, `libjpeg-dev`, `libjpeg-turbo8-dev`, `libtiff-dev`, `libwebp-dev`,
  `libsharpyuv-dev`, `libdeflate-dev`, `liblzma-dev`, `libnghttp2-dev`,
  `libpsl-dev`, `libzstd-dev`, `libsqlite3-dev`, `libsysprof-capture-4-dev`
  and `shared-mime-info`. This image also lacks the runtime `.so` files the
  linker wants (`libgtk-3-0t64`, `libatk1.0-0t64`, `libatk-bridge2.0-0t64`,
  `libpango-1.0-0`, `libpangocairo-1.0-0`, `libcairo2`, `libcairo-gobject2`,
  `libharfbuzz0b`, `libgdk-pixbuf-2.0-0`, `libglib2.0-0t64`, `libdbus-1-3`,
  `libasound2t64`). Download them with the same private apt state, extract
  with `dpkg-deb -x <deb> ~/gtk-local/`, and re-run bootstrap to repair the
  symlinks.
- **Expected durations** (don't kill a command for being "slow"):
  bootstrap ~3–5 min; cold `cargo test --no-run` on the order of ten
  minutes; `cargo check --tests` a couple of minutes after that. Never
  `cargo clean` to fix a slow build.
- **Reading egui's own source is the way to answer its API questions.** The
  doc comments don't cover the internals a UI port needs (what
  `Popup::show` does on close, whether `Painter::add` multiplies the
  opacity, `TSTransform`'s composition order). `cargo fetch --locked`
  downloads the crates' sources without building anything; they land in
  `~/.cargo/registry/src/*/egui-0.37.0` (and `emath`, `epaint` beside it),
  which a session can then read freely.
- **A `cargo test` without the `-j1` (and `CARGO_PROFILE_TEST_DEBUG=false`)
  is a timeout, not a hang** — the two big rustc's on the final crate fit
  the sandbox only one at a time. A `cargo check` between edits is
  unaffected. (The `cargo::unused_dependencies` manifest warning about
  `tempfile` is the toolchain's, not the gate's — the lint gate passes with
  it.)
- **The disk is small; a session that builds starts by clearing what it can.**
  Safe to clear: stale `/tmp` entries that no running workflow uses (not
  `/tmp/profile` or `/tmp/shots` from docs/headless.md),
  `pip cache purge`, `npm cache clean --force`, `apt-get clean` where the
  user can run it, the browser tool caches (`~/.cache/ms-playwright`,
  `~/.cache/puppeteer` — over 1 GB together on one image), and
  `~/gtk-local/debs` — the `.deb` files bootstrap downloads are only read
  while the prefix is being built; once `~/gtk-local/.bootstrap-ready`
  exists a rerun skips the download wholesale, so the folder (~40 MB) is
  dead weight. A clippy pass and then a test pass leave about 5 GB of
  `target/` behind (both profiles coexist there), on top of the toolchain
  and `~/gtk-local`. Never free space by deleting `target/` mid-session:
  the rebuild costs more time than the space it frees.
- Running the app for real (docs/headless.md) needs Xvfb, which isn't
  preinstalled either — fetch it the same way (apt-get download xvfb, its
  missing .so deps by `ldd`, into ~/gtk-local) or stick to
  `cargo check` / `cargo test`.

## If a runtime library is missing at launch

The loader names it: `apt-get download <the package that ships it>`,
`dpkg-deb -x` it into `~/gtk-local`, re-run the `.so` loop (the bootstrap
is idempotent — re-running the whole script also works).

The webkit runtime is the usual gap: launching the app wants the runtime
`.so` set (the `libgtk-3-0t64`, `libatk-bridge2.0-0t64`, pango/cairo/
harfbuzz/gdk-pixbuf/glib/dbus/asound rows above — not just the `-dev`
cutter the link needed), fetched the same private-apt way into
`~/gtk-local`. A session did exactly this with a script kept at
`/home/z/fetch-webkit-runtime.sh.keep` — outside the repo, so the wipe
took it, and only this recipe survived. Keep such scripts in `scripts/`
inside the repo: the repo is the one place that survives.

## Learned-something rule

Anything new about this sandbox (a missing package, a new workaround, a
timing) goes into this file in the same commit. The next session starts
from zero and only the repo survives.
