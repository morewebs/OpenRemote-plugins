# Worktrunk for RMA

Git worktrees for your agents, through [Worktrunk](https://worktrunk.dev)
(`wt`). RMA's official Worktrunk plugin.

- **Agents** list, create, switch, merge and remove worktrees, and hand a
  piece of work to a new chat in its own worktree (`worktrunk__start_chat`).
- **You** get a Worktrees view (Plugins in the sidebar, or the Worktrees
  button in any composer): your repositories, their worktrees, a new
  worktree with or without a chat, hook approvals, and Worktrunk's version
  with one-click install and update.
- **Every chat** shows its branch, and whose worktree it is.

It follows Worktrunk's releases on its own: what each version can do is
read from that version's `--help`, unknown output passes through, and any
new command is reachable with `help` and `run`.

## Install

Plugins > Discover > Worktrunk. The Windows, Linux and macOS programs are
committed under `bin/`, so nothing needs building. Worktrunk itself is
optional at install: the view installs it if it's missing. Needs an RMA with
process plugin pages (`openremote.program.request`) for the view and the
button; the tools work without them.

To build from source, run `sh build.sh` (see `../scripts/build.sh` for what
each system needs), then Plugins > install from a folder.

## Test

```sh
cd program && cargo test
WORKTRUNK_TEST_BIN=/path/to/wt cargo test   # also against a real Worktrunk
```

The design, the security rules it keeps and every setting are in
[DESIGN.md](DESIGN.md).

## License

AGPL-3.0-only, see [LICENSE](LICENSE).
