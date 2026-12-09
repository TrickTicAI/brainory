-- EX-185: the owner's switch for the task-start chooser.
--
-- Additive only. One row per global memory (the account's own scope) holds
-- the owner's setting for every project of the account. No row means off,
-- so applying this migration changes no serving.
CREATE TABLE memory_task_start_chooser_settings (
    binding_id uuid PRIMARY KEY REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
    enabled boolean NOT NULL DEFAULT false,
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    updated_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
