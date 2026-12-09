-- ADE adapter service credentials are separate from agent and owner credentials.
-- No raw bearer material and no browser credentials.
CREATE TABLE memory_service_credentials (
 id uuid PRIMARY KEY,
 grant_id uuid NOT NULL REFERENCES memory_facade_grants(id) ON DELETE CASCADE,
 token_hash text NOT NULL UNIQUE,
 expires_at timestamptz NOT NULL,
 revoked_at timestamptz,
 security_generation bigint NOT NULL DEFAULT security_issue_generation()
);
