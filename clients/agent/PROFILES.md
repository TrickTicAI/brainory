# Installed binding profiles

Commands and reports remain `memory.client.v1`. The second binding installed in
one home atomically upgrades the private `memory-client.json` to version 2:

```json
{"version":2,"legacy_binding":"<first binding UUID>","profiles":{"<binding UUID>":{"version":1,"binding_id":"<same UUID>","url":"https://memory.example", "token":"<private scoped agent credential>"}}}
```

Each profile retains its own existing v1 fields, credential, workspace
attestations and transcript roots. There are at most 32 profiles and the entire
private config is bounded to 64 KiB. The installer keeps independent generation
and completion records per binding. It leaves the first binding's old capture
spool in place, including pending payloads, and uses a separate UUID directory
for every later binding. Rotation does not drain spools. Revocation removes only
that profile's credential and spool/receipt state; shared hooks remain while any
other profile is installed. The legacy binding marker survives its revocation
while sibling profiles remain.

A project's current attested workspace selects its profile. The authenticated
`/binding` Scope must be an agent Scope with the same repository as the
attestation. An independently provisioned global profile has no workspace or
repository and is recall-only. Its authenticated tenant, owner, installation,
authority, authority epoch and origin must match the project's. No owner bearer
or broad cross-project grant is used. Outside an attested project, only the
independently authenticated global recall profile may be selected. This never
authorizes capture, context composition or a project write. An ambiguous project
selection is rejected.

Version 1 single-binding configurations retain their existing behavior. Version
2 recall returns `tricktic.memory.client-recall.v2` in `structuredContent`:
`{contract, results: [{binding_id, scope, fence, result}]}`. Each `result` is the
original service MCP result with its original recall/event IDs, snapshot,
provenance and ranking metadata. Text content blocks remain available to existing
hook consumers. There is no synthetic combined server receipt or score.
A deliberate recall with implicit project and global scopes and no caller
budget asks for five project items and three global items. Explicit scopes
or budgets retain the equal division with any remainder assigned first.
Explicit scope filters cannot expand the selected project/global pair. Item,
character and token budgets are divided between requested legs; a budget too
small for every leg is rejected. Every leg is authenticated and fence-checked
before and after retrieval, and all legs are checked again before publication.
Failure of a requested leg rejects the aggregate rather than presenting partial
results as complete.

Feedback in version 2 requires the original `recall_id`. A bounded private
receipt index routes it only to the originating profile/credential and recalled
item. Missing, rotated or cross-project receipts are rejected. The global grant
is deliberately recall-only, so global feedback is denied; it is never retried
with a project or owner credential. Correct/forget/remember remain operations of
the selected project, with no global write fallback.

A deployment must first update the daemon/server content-addressed bundle pins.
An older installer does not understand version 2 and must not be delivered to an
upgraded home. Rolling back the service does not authorize downgrading that
bundle or replaying another profile's outbox. Provisioning global/project
bindings, attesting workspaces, and production coverage remain separate service
and ADE responsibilities; this configuration format creates none of them.
