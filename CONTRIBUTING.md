# Contributing to Brainory

Thanks for helping. This guide covers how to build and test the project and
the terms under which contributions are accepted.

## Build and test

You need:

- Rust 1.96 with `rustfmt` and `clippy` (`rustup toolchain install 1.96.0 --component rustfmt,clippy`)
- Python 3.10 or newer
- Node 20.19 or newer, for the settings site
- Docker, for the disposable Postgres + pgvector database the Rust tests use

Run every check the CI runs:

```sh
python3 scripts/check.py
```

or one group at a time: `rust`, `python`, `licenses` or `settings`, for
example `python3 scripts/check.py rust`. The database tests start a new,
throwaway database container for each run and remove it afterwards; nothing
connects to a real memory service.

The settings site is built ahead of time and its output in
`apps/settings/dist` is committed, because the service embeds it. If you
change `apps/settings`, run `npm ci && npm run build` there and commit the new
`dist` with your change.

If you change dependencies, regenerate the license report and commit it:

```sh
python3 scripts/ops/public/licenses.py --output THIRD-PARTY-LICENSES.md
```

The check fails when a dependency's license is not on the allow list in
`scripts/ops/public/license-policy.json`.

## Pull requests

- Keep each pull request to one change, with tests for new behaviour.
- Describe what changed and how you tested it; the template asks for both.
- Never include credentials, personal data or real memory content, including
  in tests, fixtures and logs. Use invented values.
- Security problems go through private reporting, not pull requests; see
  [SECURITY.md](https://github.com/TrickTicAI/brainory/blob/main/SECURITY.md).

## License and sign-off

Brainory is licensed under the [Apache License 2.0](https://github.com/TrickTicAI/brainory/blob/main/LICENSE). By
contributing, you agree that your contribution is licensed under the Apache
License 2.0 as well.

Every commit must carry a Developer Certificate of Origin sign-off. It
certifies that you wrote the change or otherwise have the right to submit it
under the project's license; read the full text at
<https://developercertificate.org/>. Add the sign-off with `git commit -s`,
which appends a line like:

```text
Signed-off-by: Your Name <you@example.com>
```

Use your real name and an email address you are happy to publish. Pull
requests with unsigned commits cannot be merged; `git rebase --signoff main`
adds the sign-off to commits you already made.

## Code of conduct

Everyone taking part is expected to follow the
[Code of Conduct](https://github.com/TrickTicAI/brainory/blob/main/CODE_OF_CONDUCT.md).
