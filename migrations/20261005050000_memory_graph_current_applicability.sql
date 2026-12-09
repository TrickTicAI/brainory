-- Recheck current applicability after owner curation; preserve historical graph evidence.
CREATE OR REPLACE FUNCTION memory_graph_visible_evidence(b uuid, p_sensitivities text[], p_workspace uuid, p_observation uuid)
RETURNS TABLE(id uuid, current_item_id text, candidate_id text, record jsonb) LANGUAGE sql STABLE AS $$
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
