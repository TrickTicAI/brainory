-- Fleet metadata is scoped to a verified facade binding. No bearer is durable.
CREATE TABLE memory_clients (
    id uuid PRIMARY KEY,
    binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
    host_id uuid NOT NULL,
    daemon_id uuid NOT NULL,
    owner_actor uuid NOT NULL,
    home jsonb,
    origin text NOT NULL,
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    generation bigint NOT NULL DEFAULT 1 CHECK (generation > 0),
    credential_id uuid REFERENCES memory_facade_grants(id),
    online boolean NOT NULL DEFAULT false,
    reported_at timestamptz,
    report jsonb,
    revoked boolean NOT NULL DEFAULT false,
    erased boolean NOT NULL DEFAULT false,
    cleanup_complete boolean NOT NULL DEFAULT false,
    workspaces jsonb NOT NULL DEFAULT '{}',
    transcript_roots jsonb NOT NULL DEFAULT '[]',
    UNIQUE(binding_id, host_id)
);
CREATE TABLE memory_client_commands (
    id uuid PRIMARY KEY,
    client_id uuid NOT NULL REFERENCES memory_clients(id) ON DELETE CASCADE,
    binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
    actor_id uuid NOT NULL,
    request_key text NOT NULL CHECK (length(request_key) BETWEEN 1 AND 128),
    action text NOT NULL CHECK(action IN ('install','repair','refresh','rotate','revoke')),
    generation bigint NOT NULL,
    fence jsonb NOT NULL,
    state text NOT NULL CHECK(state IN ('pending','complete','failed')) DEFAULT 'pending',
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    UNIQUE(binding_id,actor_id,request_key)
);
CREATE INDEX memory_client_commands_pending ON memory_client_commands(client_id,created_at) WHERE state='pending';
CREATE TABLE memory_client_credentials (
    client_id uuid NOT NULL REFERENCES memory_clients(id) ON DELETE CASCADE,
    grant_id uuid PRIMARY KEY REFERENCES memory_facade_grants(id) ON DELETE CASCADE,
    issued_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE TABLE memory_client_probes (
    id uuid PRIMARY KEY,
    binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
    actor_id uuid NOT NULL,
    client_id uuid NOT NULL REFERENCES memory_clients(id) ON DELETE CASCADE,
    request_key text NOT NULL,
    client_revision bigint NOT NULL,
    fence jsonb NOT NULL,
    status text NOT NULL DEFAULT 'pending',
    result jsonb,
    expires_at timestamptz NOT NULL DEFAULT clock_timestamp()+interval '15 minutes',
    UNIQUE(binding_id,actor_id,request_key)
);
