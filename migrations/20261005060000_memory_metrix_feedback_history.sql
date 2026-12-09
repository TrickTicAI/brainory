-- Historical labels do not forge current authenticated recall/learning receipts.
CREATE TABLE memory_metrix_feedback_imports (
 binding_id uuid PRIMARY KEY REFERENCES memory_item_store_state(binding_id),
 manifest jsonb NOT NULL, completed boolean NOT NULL DEFAULT false
);
CREATE TABLE memory_metrix_feedback_history (
 binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id), tenant_id uuid NOT NULL,
 native_id uuid NOT NULL, source_id text NOT NULL, item_id text NOT NULL,
 payload jsonb, sha256 text, projection_sha256 text,
 lineages uuid[] NOT NULL, incarnations uuid[] NOT NULL, sensitivity text NOT NULL,
 PRIMARY KEY(binding_id,native_id), UNIQUE(binding_id,source_id),
 CHECK((payload IS NULL)=(sha256 IS NULL) AND (payload IS NULL)=(projection_sha256 IS NULL))
);
CREATE INDEX memory_metrix_feedback_lineages ON memory_metrix_feedback_history USING gin(lineages);
CREATE INDEX memory_metrix_feedback_incarnations ON memory_metrix_feedback_history USING gin(incarnations);
CREATE FUNCTION memory_metrix_feedback_no_resurrection() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.payload IS NOT NULL THEN
  IF (NEW.payload->>'native_id',NEW.payload->>'source_id',NEW.payload->>'item_id',NEW.payload->>'sensitivity')
      IS DISTINCT FROM (NEW.native_id::text,NEW.source_id,NEW.item_id,NEW.sensitivity)
    OR NEW.payload->'learning_eligible' IS DISTINCT FROM 'false'::jsonb
    OR to_jsonb(NEW.lineages) IS DISTINCT FROM NEW.payload->'lineages'
    OR to_jsonb(NEW.incarnations) IS DISTINCT FROM NEW.payload->'incarnations'
    OR NOT EXISTS(SELECT 1 FROM memory_facade_bindings WHERE id=NEW.binding_id AND account_id=NEW.tenant_id) THEN
   RAISE EXCEPTION 'legacy feedback metadata differs' USING ERRCODE='23514';
  END IF;
  IF EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=NEW.tenant_id
    AND (f.lineage_id=ANY(NEW.lineages) OR f.source_incarnation=ANY(NEW.incarnations))) THEN
   RAISE EXCEPTION 'legacy feedback source erased' USING ERRCODE='23514';
  END IF;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_metrix_feedback_no_resurrection BEFORE INSERT OR UPDATE ON memory_metrix_feedback_history
 FOR EACH ROW EXECUTE FUNCTION memory_metrix_feedback_no_resurrection();
CREATE FUNCTION memory_metrix_feedback_erased() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_metrix_feedback_imports SET manifest='{"invalidated":true}'::jsonb,completed=false
 WHERE binding_id=NEW.binding_id OR binding_id IN(SELECT binding_id FROM memory_metrix_feedback_history
  WHERE tenant_id=NEW.tenant_id AND (NEW.lineage_id=ANY(lineages) OR NEW.source_incarnation=ANY(incarnations)));
 UPDATE memory_metrix_feedback_history SET payload=NULL,sha256=NULL,projection_sha256=NULL
 WHERE tenant_id=NEW.tenant_id AND (NEW.lineage_id=ANY(lineages) OR NEW.source_incarnation=ANY(incarnations));
 RETURN NEW;
END $$;
CREATE TRIGGER memory_metrix_feedback_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_metrix_feedback_erased();
