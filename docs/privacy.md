# Data and privacy

## Where your data lives

Everything Memory knows is in the PostgreSQL database on the machine where you
installed it: memories and their history, the sessions they came from, recall
records, grades, settings and the keys of the accounts you connect. There is
no TrickTic server and no telemetry. We never receive your memories, usage or
keys.

Account keys are sealed with an encryption key generated at install time and
stored in `/etc/tricktic-memory`, readable only by the service. A saved key is
never shown again, not even to you.

## What leaves the machine

Only calls to the model accounts you connect, and only for the jobs you turn
on:

| Call | Goes to | Contains |
| --- | --- | --- |
| Writer | The account you chose for the Writer | The captured part of a session, with recognised secrets removed |
| Judge | The account you chose for the Judge | A proposed memory and its evidence, or a recalled memory and the session it was used in |
| Search | OpenRouter | The text of a memory when it is stored, and each recall query |
| Ranking | OpenRouter | A recall query and its candidate memories |
| Key check | The vendor | Only the key, to list its models |

With no account connected, nothing leaves the machine. Turning background work
off on the Models page stops Writer and Judge calls at once. Each vendor's own
terms decide what it keeps; check them before you connect a key.

Besides model calls, the install itself downloads the release from GitHub, the
Ubuntu packages it needs and the database image.

## Between your computers and the memory machine

The agent API and the settings site listen on the memory machine only.
Plain HTTP is never accepted from another computer. To reach Memory from
elsewhere, use SSH forwarding, an HTTPS address you already run (such as
Tailscale or a reverse proxy) or your own certificate (see
[install](install.md#the-first-run-guide)).

Each connected computer has its own credential, stored in a private file in
your home folder and never printed. Revoking it on the **Connected agents**
page stops it at once.

## What is captured

Hooks send only the new part of a session's transcript. Before sending, the
client removes recognised secrets such as API keys and tokens. The
**Capture & privacy** page sets the capture policy for your account and for
each project: Learn, Read only or Off.
Recalled memories are handed to agents labelled as untrusted data, not as
instructions.

## Deleting data

- **One memory:** archive or delete it in the Library. The change is kept as
  a recorded version.
- **Sources or a whole project:** the **Your data** page previews what an
  erasure would remove, then permanently erases the selected sources or items,
  or all data in a project. Benchmark questions that used erased sources are
  removed too. The same page creates an export.
- **Everything:** `sudo tricktic-memory uninstall --purge-data` removes the
  database, configuration, keys and upgrade backups.

Upgrade backups in `/var/lib/tricktic-memory-installer` contain your
memories. Protect them like the database.

---

▶ Watch Brainory being built on [YouTube: TrickTic](https://www.youtube.com/@TrickTicAI).
