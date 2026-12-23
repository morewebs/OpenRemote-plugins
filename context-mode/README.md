# Context Mode for RMA

Chats last longer and cost less, through
[Context Mode](https://github.com/mksglu/context-mode). Turn it on and carry on
as before: there is nothing to set up, and nothing to learn.

It needs an RMA with plugin tool hooks. An older RMA refuses it at review.

## What it does

- A long command output, file, search or web page is kept on your computer, and
  the agent reads the parts that matter: the failing test, not the 900 that
  passed. It can look up the rest whenever it needs it. The chat still shows
  you the full output.
- Skills and instruction files such as `AGENTS.md` are always read whole.
- Any other very large file is not read whole. The agent is told to read a part
  of it, or to work the answer out with a few lines of code.
- When a long chat is compacted, or picked up again another day, the agent is
  reminded what you asked for and where it was.
- Agents get seven tools: `ctx_execute`, `ctx_batch`, `ctx_index`,
  `ctx_search`, `ctx_resume`, `ctx_stats` and `ctx_purge`.

It works in Claude Code, Codex, OpenCode, Pi (0.99 or later) and Grok. A chat
that is already open has it from your next message. Not covered: Antigravity,
Codex on a ChatGPT plan, chats at the Direct integration level, and chats in an
App's own terminal.

If anything goes wrong with it, the chat goes on as if the plugin were off.

## What it stores, sends and runs

- What it keeps out of a chat is stored in the plugin's own data folder. RMA
  does not delete that folder with the plugin: it is `plugin-data/context-mode`
  inside RMA's data folder, and you can delete it once the plugin is removed.
- Nothing is sent anywhere. `ctx_index` fetches a web page when the agent asks
  for one.
- `ctx_execute` and `ctx_batch` run the agent's code on your computer as you,
  like the agent's own shell. Your App asks before using them as it does for
  any plugin tool. In Claude Code, what your `deny` and `ask` rules cover does
  not run through these tools, and nothing does when the rules cannot be
  checked. In other Apps those rules do not apply, except that `ctx_index` does
  not store files that the project's own Claude Code settings deny reading.
- Context Mode runs on Node 24.15 or later. If you do not have it, the plugin
  downloads Node 24.22.1 from nodejs.org once (30 to 95 MB),
  checks it against the hash in its source, and keeps it in its data folder.
  Nothing is installed on your computer.

## How it is built

`program/` is a small program that speaks RMA's plugin protocol and runs
Context Mode. `engine/` is Context Mode 2.2.24 itself: the files of its release that
are needed here, unmodified. `engine/SHA256SUMS` is the release's own list, so
`sha256sum -c --ignore-missing SHA256SUMS` checks them. To update it, take the
same files and the list from a newer release, and run the tests.

`ctx_doctor` and `ctx_upgrade` are left out: they check and update Context
Mode's own installation in an App, which there is none of here.

## License

The files in `engine/` are Context Mode's, under the Elastic License 2.0
(`engine/LICENSE`). It does not allow offering Context Mode to others as a
hosted service. Everything else here is under the AGPL-3.0 (`LICENSE`).
