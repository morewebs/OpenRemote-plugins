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
- Skills and instruction files such as `AGENTS.md` are always read whole. So is
  a file of up to 16 KB that the agent opens with its App's read tool, and any
  part of a larger one that it asks for.
- Any other very large file is not read whole. The agent is told to read a part
  of it, or to work the answer out with a few lines of code.
- When a long chat is compacted, or picked up again another day, the agent is
  reminded what you asked for and where it was.
- Agents get seven tools: `ctx_execute`, `ctx_batch`, `ctx_index`,
  `ctx_search`, `ctx_resume`, `ctx_stats` and `ctx_purge`.

It works in Claude Code, Codex, OpenCode, Pi (0.99 or later), Grok and
Antigravity (1.6.3 or later, with an RMA that runs its tool hooks). A chat that
is already open has it from your next message. Not covered: Codex on a ChatGPT
plan, chats at the Direct integration level, and chats in an App's own terminal.

Two Apps get less of it, because their agents call tools from scripts whose
results cannot be changed:

- **Codex:** with most models, output is not shortened.
- **OpenCode:** results of MCP tools are not shortened.

The `ctx_` tools, the reminders after a compaction and the refusal of very large
reads work there too.

Grok before 1.0.77 cannot ask you before a tool runs, so there `ctx_execute`,
`ctx_batch`, `ctx_index` and `ctx_purge` work only in the auto and bypass
permission modes. Shortened output, `ctx_search` and the reminders work in every
mode. An agent in those versions gets none of it if your own default Grok agent
is one that RMA cannot add to. Later versions have neither limit.

If anything goes wrong with it, the chat goes on as if the plugin were off.

## What it stores, sends and runs

- What it keeps out of a chat is stored in the plugin's own data folder. RMA
  does not delete that folder with the plugin: it is the one in `plugin-data`,
  inside RMA's data folder, whose name starts with `context-mode@`. You can
  delete it once the plugin is removed.
- Nothing is sent anywhere. `ctx_index` fetches a web page when the agent asks
  for one.
- `ctx_execute` and `ctx_batch` run the agent's code on your computer with all
  of your own access, at the root of the project's repository. They run outside
  any sandbox your App puts around its own shell, such as Codex's, which limits
  writes to the project or, in plan mode, allows none. Your App asks before
  using them as it does for any plugin tool. Your Claude Code rules hold for
  them as the next section says.
- Context Mode runs on Node 24.15 or later. If you do not have it, the plugin
  downloads Node 24.22.1 from nodejs.org once (30 to 95 MB),
  checks it against the hash in its source, and keeps it in its data folder.
  Nothing is installed on your computer.

## Your Claude Code rules

Claude Code applies your rules to its own tools, with or without this plugin.
In a Claude Code chat, a call of `ctx_execute`, `ctx_batch` or `ctx_index` does
not run when one of your `deny` or `ask` rules covers it. For an `ask` rule, the agent is told to use
Claude Code's own tool, which can ask you.

- `Bash(...)` rules hold for the commands of `ctx_execute` and `ctx_batch`, and
  for commands written out in code in another language.
- `Read` rules hold for the file or folder given to `ctx_execute` or
  `ctx_index`, and for files that a shell command names to `cat`, `head`,
  `tail`, `sed`, `tee` or `<`. Files they cover are left out when `ctx_index`
  is given the folder around them, if the rule has the same upper and lower case
  letters as the file's path.
- `Edit` and `Write` rules hold for files that a shell command names to `>`,
  `>>`, `tee` or `sed -i`.
- `Read`, `Edit` and `Write` rules do not hold for files that a command reaches
  through a variable, a wildcard, braces as in `{a,b}`, a link, a script, text
  piped to a shell, `cd -`, `popd` or another program such as `cp` or `rm`, or
  that code in another language opens.
- `WebFetch` rules hold for the address given to `ctx_index`, not for pages it
  redirects to or that a command or code fetches.

The rules are those in your own `settings.json`, and in `.claude/settings.json`
and `.claude/settings.local.json` in the chat's folder, as in Claude Code. When
that is a folder inside a repository, those at the repository's root hold too.
If one of these files is there but cannot be read, none of these three tools
runs. Managed settings are not read, and a `Bash` rule without parentheses is
not applied: write `Bash(*)`.

In other Apps these rules do not apply, except that `ctx_index` does not store
files that the project's own Claude Code settings deny reading.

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
