# Install Memory on Ubuntu (EX-48)

The first release targets **Ubuntu 24.04 LTS on x86-64**, including VPSs and
dedicated servers. ARM64, other Ubuntu versions and other operating systems
are refused before installation. Releases are published on the public
repository's [GitHub Releases](https://github.com/TrickTicAI/brainory/releases),
where they download without a GitHub sign-in. Each one is built from the
public source code in a clean container and published with the
[public release procedure](public-release.md).

## One install step

Install the latest release:

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/TrickTicAI/brainory/releases/latest/download/install.sh | sudo sh
```

To install one exact version, copy the install command from its release
notes. For example, with `VERSION` replaced by that release's tag:

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/TrickTicAI/brainory/releases/download/VERSION/install.sh | sudo sh
```

The versioned installer downloads the one package, checks the SHA-256 embedded
in the installer, and then installs it. The release also carries `SHA256SUMS`
for checking the downloads independently. A downloaded, checked archive can be
extracted and installed with `sudo python3 install.py install --package .`.

The computer needs systemd, sudo/root access, curl and Python 3, and internet
access to GitHub, Ubuntu's package repositories and the database image registry.
The installer adds Docker, Git and curl if needed and starts Docker. It creates
a dedicated PostgreSQL 18 database with pgvector in a digest-pinned container
and named persistent volume. Docker is an implementation dependency; there is
no Docker command or database file for the owner to edit.

The API, worker and database have system services enabled for reboot. The API
and worker run as the `tricktic-memory` system account. The provider profile,
database credentials and random encryption key are private. The package includes
Codex for the supported subscription sign-in; connecting accounts, choosing
models and enabling background model work stay in the guide. Installing Memory
does not connect an account or authorize model spending.

Ports 8190 (agents), 8191 (database) and 8192 (settings) are loopback-only. An
occupied port or an existing unrecognized Memory installation stops a first
install. Existing memory-host installations are not adopted by this installer.

When the services answer, the command prints the
[first-run guide](ex-39-first-install.md)'s address and one-time setup code.
On a VPS, follow the printed SSH forwarding instruction to open the guide from
your computer. Keep the setup code private. Obtain a new code if it expires:

```sh
sudo tricktic-memory setup
sudo tricktic-memory status
```

## Repeat, upgrade and uninstall

Run the same install step again to resume an interrupted install or repair
stopped services. Existing secrets, provider configuration, accounts and data
are preserved. Before setting a password, a repeat prints a fresh setup code;
after setting one, it tells you to sign in with it.

To upgrade, run the newer release's install step. Memory stops its API and
worker, writes a local private database backup, applies the packaged schema
updates, selects the new binaries and checks readiness. Changed or removed
historical migrations are refused before stopping services. A failed upgrade
retains data and secrets and reports failure; it does not pretend to undo
migrations by switching to older binaries. Retry the same version after fixing
the reported failure. Database major/image changes require a separately tested
upgrade and are refused by this installer.

```sh
sudo tricktic-memory uninstall
```

Uninstall removes the three services and database container, retaining the
database volume, private configuration, encryption key, local upgrade backups,
system account and release files. Running the install step again restores the
services. Docker and other shared system packages are retained.

To explicitly remove this install's data, credentials and local upgrade
backups as well:

```sh
sudo tricktic-memory uninstall --purge-data
```

## Paths

| Purpose | Location |
| --- | --- |
| Release files | `/opt/tricktic-memory/releases/COMMIT` |
| Selected release | `/opt/tricktic-memory/current` |
| Private service configuration | `/etc/tricktic-memory` |
| Private database bootstrap configuration | `/etc/tricktic-memory-database` |
| Service home, scratch and TLS files | `/var/lib/tricktic-memory` |
| Installer record and pre-upgrade backups | `/var/lib/tricktic-memory-installer` |
| Database volume | Docker volume `tricktic-memory-release-data` |
| Services | `tricktic-memory.service`, `tricktic-memory-worker.service`, `tricktic-memory-release-db.service` |

