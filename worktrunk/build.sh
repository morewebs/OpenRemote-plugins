#!/usr/bin/env sh
# Build the Worktrunk plugin's program and put it where openremote.json
# names it: bin/worktrunk-plugin, or bin/windows-x64/worktrunk-plugin.exe on
# Windows (that one is committed, so the catalog installs on Windows without
# a build).
# OpenRemote runs only programs inside the plugin's own folder, so a
# process plugin ships what it runs. Then install this folder from Plugins
# > Install from a folder, or from OpenRemote's catalog.
# Needs Rust (https://rustup.rs). On Windows, run it from Git Bash, or run
# the two steps by hand: cargo build --release in program/, then copy
# program/target/release/worktrunk-plugin.exe to bin/windows-x64/.
# Worktrunk itself is not needed to build: the plugin finds it at run time,
# or installs it from the Worktrunk view.
set -e
cd "$(dirname "$0")"
cargo build --release --locked --manifest-path program/Cargo.toml
target="${CARGO_TARGET_DIR:-program/target}"
case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*) mkdir -p bin/windows-x64 && cp "$target/release/worktrunk-plugin.exe" bin/windows-x64/worktrunk-plugin.exe ;;
  *) mkdir -p bin && cp "$target/release/worktrunk-plugin" bin/worktrunk-plugin ;;
esac
echo "built bin/worktrunk-plugin"
