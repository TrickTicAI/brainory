# Security policy

Brainory stores what coding agents learn while they work, so we treat
security problems seriously and handle them privately.

## Reporting a vulnerability

Please **do not open a public issue, discussion or pull request** for a
security problem.

Report it privately through GitHub's private vulnerability reporting:
open the repository's **Security** tab and choose **Report a vulnerability**,
or go straight to
<https://github.com/TrickTicAI/brainory/security/advisories/new>.

Please include:

- what an attacker could do, and what they need first (network access, a
  local account, a leaked token, ...);
- the version or commit you tested and how it was installed;
- steps or a small proof of concept that reproduce it.

Leave out real credentials and the contents of real memories; invented data
is enough.

## What happens next

We aim to acknowledge a report within five working days, agree on a fix and a
disclosure date with you, and credit you in the advisory unless you prefer
otherwise. Fixes are released for the latest release only.

## Scope

In scope: the memory service and worker, the settings site, the agent client
and installers, the release package and its installer, and the database
migrations in this repository.

Out of scope: problems in third-party dependencies that are already public
(report those upstream; we will update), and findings that need an attacker
who already controls the machine or the account the service runs under.
