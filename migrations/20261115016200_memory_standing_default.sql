-- EX-162: one account-wide standing default. Additive only: no backfill, no
-- change to a project's own recall policy, and no row means off, so applying
-- this migration changes no serving. A project that has its own owner recall
-- policy keeps it; every other project and the global scope follow this row.
CREATE TABLE memory_account_standing_defaults (
    account_id uuid PRIMARY KEY REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
    enabled boolean NOT NULL DEFAULT false,
    max_bytes integer NOT NULL DEFAULT 8000 CHECK (max_bytes BETWEEN 512 AND 8000),
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    updated_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
