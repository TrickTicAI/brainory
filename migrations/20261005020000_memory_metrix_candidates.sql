-- Preserve source soft-deleted candidates as terminal retained history. This is
-- distinct from erasure, which nulls their payload and evidence through D1/D2.
ALTER TABLE memory_write_candidates DROP CONSTRAINT memory_write_candidates_status_check;
ALTER TABLE memory_write_candidates ADD CONSTRAINT memory_write_candidates_status_check
 CHECK(status IN ('pending','deferred','promoted','merged','rejected','deleted','erased'));
CREATE TABLE memory_metrix_candidate_imports (
 binding_id uuid PRIMARY KEY REFERENCES memory_metrix_imports(binding_id),
 manifest jsonb NOT NULL, completed boolean NOT NULL DEFAULT false
);
CREATE TABLE memory_metrix_candidate_groups (
 binding_id uuid NOT NULL REFERENCES memory_metrix_candidate_imports(binding_id),
 candidate_id text NOT NULL, lineage_id uuid NOT NULL, reviews bigint NOT NULL CHECK(reviews>=0),
 sha256 text NOT NULL CHECK(sha256 ~ '^[0-9a-f]{64}$'),
 normalized_sha256 text NOT NULL CHECK(normalized_sha256 ~ '^[0-9a-f]{64}$'),
 PRIMARY KEY(binding_id,candidate_id), UNIQUE(binding_id,lineage_id)
);
CREATE FUNCTION memory_metrix_candidates_erased() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_metrix_candidate_imports SET manifest='{"invalidated":true}'::jsonb,completed=false
 WHERE binding_id=NEW.binding_id;
 UPDATE memory_metrix_candidate_groups SET sha256=repeat('0',64),normalized_sha256=repeat('0',64)
 WHERE binding_id=NEW.binding_id;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_metrix_candidates_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_metrix_candidates_erased();
