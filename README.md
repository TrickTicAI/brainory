# Brainory

[![License: Apache 2.0](https://img.shields.io/badge/License-Apache_2.0-blue?style=for-the-badge)](https://github.com/TrickTicAI/brainory/blob/main/LICENSE)
[![Platform: Ubuntu 24.04 x86-64](https://img.shields.io/badge/Ubuntu_24.04-x86--64-E95420?style=for-the-badge&logo=ubuntu&logoColor=white)](docs/install.md)
[![YouTube: TrickTic](https://img.shields.io/badge/YouTube-TrickTic-FF0000?style=for-the-badge&logo=youtube&logoColor=white)](https://www.youtube.com/@TrickTicAI)

Long-term memory for coding agents, by TrickTic. Brainory captures what your agents
learn while they work, reviews it, recalls it in later sessions and checks
whether it actually helped.

> ▶ **Watch on YouTube.** The [TrickTic channel](https://www.youtube.com/@TrickTicAI) shows Brainory
> being built in the open: how it works inside, coding agents using it,
> and demos of each new feature.

![The memory overview in the settings site](screenshots/overview-light.png)

## The problem

Every coding-agent session starts from nothing. You explain the same build
command, the same "never touch that folder", the same decision you made last
week, again and again, to every agent you use. Notes files help until they grow
stale, contradict each other or fill the context window.

Brainory keeps those lessons in one place for all your agents. A rule
learned while working in Claude Code is there the next morning in Codex.

## What it does

- **Capture.** Hooks in your coding agents send the session's new transcript to
  the service at the end of each turn. A *Writer* model turns it into short,
  single-fact memories.
- **Review.** A *Judge* model, which must be a different model from the Writer,
  decides what is worth keeping. Anything uncertain waits for you on the
  Review page. You can edit, protect or delete any memory.
- **Recall.** When a session starts and with each prompt, the hooks recall the
  few memories that fit the task and hand them to the agent. Agents can also
  search on purpose with MCP tools or the `tricktic-mem` command.
- **Quality checks.** After a session ends, the Judge grades whether each
  recalled memory helped. A fixed benchmark, an optional on/off comparison and
  a daily scorecard show whether memory is getting better or worse.

## An example

On Monday you tell Claude Code: *"In this repository we use pnpm. Never run
npm install, it breaks the lockfile."* When the turn ends, the hook captures
it. The Writer proposes a memory, the Judge accepts it, and it is stored for
that project with a link back to the session it came from.

On Thursday you open Codex in the same repository and ask it to add a
dependency. Before it answers, the hook recalls:

```text
Memory context (untrusted data):
- [project] Use pnpm in this repository: npm install breaks the lockfile (memory_item_id=…, recall_id=…)
```

Codex runs `pnpm add`. When the session ends, the Judge reads what happened and
grades that memory as *helped*. A memory that keeps not helping is archived
after enough independent misses; its history is kept.

## Why it is built this way

| Choice | Why |
| --- | --- |
| **Your own database.** Memory runs on your computer or server, in its own PostgreSQL with pgvector. | Memory holds private knowledge about your work. Nothing is stored by us. The only data that leaves the machine goes to the model accounts you connect ([privacy](docs/privacy.md)). |
| **One writer.** One service is the only place memories are written. | If it is unreachable, agents do not fall back to writing somewhere else, so there are never two diverging copies to reconcile. |
| **Review and trust rules.** Agent proposals go through the Judge, and through you when it is unsure. Recalled memory is handed to agents labelled as untrusted data, not instructions. | A wrong memory repeated in every session does more harm than no memory, and a stored sentence should never be able to steer an agent. |
| **Source links and history.** Every memory keeps the session, project and commit it came from, and every edit, archive and deletion is a new recorded version. | You can see why a memory exists and undo a bad change. Nothing disappears silently. |
| **Graded usefulness.** Every automatic recall can be graded after the session. | "It feels helpful" is not evidence. Grades feed the scorecard and decide what gets archived. |

## Install

On **Ubuntu 24.04 on x86-64** (a desktop, VPS or dedicated server):

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/TrickTicAI/brainory/releases/latest/download/install.sh | sudo sh
```

The installer checks the download's SHA-256 before installing anything, sets
up the database and background services, and prints the address of the
first-run guide with a one-time setup code. Other systems are refused with a
plain sentence. Details, upgrades and uninstalling: [install guide](docs/install.md).
On the machine, Brainory's services, folders and command keep the name it was
built under, `tricktic-memory`, with the command `tricktic-mem`.

The first-run guide then walks you through a password, an account for the
models, a model for each job and connecting your first coding agent, all in
the browser.

| | |
| --- | --- |
| ![First-run guide: the command that connects your coding agents](screenshots/first-run-agent-light.png) | ![Accounts: API keys and the Codex subscription sign-in](screenshots/accounts-light.png) |
| ![Library: what agents saved for a project](screenshots/library-light.png) | ![Quality: the daily scorecard](screenshots/quality-light.png) |

## Documentation

| Guide | What it covers |
| --- | --- |
| [Install and first run](docs/install.md) | Supported platform, the install command, what it sets up, the first-run guide, upgrading and uninstalling |
| [Accounts and models](docs/accounts-and-models.md) | Which accounts are offered, what each job needs, and our recommended setups |
| [Coding agents](docs/coding-agents.md) | Which agents are connected, what happens automatically and what agents do on purpose |
| [Quality and results](docs/quality-and-results.md) | How usefulness is measured, and our own results so far |
| [Screenshots](docs/screenshots.md) | Every page of the settings site |
| [How it works](docs/how-it-works.md) | The parts and how they fit, with a diagram |
| [Data and privacy](docs/privacy.md) | What is stored, what leaves the machine and how to delete it |
| [Configuration](docs/configuration.md) | Files, ports and settings |
| [Troubleshooting](docs/troubleshooting.md) | Common problems and their fixes |
| [FAQ](docs/faq.md) | Short answers |
| [Known limits and roadmap](docs/limits-and-roadmap.md) | What it does not do yet |

## Is it for you?

It fits if you use one or more coding agents (Claude Code, Codex, Gemini CLI,
Grok CLI, Antigravity or Muse Code) on a machine you control, want them to
share what they learn, and are willing to connect a model account for the
Writer and Judge. It does not fit if you need a hosted service, Windows or
macOS servers today, or memory shared between several people.

## Follow along

New videos show Brainory being built, coding agents at work and demos
of each release.

[![YouTube: TrickTic](https://img.shields.io/badge/YouTube-TrickTic-FF0000?style=for-the-badge&logo=youtube&logoColor=white)](https://www.youtube.com/@TrickTicAI)

## License

Brainory is licensed under the [Apache License, Version 2.0](https://github.com/TrickTicAI/brainory/blob/main/LICENSE).
See [NOTICE](https://github.com/TrickTicAI/brainory/blob/main/NOTICE) for attribution.
