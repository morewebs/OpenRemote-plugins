# RMA-plugins

Official plugin catalog for [RMA](https://github.com/morewebs/RMA) (repository `morewebs/OpenRemote-plugins`). Each plugin lives in its own top-level folder and is listed in `.claude-plugin/marketplace.json`.

## When the plugin SDK falls short

We adapt to use cases; we don't adapt use cases to ourselves. If a plugin hits a limitation because RMA's plugin SDK or plugin host lacks a feature, implement that feature there, then build the plugin on it. Do not work around the gap or cut the plugin down to fit.

## Catalog contract

- `.claude-plugin/marketplace.json` is the single index read by RMA's Discover view (`metadata.openremote` carries RMA-specific `runtime`, `powers`, and optional `icon`).
- Every listed plugin's `name`, `version`, `runtime`, and `powers` in `marketplace.json` MUST match its folder's `openremote.json` verbatim (explicitly declare implied powers like `run_programs` and `agent_tools` in both files so catalog and manifest never drift).
- When a plugin also includes `<plugin>/.claude-plugin/plugin.json`, its `name`, `version`, and `homepage` MUST match `marketplace.json`.
- Valid powers: `run_programs`, `read_chats`, `agent_tools`, `network`, `microphone`. Do not widen powers without updating tests and documenting why.

## Plugins and crates

- `dictation/` — JavaScript composer plugin (`dictation.js`, `openremote.json`).
- `freebuff/` — Process harness plugin; Rust driver crate at `freebuff/driver/`.
- `hindsight/` - Process tool and turn hook plugin for Hindsight memory; standalone Rust crate at `hindsight/program/`.
- `worktrunk/` — Process tool & view plugin; standalone Rust crate at `worktrunk/program/` plus UI pages in `worktrunk/ui/`.

## Verification

Run before committing any change:

```sh
node scripts/check-catalog.mjs

# Rust crates (each is its own workspace)
(cd freebuff/driver && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test)
(cd hindsight/program && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test)
(cd worktrunk/program && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test)
```

On Windows PowerShell 5.1, run commands sequentially with `;` and verify `$LASTEXITCODE`. If a `B:` RAM disk is mounted, set `$env:CARGO_TARGET_DIR = 'B:\rust-target\moreweb\rma-plugins-<crate>'` to keep build writes off SSD.

## Binary distribution note

Committed `bin/windows-x64/*.exe` binaries currently stay in the repo so existing RMA users installing from `master` continue to work out of the box. Do not delete them without a migration path; future releases should migrate off committed executables to signed GitHub Release assets verified by SHA-256.
