-- EX-224. Each project opts into the rulebook independently.
ALTER TABLE memory_item_store_state
    ADD COLUMN project_rulebook_enabled boolean NOT NULL DEFAULT false;
