# Install and first run

## What you need

- **Ubuntu 24.04 LTS on x86-64**: a desktop, a VPS or a dedicated server.
  Other systems are refused before anything is installed, with this sentence:

  ```text
  This release supports only Ubuntu 24.04 on x86-64.
  ```

  ARM64 is planned ([limits and roadmap](limits-and-roadmap.md)).
- systemd, `sudo`, `curl` and `python3`.
- Internet access to GitHub, Ubuntu's package mirrors and the container
  registry that holds the database image.
- Free local ports 8190, 8191 and 8192.

## Install

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/TrickTicAI/brainory/releases/latest/download/install.sh | sudo sh
```

To install a particular version, use its tag instead of `latest`:

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/TrickTicAI/brainory/releases/download/VERSION/install.sh | sudo sh
```

The `install.sh` of each release is tied to that release. It downloads the one
package, checks it against the SHA-256 written into the script and stops if it
does not match:

```text
The Memory download failed its checksum check. Nothing was installed.
```

Every release also carries `SHA256SUMS`, so you can check the files yourself.
If you prefer to read before you run: download the package from the release
page, check it with `sha256sum --check SHA256SUMS`, extract it, and run
`sudo python3 install.py install --package .` in the extracted folder.

## What the install sets up

| Part | Details |
| --- | --- |
| Database | PostgreSQL 18 with pgvector, in a pinned container with its own persistent volume. Docker, Git and curl are added if missing. You never need to run a Docker command. |
| Memory service | The agent API and the settings site, as a system service that starts again after a reboot. |
| Worker | The background process that writes, judges and grades memories, also a system service. |
| Configuration | Private files in `/etc/tricktic-memory`, including a generated database password and encryption key. |
| Codex | A pinned copy of the Codex command-line tool, used only if you sign in with a ChatGPT subscription. |

The service and worker run as their own `tricktic-memory` system account.
Ports 8190 (agents), 8191 (database) and 8192 (settings site) listen on the
machine itself only. Installing does not connect any account and does not
allow any model calls; you do that in the guide.

When the services answer, the installer prints something like this:

```text
Memory is running and will start again after a reboot.
Memory is set up for its first owner.
Open: http://127.0.0.1:8192
From another computer: run "ssh -L 8192:127.0.0.1:8192 YOU@THIS-SERVER" there, then open the same address.
Setup code: ABCDE-FGHJK-LMNPQ-RSTUV-WXYZ2
The code works once, for 30 minutes. Run this command again for a new one.
To show a new setup code: sudo tricktic-memory setup
To uninstall and keep your data: sudo tricktic-memory uninstall
```

Keep the setup code private: it lets whoever has it set the owner password.

## The first-run guide

Open the printed address. On a server without a screen, run the printed `ssh`
line on your own computer first and open the same address there.

| Step | What you do |
| --- | --- |
| Password | Enter the setup code and choose a password of 12 characters or more. |
| Database | Usually already done. If updates are waiting, one button applies them. |
| Address | Keep "this computer only", or add an HTTPS address you already have (for example through Tailscale or a reverse proxy), or paste your own certificate. Plain HTTP never leaves the machine. |
| Account | Connect at least one model account. See [accounts and models](accounts-and-models.md). |
| Models | Pick, test and apply a model for each job (Search, Ranking, Writer, Judge), then turn background work on. Search and Ranking can be skipped. |
| Coding agent | Copy the command the page shows and run it on the computer where your agents run. See below. |
| Ready | Press **Open Memory**. |

Each step shows whether it is done. You can close the browser and come back:
the guide opens on the first step that is not done. Any step can be skipped
for now, and the guide stays in the menu as **Setup guide**.

![First-run guide: ready](../screenshots/first-run-ready-light.png)

## Connect your coding agents

The guide's last step shows a command like this, with a fresh one-time code:

```sh
curl -fsS http://127.0.0.1:8190/api/memory/v1/host/install.py | python3 - --url http://127.0.0.1:8190 --code QRSTU-VWXYZ-23456-ABCDE-FGHJK
```

Run it as your normal user (not with `sudo`) on the computer where you use
your agents. It needs Python 3 and curl. It checks the client files before
writing anything, finds the agents installed in your home folder, connects
each one and reports back, so the page turns done by itself and names the
agents it set up. The code works once, for 30 minutes.

For agents on another computer, first add an HTTPS address in the Address step;
the page then offers a command that uses it. To connect more computers later,
open **Setup guide** again. Which agents are connected and how: [coding agents](coding-agents.md).

## Everyday commands

```sh
sudo tricktic-memory status     # are the services running?
sudo tricktic-memory setup      # print a new setup code (before a password is set)
```

## Upgrade

Run the newer release's install command. Memory stops the service and worker,
writes a private local backup of the database, applies the new schema updates,
switches to the new programs and checks that everything answers. Your
settings, accounts and memories are kept.

If an upgrade fails, it says so and keeps your data and secrets; fix the
reported problem and run the same command again. Running the install command
again is also how you repair stopped services or resume an interrupted install.

## Uninstall

```sh
sudo tricktic-memory uninstall
```

This removes the three services and the database container and keeps
everything else: the database volume, private configuration, encryption key,
upgrade backups and release files. Running the install command again brings
the services back with your data.

To also delete all memories, credentials and backups:

```sh
sudo tricktic-memory uninstall --purge-data
```

Docker and other shared system packages are left installed either way.

## Where things are

| What | Where |
| --- | --- |
| Programs | `/opt/tricktic-memory/current` |
| Private configuration | `/etc/tricktic-memory` |
| Service home and TLS files | `/var/lib/tricktic-memory` |
| Install record and upgrade backups | `/var/lib/tricktic-memory-installer` |
| Database volume | Docker volume `tricktic-memory-release-data` |
| Services | `tricktic-memory`, `tricktic-memory-worker`, `tricktic-memory-release-db` |

Upgrade backups contain your memories. Keep them as safe as the configuration
folder, and keep your own regular backups too.

---

▶ Watch Brainory being built on [YouTube: TrickTic](https://www.youtube.com/@TrickTicAI).
