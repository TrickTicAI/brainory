-- Provisioning is explicit. These records hold no memory corpus or bearer material.
CREATE TABLE memory_facade_authorities (
    id uuid PRIMARY KEY,
    installation_id uuid NOT NULL,
    base_url text NOT NULL CHECK (length(base_url) BETWEEN 1 AND 2048),
    epoch bigint NOT NULL CHECK (epoch > 0),
    revoked_at timestamptz
);
CREATE TABLE memory_facade_accounts (
    id uuid PRIMARY KEY,
    user_id uuid NOT NULL UNIQUE REFERENCES users(id) ON DELETE CASCADE,
    customer_id uuid REFERENCES hosted_customers(customer_id) ON DELETE CASCADE,
    authority_id uuid NOT NULL REFERENCES memory_facade_authorities(id),
    upstream_owner_id text NOT NULL CHECK (length(upstream_owner_id) BETWEEN 1 AND 256),
    revoked_at timestamptz
);
CREATE TABLE memory_facade_bindings (
    id uuid PRIMARY KEY,
    account_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
    repository_id uuid,
    scope_type text NOT NULL CHECK (scope_type IN ('project','global_user')),
    CHECK ((scope_type='project' AND repository_id IS NOT NULL) OR
           (scope_type='global_user' AND repository_id IS NULL)),
    upstream_project_id text NOT NULL CHECK (length(upstream_project_id) BETWEEN 1 AND 256),
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    revoked_at timestamptz,
    UNIQUE(account_id, repository_id)
);
CREATE UNIQUE INDEX memory_facade_global_binding ON memory_facade_bindings(account_id) WHERE scope_type='global_user';
CREATE TABLE memory_facade_grants (
    id uuid PRIMARY KEY,
    binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
    actor_id uuid NOT NULL,
    actor_kind text NOT NULL CHECK (actor_kind IN ('owner','agent')),
    -- Only memory-specific agent bearers use this hash; owners use native identity.
    token_hash text UNIQUE,
    credential_id uuid NOT NULL UNIQUE,
    capabilities text[] NOT NULL,
    sensitivities text[] NOT NULL CHECK (cardinality(sensitivities) > 0),
    read_only boolean NOT NULL DEFAULT true,
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    security_generation bigint NOT NULL DEFAULT public.security_issue_generation(),
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    CHECK ((actor_kind='agent' AND token_hash IS NOT NULL) OR
           (actor_kind='owner' AND token_hash IS NULL)),
    UNIQUE(binding_id, actor_id)
);
CREATE TABLE memory_facade_audit (
    request_id uuid PRIMARY KEY,
    grant_id uuid NOT NULL REFERENCES memory_facade_grants(id) ON DELETE CASCADE,
    -- Route template only: never concrete IDs, query, text, paths or content digests.
    operation text NOT NULL,
    outcome text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX memory_facade_audit_retention ON memory_facade_audit(created_at);