These are customer install paths, not a replacement for the
[memory-host deployment pipeline](deployment-pipeline.md). Backups contain
private knowledge; retain them with the configuration and custody key. The
automatic pre-upgrade backup does not replace an owner's regular backup policy.

## Building a release candidate

Use a clean committed Ubuntu 24.04 x86-64 task or release checkout. The build
needs the repository's installed toolchain. On a shared host, run it through
the [admission launcher](ci-validation.md), for example:

```sh
python3 "$HOME/.local/share/validation-runners/controller/run-validation.py" \
  --size heavy --timeout 3600 --wait forever -- \
  python3 scripts/ops/release/build.py --version v0.1.0 \
  --output /tmp/memory-release-v0.1.0
```

The builder uses both Cargo `--release` and compile-time
`TRICKTIC_MEMORY_EDITION=release`, packages the service, worker and migration
tool together. The service obtains and qualifies its own Codex package from
the official release source; no host Codex installation is needed. Accounts
offers automatic updates or an exact version, with a reason if a candidate fails.
It includes migrations, install tooling and license notices. It writes the
archive, versioned bootstrap script, checksum file and source identity locally.
It neither uploads a release nor installs anything. Building alone is not
validation or evidence that the full first-run rehearsal passed.

Publication requires the owner's separate go after the full validation gate
and clean-machine rehearsal. The package's commit, checksum and rehearsal
evidence must match the release being published. A public release is built
from the public copy, not from this checkout, and published with the
[public release procedure](public-release.md).

## Clean-machine rehearsal

`scripts/ops/release/rehearse.py` boots a new official Ubuntu 24.04 cloud image
under QEMU/KVM, inside a bounded Docker container. QEMU and cloud-image tools
are installed only in its temporary tool image. It needs the host's existing
Docker, `/dev/kvm` and SSH client; it installs no tools or services on the host.
The image checksum is checked before boot and recorded with the package hash.

```sh
python3 "$HOME/.local/share/validation-runners/controller/run-validation.py" \
  --size heavy --timeout 3600 --wait forever -- \
  python3 scripts/ops/release/rehearse.py \
  --package /tmp/memory-release-v0.1.0/tricktic-memory-v0.1.0-ubuntu-24.04-x86_64.tar.gz \
  --sha256 PACKAGE_SHA256 --work /tmp/memory-owner-rehearsal
```

To rehearse a published release as a stranger would, replace `--package` and
`--sha256` with `--public-install` and the release's public `install.sh`
address. The VM, which holds no GitHub credentials, then runs the README's
`curl … | sudo sh` command for the first and the repeated install, and
records the downloaded package's checksum in the evidence:

```sh
python3 scripts/ops/release/rehearse.py \
  --public-install https://github.com/TrickTicAI/brainory/releases/latest/download/install.sh \
  --work /tmp/memory-public-rehearsal
```

The VM installs the exact packaged API and worker, repeats the install, checks
the worker heartbeat, and opens the real browser guide. Test instrumentation
changes only the private profile's Codex executable to a downstream stand-in:
the account sign-in and Writer/Judge calls use invented answers, with no real
credentials or spending. The guide connects that account, tests and applies
distinct Writer and Judge models, turns on background work, explicitly skips
Search and Ranking, and connects an agent using its displayed command. The
real worker judges the invented save, and the installed client recalls it.
This scenario does not qualify live provider access or semantic search.

The harness reboots the VM and proves that sign-in, secrets, the three services
and recalled content survive. It then stops the services and prepares an
explicit older-schema fixture with the latest migration pending. The actual
installer must create a private readable backup, apply that migration, retain
secrets and restore agent recall. This tests the migration path; it does not
claim compatibility with a historical binary release. It uninstalls twice, reinstalls against retained
data, checks recall again, and exercises explicit purge. Container cleanup
checks the exact invocation label. Private diagnostics stay in the scratch
directory; `evidence.json` contains only identities and check outcomes.

Focused tests in `scripts/tests/test_owner_release.py` additionally exercise
package tampering, unsupported platforms, foreign resource refusal, secret
preservation, migration history refusal and interruption during an upgrade.
