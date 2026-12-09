# Troubleshooting

Start with `sudo tricktic-memory status`. It says whether the service, worker
and settings site are running. The **Health** page on the settings site shows
the rest.

## Install

| You see | Do this |
| --- | --- |
| `This release supports only Ubuntu 24.04 on x86-64.` | Use an Ubuntu 24.04 x86-64 machine or VPS. Other systems are not supported yet. |
| `Run this install step with sudo.` | Run the command with `sudo sh` at the end, as shown. |
| `Install curl and python3, then run this step again.` | `sudo apt install curl python3`, then run the install command again. |
| `The Memory download failed its checksum check. Nothing was installed.` | The download was damaged or changed. Try again; if it repeats, do not install, and report it. |
| `Memory needs Ubuntu running systemd to start its background services.` | Containers without systemd are not supported. Use a VM or a full server. |
| `Port 8190 is already in use. Free it before installing Memory.` (or 8191, 8192) | Stop whatever uses that port, then run the install command again. |
| `An existing Memory install was found. This installer will not adopt or overwrite it.` | Memory never takes over an installation or resources it did not create. Remove the other installation first. |
| `Another Memory install command is running. Wait for it to finish.` | Wait, then run it again if needed. |
| `The install could not finish. Your existing data was retained; check the install and try again.` | Fix the problem printed before it (often network access), then run the same command again. It resumes. |

## First-run guide

| You see | Do this |
| --- | --- |
| The setup code is refused or ran out | `sudo tricktic-memory setup` prints a new one. Each code works once, for 30 minutes. |
| The page does not open from another computer | The site listens on the server only. Run the `ssh -L 8192:127.0.0.1:8192 …` line from the install output on your computer, then open `http://127.0.0.1:8192` there. |
| A certificate is refused | The message names the reason: not a certificate, wrong key, ran out, wrong name or port in use. Nothing that worked was changed. |
| A model test fails | Nothing is applied. Check the key's balance and limits at the vendor, then test again or pick another model. |
| The Writer and Judge cannot be the same | Pick a different model for one of them. |

## Agents

| You see | Do this |
| --- | --- |
| The connect command refuses with a code such as `unsafe_owner` or `unsafe_symlink` | A folder on the path belongs to another account or is a link. Fix its ownership; the command never changes files it does not own. |
| `owner_home_denied` | Your home folder is not your own private folder (another owner, or writable by other users). Fix it, for example with `chmod go-w ~`, and try again. |
| `unmanaged_install` | An agent already has a memory entry that this installer did not write. Remove that entry from the agent's settings, then run again. |
| Codex shows the tools but recalls nothing automatically | Open `/hooks` in Codex and trust the memory hooks. |
| An agent recalls nothing | Check **Connected agents** for that computer, and that the project's capture policy is not Off. New installs have few memories; recall improves as the Writer adds more. |
| Agents on another computer cannot connect | Add an HTTPS address in the guide's Address step, then use the connect command it shows for that address. |

## Memory and quality

| You see | Do this |
| --- | --- |
| No new memories appear | Background work must be on (Models page) and the Writer and Judge must be working (Overview). |
| Proposals pile up in Review | The Judge left them for you, or it is failing. The Overview page names the failing job and its reason. |
| The scorecard shows "not available" | Each score explains why: most need a few days of history or enough graded recalls. See [quality and results](quality-and-results.md). |
| Search finds only exact words | Search is skipped. Apply a Search model on the Models page; every memory is then read once with it. |

## Still stuck

Open an issue at
[github.com/TrickTicAI/brainory/issues](https://github.com/TrickTicAI/brainory/issues).
Include the message you saw and the output of `sudo tricktic-memory status`.
Do not paste setup codes, keys or memory content. Report security problems
privately, as described in the repository's security policy.

---

▶ Watch Brainory being built on [YouTube: TrickTic](https://www.youtube.com/@TrickTicAI).
