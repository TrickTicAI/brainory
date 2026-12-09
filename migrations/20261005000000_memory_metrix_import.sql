-- EX-03 inactive native migration receipts. No credentials or activation.
CREATE TABLE memory_metrix_imports (
 binding_id uuid PRIMARY KEY REFERENCES memory_item_store_state(binding_id),
 snapshot_id uuid NOT NULL,
 manifest jsonb NOT NULL,
 completed boolean NOT NULL DEFAULT false,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE TABLE memory_metrix_import_groups (
 binding_id uuid NOT NULL REFERENCES memory_metrix_imports(binding_id),
 lineage_id uuid NOT NULL,
 sha256 text NOT NULL CHECK(sha256 ~ '^[0-9a-f]{64}$'),
 versions bigint NOT NULL CHECK(versions>0),
 PRIMARY KEY(binding_id,lineage_id)
);

-- Exact artifact hashes are useful during transfer, but are content-derived.
-- Erasure invalidates the entire pinned plan and scrubs its hashes atomically;
-- only opaque lineage identities/counts remain. Old artifacts cannot resume it.
CREATE FUNCTION memory_metrix_import_erased() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_metrix_imports SET manifest='{"invalidated":true}'::jsonb,completed=false
 WHERE binding_id=NEW.binding_id;
 UPDATE memory_metrix_import_groups SET sha256=repeat('0',64)
 WHERE binding_id=NEW.binding_id;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_metrix_import_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_metrix_import_erased();
