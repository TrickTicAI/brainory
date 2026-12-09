# Configuration

Almost everything is set in the browser: accounts, models, background work,
the site address, certificates, capture policy and quality settings. The
installer writes the few files below; you should rarely need to touch them.

## Ports

| Port | What | Listens on |
| --- | --- | --- |
| 8190 | Agent API | This machine only |
| 8191 | Database | This machine only |
| 8192 | Settings site | This machine only |
| 8443, 8444 | Settings site and agent API over HTTPS | Every network interface, only if you install your own certificate in the guide's Address step (you can pick other ports there) |

## Files

| File | Purpose |
| --- | --- |
| `/etc/tricktic-memory/service.env` | Settings of the memory service (below) |
| `/etc/tricktic-memory/worker.env` | Settings of the worker; written by the installer, leave as is |
| `/etc/tricktic-memory/providers.json` | Model access profile shared by service and worker |
| `/etc/tricktic-memory/custody.key` | Encryption key that seals account keys. Back it up with the database: without it, saved keys cannot be read. |
| `/etc/tricktic-memory/database-password` | Generated database password |
| `/var/lib/tricktic-memory/tls` | Your installed certificate and key, if any (private, never shown again) |

All of these are private to the `tricktic-memory` account. Running the
install command again never overwrites them.

## Service settings

`service.env` holds these settings, as the installer writes them:

| Setting | Installed value | Meaning |
| --- | --- | --- |
| `TRICKTIC_MEMORY_MODE` | `serving` | Normal operation |
| `TRICKTIC_MEMORY_DATABASE_URL` | local database on port 8191 | Database address and password |
| `TRICKTIC_MEMORY_LISTEN` | `127.0.0.1:8190` | Agent API address |
| `TRICKTIC_MEMORY_SETTINGS` | `on` | Serve the settings site |
| `TRICKTIC_MEMORY_SETTINGS_LISTEN` | `127.0.0.1:8192` | Settings site address |
| `TRICKTIC_MEMORY_SETTINGS_ORIGIN` | `http://127.0.0.1:8192` | The address your browser uses; an HTTPS address added in the guide is used on top of it |
| `TRICKTIC_MEMORY_SERVICE_PROFILE` | `/etc/tricktic-memory/providers.json` | Model access profile |
| `TRICKTIC_MEMORY_TLS_DIR` | `/var/lib/tricktic-memory/tls` | Where an installed certificate is kept |

Prefer the guide's Address step over editing these by hand: it checks the
address and certificate first and applies them without a restart. After a
manual edit, restart the service with `sudo systemctl restart tricktic-memory`.

## Model access profile

Codex sign-in is available without a `codex_executable` entry. Memory downloads
and checks its own CLI packages. Choose **Follow latest** or **Stay on a chosen
version** on Accounts; no host installation or PATH change is needed.

`providers.json` holds the remaining service paths:

| Field | Installed value | Meaning |
| --- | --- | --- |
| `codex_executable` | omitted | Optional legacy executable override; saving a version policy on Accounts migrates it to managed packages |
| `scratch_directory` | `/var/lib/tricktic-memory/scratch` | Private working folder for adapters that use the profile's scratch path |
| `custody_key` | `/etc/tricktic-memory/custody.key` | The encryption key above |

API key accounts (OpenRouter, OpenAI, Gemini, Grok, Anthropic) are always
offered and need nothing here.

Managed CLI packages and temporary call homes use Memory's private service
state directory. Work already running keeps its version when an update passes
qualification. Older packages are retained; upgrades can increase disk use.

## Limits you can change in the browser

| Setting | Where | Default |
| --- | --- | --- |
| Background work on or off | Models | Off until you turn it on in the guide |
| Capture policy (Learn, Read only, Off) | Capture & privacy | Set for the account; a project can differ |
| On/off comparison and its holdout share | Quality | Off; 10% of sessions when on |

Memory also caps its own requests per hour and calls at once, with defaults
high enough not to bind in normal use. Spending limits in money are set on
each key at its vendor, not in Memory.

---

▶ Watch Brainory being built on [YouTube: TrickTic](https://www.youtube.com/@TrickTicAI).
