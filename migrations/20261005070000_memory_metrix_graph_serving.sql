-- Keep imported graph support separate from later native extraction. All
-- required sources must remain visible; migration never establishes authority.
ALTER TABLE memory_graph_evidence ADD COLUMN migration_origin uuid;
ALTER TABLE memory_graph_evidence ADD COLUMN migration_sensitivities text[] NOT NULL DEFAULT '{}';
ALTER TABLE memory_graph_evidence ADD COLUMN required_evidence uuid[] NOT NULL DEFAULT '{}';
ALTER TABLE memory_graph_evidence ADD CONSTRAINT memory_graph_required_bound CHECK(cardinality(required_evidence)<=1000);
DO $$ DECLARE c text; BEGIN
 SELECT conname INTO STRICT c FROM pg_constraint
 WHERE conrelid='memory_graph_evidence'::regclass AND contype='u';
 EXECUTE format('ALTER TABLE memory_graph_evidence DROP CONSTRAINT %I',c);
END $$;
CREATE UNIQUE INDEX memory_graph_native_evidence_identity
 ON memory_graph_evidence(binding_id,family,source_id,revision,incarnation)
 WHERE migration_origin IS NULL;
CREATE UNIQUE INDEX memory_graph_imported_evidence_identity
 ON memory_graph_evidence(binding_id,migration_origin,family,source_id,revision,incarnation)
 WHERE migration_origin IS NOT NULL;
ALTER FUNCTION memory_graph_visible_evidence(uuid,text[],uuid,uuid)
 RENAME TO memory_graph_visible_source_evidence;
CREATE FUNCTION memory_graph_visible_evidence(b uuid, p_sensitivities text[], p_workspace uuid, p_observation uuid)
RETURNS TABLE(id uuid,current_item_id text,candidate_id text,record jsonb) LANGUAGE sql STABLE AS $$
 WITH visible AS MATERIALIZED (
  SELECT * FROM memory_graph_visible_source_evidence(b,p_sensitivities,p_workspace,p_observation)
 )
 SELECT v.* FROM visible v JOIN memory_graph_evidence e ON e.id=v.id
 WHERE e.migration_origin IS NULL OR (
  e.migration_sensitivities<@p_sensitivities
  AND EXISTS(SELECT 1 FROM memory_metrix_graph_history h
   WHERE h.binding_id=b AND h.tenant_id=e.tenant_id AND h.native_id=e.migration_origin
    AND h.payload IS NOT NULL AND h.sensitivities<@p_sensitivities)
  AND NOT EXISTS(SELECT 1 FROM unnest(e.required_evidence) required(id)
   WHERE NOT EXISTS(SELECT 1 FROM visible support JOIN memory_graph_evidence se ON se.id=support.id
    WHERE support.id=required.id AND se.binding_id=b AND se.migration_origin=e.migration_origin
     AND se.migration_sensitivities<@p_sensitivities
     AND (se.family<>'candidates' OR (
      support.record->>'status'='active' AND support.record->>'deleted_at' IS NULL
      AND (support.record->>'valid_from')::timestamptz<=now()
      AND (support.record->>'valid_until' IS NULL OR (support.record->>'valid_until')::timestamptz>now())
      AND (support.record->>'expires_at' IS NULL OR (support.record->>'expires_at')::timestamptz>now())
      AND EXISTS(SELECT 1 FROM memory_write_candidates c WHERE c.binding_id=b AND c.id=se.source_id
       AND c.status IN ('pending','deferred','promoted','merged')
       AND c.payload->'proposal'->'record'->'metrix_candidate'->>'archived_at' IS NULL)
     ))))
 );
$$;
REVOKE EXECUTE ON FUNCTION memory_graph_visible_evidence(uuid,text[],uuid,uuid) FROM PUBLIC;
DO $$ BEGIN
 IF EXISTS(SELECT FROM pg_roles WHERE rolname='rs_runtime') THEN
  GRANT EXECUTE ON FUNCTION memory_graph_visible_evidence(uuid,text[],uuid,uuid) TO rs_runtime;
 END IF;
END $$;
