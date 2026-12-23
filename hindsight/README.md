# Hindsight for RMA

Agents remember what was said in earlier chats, through
[Hindsight](https://hindsight.ai). It works with a Hindsight server you
already run, or with Hindsight Cloud. The plugin does not install or start a
server, and does not change any App's own settings.

It needs an RMA with plugin turn hooks. An older RMA refuses it at review, so
it is not in the catalog yet: it is listed once a stable RMA with hooks ships.
Until then, install it from this folder.

## What it does

- Before each message, it recalls what earlier chats said about it and adds
  that to what the App receives. It is not shown in the transcript.
- After each turn, it saves your message and the reply to the project's
  memory bank, one document per chat. A message another agent sent is saved
  under that agent's name, not as yours. A save that fails is tried again for
  a few minutes, while the plugin is running; after you change the server
  settings, the waiting saves go to the new server.
- Agents get three tools: `recall`, `reflect` and `remember`. Apps that do
  not take plugin tools still get the automatic recall and saving.

What you write and what the agent replies is sent to the server you set. A
server that is slow or down delays a message by 6 seconds at most; it then goes
without memory and the reason is in RMA's log. After a server gives no answer,
messages go without recall and without waiting for 60 seconds, or until you
change a setting.

An `https` server's certificate must be trusted by the operating system. A
self-signed or private CA certificate works once it is installed there.

## Settings

| Setting | Default |
| --- | --- |
| Hindsight server | `http://localhost:8888` (Cloud: `https://api.hindsight.ai`) |
| API key | empty |
| Memory bank | `coding-agent::{gitProject}` |
| Recall automatically | on |
| Save conversations automatically | on |

`{gitProject}` is the git repository's name (all its worktrees share it), or
the folder's name outside git. `{project}` is the chat's folder name. These
and the default bank are the ones Hindsight's
[coding agent integrations](https://hindsight.ai/oss/sdks/integrations/coding-agents)
use, so memory is shared with them. Their other routing options (such as
`mapPathToBank`) are not read: if you use them, set the bank here to match.

A bank name cannot contain `/`.

A chat in no folder has no project, so nothing is recalled or saved unless
the bank name has no placeholder.

## A server on this computer

See Hindsight's
[installation guide](https://hindsight.ai/oss/developer/installation).
Fact extraction and `reflect` need a language model on the server; with
`HINDSIGHT_API_LLM_PROVIDER=none` it stores text as it is, `recall` works and
`reflect` does not.

## Building

The Windows, Linux and macOS programs are committed under `bin/`, so the
catalog installs without a build. To build from source, run `sh build.sh`
(see `../scripts/build.sh` for what each system needs).

## License

AGPL-3.0-only, see [LICENSE](LICENSE).
