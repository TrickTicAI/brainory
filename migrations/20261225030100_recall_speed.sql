-- EX-295: a recall asks which memories were saved after its search, without
-- reading the project. The number is the project's snapshot number at the save.
-- Rows from before this migration keep NULL: every later search has seen them.
ALTER TABLE memory_item_versions ADD COLUMN saved_at_snapshot bigint;
CREATE INDEX memory_item_saved_at ON memory_item_versions(binding_id,saved_at_snapshot)
    WHERE saved_at_snapshot IS NOT NULL;

-- A trigger, so that the previous release fills the column too. A recall reads
-- the number under a shared lock of this row; a save holds the row exclusively
-- until it commits. So a save that a search missed has a number at least as high
-- as the search's. Ordinary writers hold the lock already.
CREATE FUNCTION memory_item_saved_at() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    SELECT s.snapshot_revision INTO NEW.saved_at_snapshot FROM memory_item_store_state s
     WHERE s.binding_id=NEW.binding_id FOR NO KEY UPDATE;
    RETURN NEW;
END $$;
CREATE TRIGGER memory_item_saved_at BEFORE INSERT ON memory_item_versions
    FOR EACH ROW EXECUTE FUNCTION memory_item_saved_at();
