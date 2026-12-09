-- Original graph metadata is owner-exportable history, not automatically
-- serving evidence. Current graph materializations have their own authority.
CREATE TABLE memory_metrix_graph_imports (
 binding_id uuid PRIMARY KEY REFERENCES memory_item_store_state(binding_id),
 manifest jsonb NOT NULL, completed boolean NOT NULL DEFAULT false
);
CREATE TABLE memory_metrix_graph_history (
 binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 tenant_id uuid NOT NULL, native_id uuid NOT NULL,
 relation text NOT NULL CHECK(relation IN ('memory_entities','memory_entity_aliases','memory_graph_retrieval_failures','memory_graph_edges')),
 source_id text NOT NULL, sha256 text, projection_sha256 text, payload jsonb,
 lineages uuid[] NOT NULL, incarnations uuid[] NOT NULL, sensitivities text[] NOT NULL,
 PRIMARY KEY(binding_id,native_id), UNIQUE(binding_id,relation,source_id),
 CHECK((payload IS NULL)=(sha256 IS NULL) AND (payload IS NULL)=(projection_sha256 IS NULL))
);
CREATE INDEX memory_metrix_graph_history_lineages ON memory_metrix_graph_history USING gin(lineages);
CREATE INDEX memory_metrix_graph_history_incarnations ON memory_metrix_graph_history USING gin(incarnations);
CREATE FUNCTION memory_metrix_graph_history_erased() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_metrix_graph_imports SET manifest='{"invalidated":true}'::jsonb,completed=false
 WHERE binding_id=NEW.binding_id OR binding_id IN(SELECT DISTINCT binding_id FROM memory_metrix_graph_history
   WHERE tenant_id=NEW.tenant_id AND (NEW.lineage_id=ANY(lineages) OR NEW.source_incarnation=ANY(incarnations)));
 UPDATE memory_metrix_graph_history SET payload=NULL,sha256=NULL,projection_sha256=NULL
 WHERE tenant_id=NEW.tenant_id AND (NEW.lineage_id=ANY(lineages) OR NEW.source_incarnation=ANY(incarnations));
 RETURN NEW;
END $$;
CREATE TRIGGER memory_metrix_graph_history_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_metrix_graph_history_erased();
CREATE FUNCTION memory_metrix_graph_history_no_resurrection() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE expected_lineages uuid[]; expected_incarnations uuid[]; expected_sensitivities text[];
BEGIN
 IF NEW.payload IS NOT NULL THEN
  SELECT ARRAY(SELECT DISTINCT x::uuid FROM jsonb_array_elements(NEW.payload->'dependencies') d,
    jsonb_array_elements_text(d->'lineages') x ORDER BY x::uuid) INTO expected_lineages;
  SELECT ARRAY(SELECT DISTINCT x::uuid FROM jsonb_array_elements(NEW.payload->'dependencies') d,
    jsonb_array_elements_text(d->'incarnations') x ORDER BY x::uuid) INTO expected_incarnations;
  SELECT ARRAY(SELECT DISTINCT d->>'sensitivity' FROM jsonb_array_elements(NEW.payload->'dependencies') d
    ORDER BY d->>'sensitivity') INTO expected_sensitivities;
  IF cardinality(expected_sensitivities)=0 THEN expected_sensitivities=ARRAY['sensitive']; END IF;
  IF (NEW.payload->>'native_id',NEW.payload->>'relation',NEW.payload->>'source_id')
      IS DISTINCT FROM (NEW.native_id::text,NEW.relation,NEW.source_id)
    OR NEW.lineages IS DISTINCT FROM expected_lineages
    OR NEW.incarnations IS DISTINCT FROM expected_incarnations
    OR NEW.sensitivities IS DISTINCT FROM expected_sensitivities
    OR NOT EXISTS(SELECT 1 FROM memory_facade_bindings WHERE id=NEW.binding_id AND account_id=NEW.tenant_id) THEN
   RAISE EXCEPTION 'graph history dependency metadata differs' USING ERRCODE='23514';
  END IF;
 END IF;
 IF NEW.payload IS NOT NULL AND EXISTS(SELECT 1 FROM memory_item_erasure_fences f
   WHERE f.tenant_id=NEW.tenant_id AND (f.lineage_id=ANY(NEW.lineages) OR f.source_incarnation=ANY(NEW.incarnations))) THEN
  RAISE EXCEPTION 'graph history source erased' USING ERRCODE='23514';
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_metrix_graph_history_no_resurrection BEFORE INSERT OR UPDATE ON memory_metrix_graph_history
 FOR EACH ROW EXECUTE FUNCTION memory_metrix_graph_history_no_resurrection();
