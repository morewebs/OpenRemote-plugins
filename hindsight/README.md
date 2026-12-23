# Hindsight for RMA

Agents remember what was said in earlier chats, through
[Hindsight](https://hindsight.ai). The memory is kept by a server the plugin
installs on this computer, by one you already run, or by Hindsight Cloud. No
App's own settings are changed.

It needs an RMA that has everything its `requires` names. An older one refuses
it at review, so it is not in the catalog yet: it is listed once a stable RMA
with all of it ships.
Until then, install it from this folder.

## What it does

- Before each message, it recalls what earlier chats said about it and adds
  that to what the App receives. It is not shown in the transcript.
- After each turn, it saves your message and the reply to the project's
  memory bank, one document per chat. A message another agent sent is saved
  under that agent's name, not as yours. Skills and commands with words for the
  agent, messages sent while it works and your answers to its questions are
  saved too, except answers marked secret.
- A turn the server cannot take waits on disk, through restarts, for up to 14
  days. If its server never took anything, it goes to the one you set next.
  Turns meant for the server on this computer never go to another.
- When you delete a chat, what was saved from it is deleted (there is a
  setting for that). When you take a chat back, the undone turns are taken out.
  Notes an agent saved with `remember` stay.
- It can hear chats in an App's own terminal, once you allow that for this
  plugin in an RMA that offers it. Deleting such a chat does not delete its
  memory.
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
| Where memory is kept | not chosen: this computer, a server you run, or Hindsight Cloud |
| Server address (a server you run) | `http://localhost:8888` |
| API key (a server you run, Cloud) | empty |
| Language model, its key, name and address (this computer) | none |
| Keep the server running when RMA closes (this computer) | off |
| Memory bank | `coding-agent::{gitProject}` |
| Recall automatically | on |
| Save conversations automatically | on |
| Delete memory with the chat | on |

Until you choose, an address you set before is used, or a Hindsight server that
answers at `http://localhost:8888`. Without either nothing is remembered.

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

Choose This computer and press Install. Nothing is downloaded before that. It
takes some minutes and about 2 GB: Hindsight 1.4.1, a Python of its own, a
database and two search models, all pinned by hash. They go into the plugin's
folder in RMA's data; only the database's programs go into `~/.pg0`, where
Hindsight's database tool keeps them.

It runs on Windows (x64), on macOS 14 or later with Apple silicon, and on Linux
with glibc 2.35 or later, not as root. On other systems use one of the other
two choices.

- The server listens on this computer only and asks for a key the plugin made.
  All installs of the plugin share it, and the last one to stop stops it.
- Without a language model it keeps text as it is: `recall` works, `reflect`
  does not. With one, every saved turn is sent to that model and uses your plan
  or credit. Claude Code and Codex are used with the sign-in you have.
- A newer version is installed only when you press Install. Your memory is
  copied first and put back if the new version does not start.
- Removing the plugin keeps the memory, unless you choose to delete its data.

## What is kept on this computer

Conversation text, as plain files in the plugin's private data folder:

- `queue/`: turns the server does not have yet.
- `chats/`: each chat's turns, so memory can follow when the chat is taken back
  or deleted. At most 2 MiB for a chat, 256 MiB and 5,000 chats in all.

## Building

The Windows, Linux and macOS programs are committed under `bin/`, so the
catalog installs without a build. To build from source, run `sh build.sh`
(see `../scripts/build.sh` for what each system needs).

The server's packages are listed in `program/engine/`, whose
`requirements.in` says how to renew them. The `Hindsight server` workflow
installs and runs the real one on every system.

## License

AGPL-3.0-only, see [LICENSE](LICENSE).
