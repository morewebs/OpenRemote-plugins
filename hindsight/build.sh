#!/usr/bin/env sh
# Build the Hindsight plugin's program and put it where openremote.json
# names it: bin/hindsight-plugin, or bin/windows-x64/hindsight-plugin.exe on
# Windows (that one is committed, so the catalog installs on Windows without
# a build).
# Needs Rust (https://rustup.rs). On Windows, run it from Git Bash, or run
# the two steps by hand: cargo build --release in program/, then copy
# hindsight-plugin.exe from the target folder to bin/windows-x64/.
set -e
cd "$(dirname "$0")"
# The committed binary must not carry this machine's paths.
native() {
  if command -v cygpath >/dev/null 2>&1; then cygpath -w "$1"; else printf '%s' "$1"; fi
}
flag() {
  printf -- '--remap-path-prefix=%s=%s' "$(native "$1")" "$2"
}
sep=$(printf '\037')
CARGO_ENCODED_RUSTFLAGS="$(flag "${CARGO_HOME:-$HOME/.cargo}" /cargo)$sep$(flag "${RUSTUP_HOME:-$HOME/.rustup}" /rustup)$sep$(flag "$PWD" /hindsight)"
export CARGO_ENCODED_RUSTFLAGS
if command -v cygpath >/dev/null 2>&1; then
  # The C in the TLS library names its files by either spelling of the path.
  src="${CARGO_HOME:-$HOME/.cargo}/registry/src"
  for index in "$src"/*; do
    CFLAGS="${CFLAGS:-} -d1trimfile:$(cygpath -w "$index")\\ -d1trimfile:$(cygpath -d "$index")\\"
  done
  export CFLAGS
fi
cargo build --release --locked --manifest-path program/Cargo.toml
target="${CARGO_TARGET_DIR:-program/target}"
case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*) mkdir -p bin/windows-x64 && cp "$target/release/hindsight-plugin.exe" bin/windows-x64/hindsight-plugin.exe ;;
  *) mkdir -p bin && cp "$target/release/hindsight-plugin" bin/hindsight-plugin ;;
esac
echo "built bin/hindsight-plugin"
