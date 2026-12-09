-- Shared by dispatch and alarms: a promotion alone does not imply an audit.
SELECT v.id, v.created_at
FROM memory_item_versions v
WHERE v.binding_id=$1 AND v.is_latest AND v.status='active'
  AND v.payload IS NOT NULL AND v.payload->>'originating_candidate_id' IS NOT NULL
  AND v.payload->>'trust_tier'='derived_trusted'
  AND coalesce(v.payload->>'pinned','false')<>'true'
  AND coalesce(v.payload->>'read_only','false')<>'true'
  AND NOT (v.payload->>'created_by_actor_type'='user' AND v.payload->>'source_authority'='owner')
  AND (v.payload->'applicability'->>'kind'='project'
       OR v.payload#>>'{metadata,automatic_decision,confidence}'='midband')
  AND v.sensitivity=ANY($2)
  AND EXISTS(SELECT 1 FROM memory_item_sources s
             WHERE s.tenant_id=v.tenant_id AND s.item_id=v.id AND s.payload IS NOT NULL)
ORDER BY coalesce(v.payload#>>'{metadata,automatic_decision,confidence}','')='midband' DESC,
  (SELECT max(x.created_at) FROM memory_promotion_audits x
   WHERE x.binding_id=$1 AND x.report IS NOT NULL AND v.id=ANY(x.item_ids)) ASC NULLS FIRST,
  v.created_at DESC,v.id
LIMIT 10
