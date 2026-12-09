-- EX-07: a Metrix-compatibility client credential for the installed Metrix
-- memory client (hooks, metrix-mem, MCP adapter). It is bound to exactly one
-- account; each request selects that account's binding from its own scope and
-- acts with the binding's owner grant, so every grant, Scope, Fence, expiry and
-- revocation check still applies. Never an owner login or browser credential.
CREATE TABLE memory_compat_credentials (
 id uuid PRIMARY KEY,
 account_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 token_hash text NOT NULL UNIQUE,
 expires_at timestamptz NOT NULL,
 revoked_at timestamptz,
 security_generation bigint NOT NULL DEFAULT security_issue_generation()
);
