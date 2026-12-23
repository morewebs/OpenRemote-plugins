#!/usr/bin/env sh
# Build a plugin's program as it is committed and put it where
# openremote.json names it:
#   bin/windows-x64/<name>.exe  Windows (run from Git Bash)
#   bin/linux-x64/<name>        Linux, static (musl)
#   bin/macos/<name>            macOS, universal (arm64 and x86_64)
# and write SOURCE beside it: the git tree of the crate it was built from.
#
# usage: sh scripts/build.sh <plugin-folder> <binary-name>
# Needs Rust (https://rustup.rs). Linux also needs the
# x86_64-unknown-linux-musl target and musl-gcc (musl-tools); macOS the
# aarch64-apple-darwin and x86_64-apple-darwin targets.
set -eu

die() {
  echo "build: $*" >&2
  exit 1
}

[ $# -eq 2 ] || die "usage: sh scripts/build.sh <plugin-folder> <binary-name>"
scripts=$(cd "$(dirname "$0")" && pwd)
plugin=$(cd "$1" && pwd)
folder=$(basename "$plugin")
name=$2
if [ -f "$plugin/program/Cargo.toml" ]; then
  crate=program
elif [ -f "$plugin/driver/Cargo.toml" ]; then
  crate=driver
else
  die "$folder has no program/ or driver/ crate"
fi

# SOURCE names a commit's tree, so the source built must be that tree.
dirty=$(git -C "$plugin" status --porcelain --untracked-files=all -- "$crate") ||
  die "$folder is not in a git checkout"
[ -z "$dirty" ] || die "uncommitted changes in $folder/$crate; commit them first:
$dirty"
tree=$(git -C "$plugin" rev-parse "HEAD:./$crate")

windows=
case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*)
    windows=1
    platform=windows-x64
    targets=x86_64-pc-windows-msvc
    exe=.exe
    ;;
  Linux)
    platform=linux-x64
    targets=x86_64-unknown-linux-musl
    exe=
    command -v musl-gcc >/dev/null 2>&1 || die "musl-gcc not found (install musl-tools)"
    CC_x86_64_unknown_linux_musl=musl-gcc
    export CC_x86_64_unknown_linux_musl
    ;;
  Darwin)
    platform=macos
    targets="aarch64-apple-darwin x86_64-apple-darwin"
    exe=
    ;;
  *) die "unsupported system: $(uname -s)" ;;
esac

# A committed binary must not carry this computer's paths.
native() {
  if [ -n "$windows" ]; then cygpath -w "$1"; else printf '%s' "$1"; fi
}
cargo_home=${CARGO_HOME:-$HOME/.cargo}
rustup_home=${RUSTUP_HOME:-$HOME/.rustup}
cd "$plugin"
target=$(cargo metadata --locked --format-version 1 --no-deps --manifest-path "$crate/Cargo.toml" |
  sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p' | sed 's/\\\\/\\/g')
[ -n "$target" ] || die "cargo did not say where it builds"
if [ -n "$windows" ]; then target=$(cygpath -u "$target"); fi

# The last matching remap wins, so the most specific folders come last.
sep=$(printf '\037')
flags=
for pair in "$cargo_home=/cargo" "$rustup_home=/rustup" "$plugin=/$folder" "$target=/target"; do
  flags="$flags${flags:+$sep}--remap-path-prefix=$(native "${pair%=*}")=${pair##*=}"
done
CARGO_ENCODED_RUSTFLAGS=$flags
export CARGO_ENCODED_RUSTFLAGS
# A linker writes object file paths into the symbol table, which no remap
# reaches (macOS does), so the symbols go.
CARGO_PROFILE_RELEASE_STRIP=symbols
export CARGO_PROFILE_RELEASE_STRIP
# The C in some dependencies names its own files. CFLAGS is read as shell
# words, so that a folder with a space in its name stays one argument.
CC_SHELL_ESCAPED_FLAGS=1
export CC_SHELL_ESCAPED_FLAGS
cflag() {
  CFLAGS="${CFLAGS:-} '$(printf '%s' "$1" | sed "s/'/'\\\\''/g")'"
}
if [ -n "$windows" ]; then
  # The registry folders are only there once the crates are downloaded.
  cargo fetch --locked --manifest-path "$crate/Cargo.toml"
  # By either spelling of the path.
  for index in "$cargo_home"/registry/src/*; do
    [ -d "$index" ] || continue
    cflag "-d1trimfile:$(cygpath -w "$index")\\"
    cflag "-d1trimfile:$(cygpath -d "$index")\\"
  done
else
  cflag "-ffile-prefix-map=$cargo_home=/cargo"
  cflag "-ffile-prefix-map=$plugin=/$folder"
fi
export CFLAGS="${CFLAGS:-}"

# The built programs, one per target, as this script's arguments.
set --
for triple in $targets; do
  cargo build --release --locked --manifest-path "$crate/Cargo.toml" --target "$triple"
  set -- "$@" "$target/$triple/release/$name$exe"
done

out=bin/$platform
mkdir -p "$out"
if [ "$platform" = macos ]; then
  lipo -create -output "$out/$name" "$@"
else
  cp "$1" "$out/$name$exe"
fi
if [ "$platform" = linux-x64 ] && command -v readelf >/dev/null 2>&1; then
  if readelf -l "$out/$name" | grep -q INTERP; then die "$out/$name is not statically linked"; fi
fi
if command -v node >/dev/null 2>&1; then
  node "$(native "$scripts/release-checks.mjs")" scan "$(native "$out/$name$exe")" ||
    die "$out/$name$exe names folders of this computer; do not commit it"
fi
printf '%s\n' "$tree" >"$out/SOURCE"
echo "built $folder/$out/$name$exe from $crate/ $tree"
