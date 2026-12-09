-- EX-98: admitted graph extraction and retained, content-free index diagnostics.
ALTER TABLE memory_learning_queue DROP CONSTRAINT memory_learning_queue_kind_check;
ALTER TABLE memory_learning_queue ADD CONSTRAINT memory_learning_queue_kind_check
 CHECK (kind IN ('memory.consolidate','memory.agent_write_judge','memory.entities'));
ALTER TABLE memory_embedding_pending ADD COLUMN last_failure_reason text;
ALTER TABLE memory_embedding_pending ADD COLUMN last_failure_at timestamptz;
ALTER TABLE memory_embedding_pending ADD COLUMN failure_count bigint NOT NULL DEFAULT 0;

ALTER TABLE memory_embedding_pending ADD COLUMN indexed_at timestamptz;

-- Historical extraction stays exportable. Changed text invalidates its derived
-- graph; unchanged text may survive reviewed applicability changes.
CREATE OR REPLACE FUNCTION memory_graph_visible_evidence(b uuid, p_sensitivities text[], p_workspace uuid, p_observation uuid)
RETURNS TABLE(id uuid,current_item_id text,candidate_id text,record jsonb) LANGUAGE sql STABLE AS $$
 WITH visible AS MATERIALIZED (
  SELECT * FROM memory_graph_visible_source_evidence(b,p_sensitivities,p_workspace,p_observation)
 )
 SELECT v.* FROM visible v JOIN memory_graph_evidence e ON e.id=v.id
 WHERE (e.migration_origin IS NULL AND (e.family<>'items' OR EXISTS(SELECT 1 FROM memory_item_versions original WHERE original.binding_id=e.binding_id AND original.id=e.source_id AND original.revision=e.revision AND original.payload->'title'=v.record->'title' AND original.payload->'summary'=v.record->'summary' AND original.payload->'content'=v.record->'content'))) OR (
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
