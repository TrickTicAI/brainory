-- EX-86: select graph evidence before visibility work, while including every
-- imported support dependency. Four-argument callers retain whole-graph behavior;
-- recall supplies selected item ids. Policy predicates have one implementation.
-- No data is rewritten and no authority is widened.
CREATE FUNCTION memory_graph_visible_source_evidence(b uuid, p_sensitivities text[], p_workspace uuid, p_observation uuid, p_evidence_ids uuid[])
RETURNS TABLE(id uuid,current_item_id text,candidate_id text,record jsonb) LANGUAGE sql STABLE AS $$
 SELECT e.id, CASE WHEN e.family='items' THEN v.id ELSE c.result_id END,
 CASE WHEN e.family='candidates' THEN c.id ELSE NULL END,
 CASE WHEN e.family='items' THEN v.payload ELSE c.payload->'proposal'->'record' END
 FROM memory_graph_evidence e
 JOIN memory_facade_bindings binding ON binding.id=e.binding_id AND binding.account_id=e.tenant_id
 LEFT JOIN memory_item_versions v ON e.family='items' AND v.binding_id=e.binding_id AND v.tenant_id=e.tenant_id AND v.lineage_id=e.lineage AND v.is_latest
 LEFT JOIN memory_write_candidates c ON e.family='candidates' AND c.binding_id=e.binding_id AND c.id=e.source_id
 LEFT JOIN memory_write_admissions a ON a.id=c.admission_id
 CROSS JOIN LATERAL (SELECT CASE WHEN e.family='items' THEN v.payload ELSE c.payload->'proposal'->'record' END AS payload) current_record
 WHERE e.binding_id=b AND e.sensitivity=ANY(p_sensitivities)
 AND (p_evidence_ids IS NULL OR e.id=ANY(p_evidence_ids))
 -- Extraction-time evidence never overrides the current source's scope or
 -- applicability. This predicate precedes names, counts and traversal.
 AND current_record.payload->>'scope_type'=binding.scope_type
 AND current_record.payload->>'scope_id'=binding.upstream_project_id
 AND CASE current_record.payload->'applicability'->>'kind'
  WHEN 'owner_preference' THEN true
  WHEN 'project' THEN current_record.payload->'applicability'->>'repository_id'=binding.repository_id::text
  WHEN 'workspace' THEN
   current_record.payload->'applicability'->'observation'->>'repository_id'=binding.repository_id::text
   AND current_record.payload->'applicability'->'observation'->>'workspace_id'=p_workspace::text
   AND current_record.payload->'applicability'->'observation'->>'id'=p_observation::text
  WHEN 'business_context' THEN binding.scope_type='business_context'
   AND current_record.payload->'applicability'->'scope'->>'context_id'=binding.business_context_id::text
  ELSE false
 END
 AND (e.applicability_key=b OR (e.applicability_key=p_workspace AND e.observation_id=p_observation))
 AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=e.tenant_id AND (f.lineage_id=ANY(e.lineages) OR f.source_incarnation=ANY(e.incarnations)))
 AND ((e.family='items' AND v.payload IS NOT NULL AND v.sensitivity=ANY(p_sensitivities) AND v.status='active'
  AND v.payload->>'deleted_at' IS NULL AND (v.payload->>'valid_from')::timestamptz<=now()
  AND (v.payload->>'valid_until' IS NULL OR (v.payload->>'valid_until')::timestamptz>now())
  AND (v.payload->>'expires_at' IS NULL OR (v.payload->>'expires_at')::timestamptz>now())
  AND EXISTS(SELECT 1 FROM memory_item_sources s WHERE s.tenant_id=e.tenant_id AND s.item_id=e.source_id AND s.incarnation_id=e.incarnation AND s.payload IS NOT NULL AND coalesce(s.payload->>'revoked','false')<>'true' AND coalesce(s.payload->'metadata'->>'revoked','false')<>'true' AND s.payload->>'deleted_at' IS NULL))
 OR (e.family='candidates' AND c.payload IS NOT NULL AND c.sensitivity=ANY(p_sensitivities)
  AND (c.admission_id IS NULL OR (a.fence=(SELECT jsonb_build_object('policy_epochs',policy_epochs,'permission_revision',permission_revision,'deletion_watermark',deletion_watermark,'paused',paused,'mode',mode) FROM memory_item_store_state WHERE binding_id=b) AND a.revoked_at IS NULL AND NOT a.excluded AND a.expires_at>now()))));
$$;

CREATE OR REPLACE FUNCTION memory_graph_visible_source_evidence(b uuid, p_sensitivities text[], p_workspace uuid, p_observation uuid)
RETURNS TABLE(id uuid,current_item_id text,candidate_id text,record jsonb) LANGUAGE sql STABLE AS $$
 SELECT * FROM memory_graph_visible_source_evidence(b,p_sensitivities,p_workspace,p_observation,NULL::uuid[]);
$$;

CREATE FUNCTION memory_graph_visible_evidence(b uuid, p_sensitivities text[], p_workspace uuid, p_observation uuid, p_item_ids text[])
RETURNS TABLE(id uuid,current_item_id text,candidate_id text,record jsonb) LANGUAGE sql STABLE AS $$
 WITH targets AS MATERIALIZED (
  SELECT e.id,e.required_evidence FROM memory_graph_evidence e
  JOIN memory_item_versions v ON v.binding_id=e.binding_id AND v.tenant_id=e.tenant_id
   AND v.lineage_id=e.lineage AND v.is_latest
  WHERE p_item_ids IS NOT NULL AND e.binding_id=b AND e.family='items' AND v.id=ANY(p_item_ids)
 ), visible AS MATERIALIZED (
  SELECT * FROM memory_graph_visible_source_evidence(b,p_sensitivities,p_workspace,p_observation,
   CASE WHEN p_item_ids IS NULL THEN NULL::uuid[] ELSE ARRAY(
    SELECT id FROM targets UNION SELECT unnest(required_evidence) FROM targets
   ) END)
 )
 SELECT v.* FROM visible v JOIN memory_graph_evidence e ON e.id=v.id
 WHERE (p_item_ids IS NULL OR v.id IN (SELECT id FROM targets))
 AND ((e.migration_origin IS NULL AND (e.family<>'items' OR EXISTS(SELECT 1 FROM memory_item_versions original WHERE original.binding_id=e.binding_id AND original.id=e.source_id AND original.revision=e.revision AND original.payload->'title'=v.record->'title' AND original.payload->'summary'=v.record->'summary' AND original.payload->'content'=v.record->'content'))) OR (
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
 ));
$$;

CREATE OR REPLACE FUNCTION memory_graph_visible_evidence(b uuid, p_sensitivities text[], p_workspace uuid, p_observation uuid)
RETURNS TABLE(id uuid,current_item_id text,candidate_id text,record jsonb) LANGUAGE sql STABLE AS $$
 SELECT * FROM memory_graph_visible_evidence(b,p_sensitivities,p_workspace,p_observation,NULL::text[]);
$$;

REVOKE EXECUTE ON FUNCTION memory_graph_visible_source_evidence(uuid,text[],uuid,uuid,uuid[]),
 memory_graph_visible_evidence(uuid,text[],uuid,uuid,text[]) FROM PUBLIC;
DO $$ BEGIN
 IF EXISTS(SELECT FROM pg_roles WHERE rolname='rs_runtime') THEN
  GRANT EXECUTE ON FUNCTION memory_graph_visible_source_evidence(uuid,text[],uuid,uuid,uuid[]),
   memory_graph_visible_evidence(uuid,text[],uuid,uuid,text[]) TO rs_runtime;
 END IF;
END $$;
