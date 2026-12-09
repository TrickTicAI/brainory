-- EX-130: no row and every new row default to off. No provider activation.
CREATE TABLE memory_jev_config (
 binding_id uuid PRIMARY KEY REFERENCES memory_facade_bindings(id),
 revision bigint NOT NULL DEFAULT 1,
 configuration jsonb NOT NULL,
 calls bigint NOT NULL DEFAULT 0 CHECK(calls>=0),
 reserved_microusd bigint NOT NULL DEFAULT 0 CHECK(reserved_microusd>=0)
);
-- Content-free dispatch receipts. Unknown outcomes retain their reservation.
CREATE TABLE memory_jev_usage (
 id uuid PRIMARY KEY,
 tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id),
 expires_at timestamptz NOT NULL,
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 configuration_revision bigint NOT NULL,
 state text NOT NULL CHECK(state IN ('dispatched','succeeded','failed','timeout')),
 reserved_microusd bigint NOT NULL CHECK(reserved_microusd>=0),
 input_tokens bigint,
 candidates integer NOT NULL CHECK(candidates BETWEEN 1 AND 8),
 included integer,
 excluded integer,
 uncertain integer,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX memory_jev_usage_binding ON memory_jev_usage(binding_id,created_at);

CREATE INDEX memory_jev_usage_tenant ON memory_jev_usage(tenant_id,created_at);
