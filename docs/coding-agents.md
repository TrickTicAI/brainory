# Coding agents

The connect command from the first-run guide sets up every supported agent it
finds in your home folder. It changes only the entries it owns and keeps your
other hooks, MCP servers and settings exactly as they were. Run it again at any
time; it repairs what changed and leaves the rest alone.

## Which agents, and how they connect

| Agent | Automatic recall | Automatic capture | MCP tools | Memory rules added to |
| --- | --- | --- | --- | --- |
| **Claude Code** | Session start and every prompt | End of every turn, session end and before compaction | Yes | `~/.claude/CLAUDE.md` |
| **Codex** | Session start and every prompt | With each prompt, of the turns since the last one | Yes | `~/.codex/AGENTS.md` |
| **Muse Code** | Session start and every prompt | End of every turn, session end and before compaction | Yes | |
| **Antigravity CLI** | Before each model call of a new request | When a turn stops | Yes | |
| **Gemini CLI** | No | No | Yes | `~/.gemini/GEMINI.md` |
| **Grok CLI** | No | No | Yes | `~/.grok/AGENTS.md` |

Hooks are registered in each agent's own settings file, and the MCP server is
registered as `tricktic-memory`. An agent that is not installed is skipped and
can be connected later by running the command again.

Codex asks you to approve new hooks before it runs them. After connecting,
open `/hooks` in Codex and trust the memory hooks; until then Codex has the
MCP tools but no automatic recall or capture.

## What happens automatically

For agents with hooks, you do not have to do anything:

- **Recall.** When a session starts, Memory looks up this project's and your
  global memories that fit the first prompt or branch. With each later prompt
  it looks again. At most a few short memories are added to the agent's
  context, labelled as untrusted data.
- **Capture.** The new part of the transcript is sent to Memory. Recognised secrets such as API keys and tokens are
  redacted on your computer before anything is sent. The Writer turns it into
  proposed memories and the Judge decides what to keep.
- **Grading.** When the session ends, every memory that was recalled
  automatically can be graded by the Judge as helped, mixed or did not help.

Projects need no setup: a repository gets its own memory the first time an
agent works in it. Memories saved as global apply in every repository.

## What agents do on purpose

Every connected agent gets these MCP tools, and the rules file tells it when to
use them:

| Tool | Use |
| --- | --- |
| `recall` | Search this repository's and global memory for a topic. |
| `context_pack` | Get a bounded briefing for a task before starting it. |
| `remember` | Save one durable fact: a preference, a correction, a decision, a gotcha. |
| `correct` | Replace a memory that turned out to be wrong, with a reason. |
| `forget` | Remove a memory that no longer applies. |
| `memory.mark_useful` | Say whether a recalled memory helped. This beats the Judge's grade. |

The same operations work from any shell with the `tricktic-mem` command, which
is useful for agents without MCP and for you:

```sh
tricktic-mem recall "how do we run the database tests"
tricktic-mem remember "Release builds need TRICKTIC_MEMORY_EDITION=release" --global
tricktic-mem correct MEMORY_ID "The API listens on 8190, not 8090" --reason "port changed"
tricktic-mem forget MEMORY_ID
tricktic-mem scorecard
```

`tricktic-mem scorecard` asks for your settings-site password; agents cannot
read quality reports with their own credentials.

## Which agent for which work

| Work | Use | Why |
| --- | --- | --- |
| Long sessions, multi-step changes, anything you will come back to | **Claude Code**, **Codex** or **Muse Code** | Full automatic recall and capture; Claude Code and Muse Code also capture before the context is compacted, so nothing learned early in a long session is lost. |
| Agents that run many model calls per request | **Antigravity CLI** | Memory is added before each model call, and a turn is captured when it stops. |
| Quick questions, one-off scripts | **Gemini CLI** or **Grok CLI** | They use memory on purpose through MCP. Ask them to `recall` first and `remember` what matters. Nothing is captured automatically. |
| Checking or cleaning memory | **The settings site** | Library, Review and Recall lab show exactly what agents see. |

The coding model inside your agent does not need to match the Writer or Judge.
Memory works the same whichever model you code with. If you code with one
vendor's models, picking the Judge from another vendor gives you a second
opinion on what is worth remembering ([accounts and models](accounts-and-models.md)).

## Removing an agent

On the settings site, **Connected agents** lists every computer with its
agents. Revoking a computer ends its credential at once; its agents stop
recalling and capturing on their next request.

---

▶ Watch Brainory being built on [YouTube: TrickTic](https://www.youtube.com/@TrickTicAI).
