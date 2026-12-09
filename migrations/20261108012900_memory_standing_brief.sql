-- Opt-in serving only. Existing memory history is neither backfilled nor edited.
ALTER TABLE memory_item_store_state
    ADD COLUMN standing_brief_enabled boolean NOT NULL DEFAULT false,
    ADD COLUMN standing_brief_revision bigint NOT NULL DEFAULT 1;

-- Bounded lookup of explicitly designated versions; authority is checked at read.
CREATE INDEX memory_durable_current ON memory_item_versions(binding_id, id)
    WHERE is_latest AND payload ? 'durable_instruction';

-- Content-free duplicate suppression, scoped to the authenticated principal.
CREATE TABLE memory_standing_sessions (
    binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
    actor_id uuid NOT NULL,
    session_id uuid NOT NULL,
    digest text NOT NULL,
    touched_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (binding_id, actor_id, session_id)
);

CREATE INDEX memory_durable_owner_receipt ON memory_item_receipts(binding_id, result_id)
    WHERE operation = 'owner_edit';
