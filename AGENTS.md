# RMA-plugins

Official plugin catalog for [RMA](https://github.com/morewebs/RMA) (repository `morewebs/OpenRemote-plugins`). Each plugin lives in its own top-level folder and is listed in `.claude-plugin/marketplace.json`. A folder left out of the catalog is still held to the release checks.

## When the plugin SDK falls short

We adapt to use cases; we don't adapt use cases to ourselves. If a plugin hits a limitation because RMA's plugin SDK or plugin host lacks a feature, implement that feature there, then build the plugin on it. Do not work around the gap or cut the plugin down to fit.

## Catalog contract

- `.claude-plugin/marketplace.json` is the single index read by RMA's Discover view (`metadata.openremote` carries RMA-specific `runtime`, `powers`, and optional `icon`).
- Every listed plugin's `name`, `version`, `runtime`, and `powers` in `marketplace.json` MUST match its folder's `openremote.json` verbatim (explicitly declare implied powers like `run_programs` and `agent_tools` in both files so catalog and manifest never drift).
- `requires` (top level of `openremote.json`, `metadata.openremote.requires` in the catalog) lists what the plugin needs from the host; both MUST match. Known words: `turn_hooks`, `tool_hooks`, `harness_icon`, `chat_deleted`, `turn_kinds`, `plugin_setup`, `wasm_hooks`, `js_hooks`, `network_hosts`. A host refuses a word it does not know, so a purely cosmetic feature such as a harness `icon` is not listed.
- `min_version` (top level of `openremote.json`, `metadata.openremote.min_version` in the catalog) is the oldest RMA a plugin works in; both MUST match. Its entry goes in `newer_plugins`, not `plugins`: RMA up to 0.6.21 reads `plugins` only and so never shows it, and a later RMA leaves out what it is too old for. This is how to publish a plugin before everyone can run it.
- A plugin whose shipped files change MUST get a new version. Shipped is everything in its folder except `program/`, `driver/`, `spike/`, `*.md`, `LICENSE`, `build.sh` and `.gitignore`.
- When a plugin also includes `<plugin>/.claude-plugin/plugin.json`, its `name`, `version`, and `homepage` MUST match `marketplace.json`.
- Valid powers: `run_programs`, `read_chats`, `agent_tools`, `network`, `microphone`. Do not widen powers without updating tests and documenting why.

## Plugins and crates

- `context-mode/` - Process tool and tool hook plugin that runs Context Mode; standalone Rust crate at `context-mode/program/`. `context-mode/engine/` holds Context Mode's released files, byte for byte (see its README before updating them). It needs RMA 0.6.21, the first release with `tool_hooks`.
- `dictation/` — JavaScript composer plugin (`dictation.js`, `openremote.json`).
- `freebuff/` — Process harness plugin; Rust driver crate at `freebuff/driver/`.
- `hindsight/` - Process tool and turn hook plugin for Hindsight memory, listed under `newer_plugins`; standalone Rust crate at `hindsight/program/`.
- `worktrunk/` — Process tool & view plugin; standalone Rust crate at `worktrunk/program/` plus UI pages in `worktrunk/ui/`.

## Verification

Run before committing any change:

```sh
node --test scripts/*.test.mjs
node scripts/check-catalog.mjs   # compares with origin/master, or CATALOG_BASE

# Rust crates (each is its own workspace)
(cd context-mode/program && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test)   # needs Node 24.15 or later
(cd freebuff/driver && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test)
(cd hindsight/program && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test)
(cd worktrunk/program && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test)
```

On Windows PowerShell 5.1, run commands sequentially with `;` and verify `$LASTEXITCODE`. If a `B:` RAM disk is mounted, set `$env:CARGO_TARGET_DIR = 'B:\rust-target\moreweb\rma-plugins-<crate>'` to keep build writes off SSD.

## Binary distribution note

The catalog installs a plugin folder as it is, so the programs are committed: `bin/windows-x64/<name>.exe`, `bin/linux-x64/<name>` (static) and `bin/macos/<name>` (universal). Freebuff ships Windows only. Do not delete them without a migration path for existing users.

CI builds them (`.github/workflows/binaries.yml`, all through `scripts/build.sh`). Each `bin/<platform>/SOURCE` holds the git tree of the `program/` or `driver/` folder it was built from, and the catalog check fails when that is no longer the committed one. A binary built on a personal computer can carry its paths: commit the ones CI built.

To release:

1. Change the source, commit, and push it to a `release/<name>` branch.
2. Download that run's artifacts: `gh run download <run-id> --dir <empty folder>`. Each artifact holds `<plugin>/bin/<platform>/`; copy them over the repository.
3. `git add` them, then mark the Linux and macOS programs executable: `git update-index --chmod=+x <plugin>/bin/linux-x64/<name> <plugin>/bin/macos/<name>`.
4. Bump the version in `openremote.json`, `marketplace.json` and `plugin.json`, run the catalog check, and commit.
5. Merge the branch into `master`.
