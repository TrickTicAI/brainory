-- Owner-controlled, host-scoped composition; existing serving remains disabled.
ALTER TABLE memory_item_store_state
    ADD COLUMN recall_composition_policy jsonb;
