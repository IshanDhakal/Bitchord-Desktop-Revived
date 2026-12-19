# Source in every shell that builds or runs bitchord (no-sudo environments
# with a local ~/gtk-local prefix — see docs/build.md / docs/sandbox.md):
#   . scripts/env.sh
# Keep this file byte-identical for everyone: cargo hashes RUSTFLAGS into
# its fingerprints, so any change recompiles the world. Use $HOME, never ~
# — a tilde inside double quotes does not expand.

if [ ! -f "$HOME/gtk-local/.bootstrap-ready" ] || [ ! -d "$HOME/gtk-local/usr/lib/x86_64-linux-gnu/pkgconfig" ]; then
  echo "scripts/env.sh: ~/gtk-local incomplete — run scripts/bootstrap.sh first" >&2
  return 1 2>/dev/null || exit 1
fi

export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
export PKG_CONFIG_PATH="$HOME/gtk-local/usr/lib/x86_64-linux-gnu/pkgconfig:$HOME/gtk-local/usr/share/pkgconfig"
export PKG_CONFIG_SYSROOT_DIR="$HOME/gtk-local"
export RUSTFLAGS="-L $HOME/gtk-local/usr/lib/x86_64-linux-gnu -L /usr/lib/x86_64-linux-gnu -C link-arg=-Wl,-rpath,$HOME/gtk-local/usr/lib/x86_64-linux-gnu"
export LD_LIBRARY_PATH="$HOME/gtk-local/usr/lib/x86_64-linux-gnu:/usr/lib/x86_64-linux-gnu"
