# How it works

Brainory is five parts on one machine, plus the model accounts you
connect.

```mermaid
flowchart LR
  subgraph You["Your computer(s)"]
    A["Coding agents<br/>Claude Code, Codex, Muse Code,<br/>Antigravity, Gemini CLI, Grok CLI"]
    C["Agent client<br/>hooks, MCP server,<br/>tricktic-mem command"]
    B["Your browser"]
  end
  subgraph Server["Memory machine (Ubuntu 24.04)"]
    S["Memory service<br/>agent API :8190"]
    W["Settings site<br/>:8192"]
    K["Worker<br/>writes, judges, grades,<br/>benchmarks, scorecards"]
    D[("PostgreSQL + pgvector<br/>:8191")]
  end
  M["Model accounts you connect<br/>OpenRouter, OpenAI, Gemini,<br/>Grok, Anthropic, Codex"]
  A <--> C
  C -- "recall, capture, tools" --> S
  B --> W
  S --> D
  W --> D
  K --> D
  K -- "Writer and Judge calls" --> M
  S -- "Search and Ranking calls" --> M
```

| Part | What it does |
| --- | --- |
| **Agent client** | Installed in your home folder by the connect command. Hooks recall memory into each session and send new transcript to the service; an MCP server and the `tricktic-mem` command give agents deliberate access. It holds one private credential for that computer. |
| **Memory service** | The agent API on port 8190. It checks every request's credential and project, stores proposals, answers recall and records which memories were delivered to which session. |
| **Settings site** | The web interface on port 8192, served by the same program. You sign in with your password; it never shows a key again after you save it. |
| **Worker** | A separate background process. It turns captured sessions into proposed memories (Writer), decides what to keep and grades usefulness (Judge), archives memories that keep missing, and runs the weekly benchmark and the daily scorecard. |
| **Database** | PostgreSQL 18 with pgvector. Memories, their full history, recall records, grades and settings live here, and nowhere else. |

## The life of a memory

1. **Captured.** At the end of a turn, the agent's hook sends the new part of
   the transcript, after removing recognised secrets.
2. **Written.** The worker asks the Writer for short, single-fact proposals,
   each linked to its source session, project and commit.
3. **Judged.** The Judge accepts, rejects or leaves it for you on the Review
   page. Agents' own `remember` calls go through the same review.
4. **Recalled.** Search finds candidates by meaning and by exact words, Ranking
   orders them, and recall cut-offs drop weak matches. Only a few short
   memories are handed to the agent.
5. **Graded.** After the session ends, the Judge reads what happened and grades
   each automatically recalled memory: helped, mixed or did not help.
6. **Maintained.** A memory with five independent "did not help" grades, no
   "helped" grade, no protection and thirty days without use is archived.
   Archiving and every edit create a new recorded version.

## Projects and global memory

Each repository gets its own memory the first time an agent works in it.
Global memory holds facts that apply everywhere, such as your preferences.
Recall searches the current project and global memory together. A computer's
credential is limited to agent work: it cannot change settings, accounts or
models, and cannot read quality reports.

## One writer

Exactly one service accepts memory writes. If an agent cannot reach it,
capture waits in a local queue and is sent later; it never writes somewhere
else. This rules out two diverging copies of your memory.

---

▶ Watch Brainory being built on [YouTube: TrickTic](https://www.youtube.com/@TrickTicAI).
