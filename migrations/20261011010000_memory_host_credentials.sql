-- EX-10: a native host credential for agent sessions started outside the ADE
-- (one per host home). It names exactly one account. Each request names its
-- scope; the service selects that account's one binding and acts with a
-- per-binding agent grant issued to this credential, never the owner grant.
-- The grant's own token hash is not a bearer secret, so the grant is usable
-- only through this credential and every grant, Scope and Fence check applies.
CREATE TABLE memory_host_credentials (
 id uuid PRIMARY KEY,
 account_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 token_hash text NOT NULL UNIQUE,
 expires_at timestamptz NOT NULL,
 revoked_at timestamptz,
 security_generation bigint NOT NULL DEFAULT security_issue_generation()
);
CREATE TABLE memory_host_grants (
 host_credential_id uuid NOT NULL REFERENCES memory_host_credentials(id) ON DELETE CASCADE,
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
 grant_id uuid NOT NULL UNIQUE REFERENCES memory_facade_grants(id) ON DELETE CASCADE,
 PRIMARY KEY (host_credential_id, binding_id)
);
