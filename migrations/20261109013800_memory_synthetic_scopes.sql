-- Owner-enrolled synthetic scopes never inherit account models or egress.
-- This marker also prevents an existing/private project being adopted as a canary.
CREATE TABLE memory_synthetic_scopes (
    binding_id uuid PRIMARY KEY REFERENCES memory_facade_bindings(id),
    parent_grant_id uuid NOT NULL REFERENCES memory_facade_grants(id),
    owner_grant_id uuid NOT NULL UNIQUE REFERENCES memory_facade_grants(id),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
