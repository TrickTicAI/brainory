# Memory site

The owner's site for TrickTic Memory, with sign-in: Home and the memory
screens (Library, Review, Graph, Ask memory, Health, Quality and the Settings
group, in `src/memory`) and the Models group (Models, Accounts, Usage and
History). Built to `dist`, which is committed and embedded in the
`memory-service` binary.

The pages call the memory service that serves them: its sign-in, its account
settings API and its memory screens' API. `src/fake` is an in-memory stand-in
for the settings pages' component tests and the synthetic preview
(`preview/`, invented data only, never built into `dist`). Shared parts are in
`src/ui` and `src/kit.tsx`; theme tokens in `src/styles/base.css`.

The same build is served under `embed/` for the ADE's Memory window, signed in
by a one-time ticket (`src/embed.ts`,
[embed contract](../../docs/specs/memory-embed.md)). Every request address in
the sources is relative so that this works.

`src/memory` was moved from the ADE (example-project `apps/web/src/memory` at
`9faa1e901`); what moved and what changed is in
[docs/ops/ex-38-memory-screens.md](../../docs/ops/ex-38-memory-screens.md).

How it is built, embedded and checked, and how the browser journey runs it on
a real service: [docs/ops/settings-app.md](../../docs/ops/settings-app.md).
What the pages call: [docs/specs/settings-ui-api.md](../../docs/specs/settings-ui-api.md).
