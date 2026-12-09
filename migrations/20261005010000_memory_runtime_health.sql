-- Process liveness only. This table carries no memory, credential or authority.
CREATE TABLE memory_runtime_heartbeats (
    instance_id uuid PRIMARY KEY,
    component text NOT NULL CHECK (component = 'worker'),
    last_seen timestamptz NOT NULL DEFAULT clock_timestamp()
);
