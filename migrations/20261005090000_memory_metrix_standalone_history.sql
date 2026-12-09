-- Standalone definitions retain unclassified resolver/history references.
-- Preserve privately without authority; owner erasure conservatively scrubs them.
CREATE TABLE memory_metrix_standalone_history_imports (
 binding_id uuid PRIMARY KEY REFERENCES memory_item_store_state(binding_id),
 manifest jsonb NOT NULL, completed boolean NOT NULL DEFAULT false
);
CREATE TABLE memory_metrix_standalone_history (
 binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id), tenant_id uuid NOT NULL,
 native_id uuid NOT NULL, source_id text NOT NULL, relation text NOT NULL
  CHECK(relation = 'memory_pointers'),
 payload jsonb, sha256 text, projection_sha256 text,
 PRIMARY KEY(binding_id,native_id), UNIQUE(binding_id,source_id),
 CHECK((payload IS NULL)=(sha256 IS NULL) AND (payload IS NULL)=(projection_sha256 IS NULL))
);
CREATE INDEX memory_metrix_standalone_history_tenant ON memory_metrix_standalone_history(tenant_id);
CREATE FUNCTION memory_metrix_standalone_history_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.payload IS NOT NULL THEN
  IF (NEW.payload->>'native_id',NEW.payload->>'source_id',NEW.payload->>'relation')
      IS DISTINCT FROM (NEW.native_id::text,NEW.source_id,NEW.relation)
    OR NEW.payload->'execution_authorized' IS DISTINCT FROM 'false'::jsonb
    OR NEW.payload->'original'->'memory_item_id' IS DISTINCT FROM 'null'::jsonb
    OR NEW.payload->'original'->'memory_candidate_id' IS DISTINCT FROM 'null'::jsonb
    OR NEW.payload->'original'->>'status' IS DISTINCT FROM 'expired'
    OR NEW.payload->'original'->'metadata_json'->'legacy_orphan' IS DISTINCT FROM 'true'::jsonb
    OR NOT EXISTS(SELECT 1 FROM memory_facade_bindings b JOIN memory_facade_accounts a ON a.id=b.account_id
      WHERE b.id=NEW.binding_id AND a.id=NEW.tenant_id AND b.scope_type=NEW.payload->'original'->>'scope_type'
       AND b.upstream_project_id=NEW.payload->'original'->>'scope_id' AND NEW.payload->'original'->>'owner_id'=a.upstream_owner_id)
    OR EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=NEW.tenant_id) THEN
   RAISE EXCEPTION 'legacy standalone history scope or erasure differs' USING ERRCODE='23514';
  END IF;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_metrix_standalone_history_guard BEFORE INSERT OR UPDATE ON memory_metrix_standalone_history
 FOR EACH ROW EXECUTE FUNCTION memory_metrix_standalone_history_guard();
CREATE FUNCTION memory_metrix_standalone_history_erased() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1
 WHERE binding_id<>NEW.binding_id AND binding_id IN(
  SELECT binding_id FROM memory_metrix_standalone_history WHERE tenant_id=NEW.tenant_id AND payload IS NOT NULL);
 UPDATE memory_metrix_standalone_history_imports SET manifest='{"invalidated":true}'::jsonb,completed=false
 WHERE binding_id IN(SELECT id FROM memory_facade_bindings WHERE account_id=NEW.tenant_id);
 UPDATE memory_metrix_standalone_history SET payload=NULL,sha256=NULL,projection_sha256=NULL WHERE tenant_id=NEW.tenant_id;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_metrix_standalone_history_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_metrix_standalone_history_erased();
