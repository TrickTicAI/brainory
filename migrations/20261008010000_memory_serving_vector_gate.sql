-- EX-04: real (non-fixture) bindings that an operator enabled (restore_ready)
-- may store retrieval vectors. Binding enablement, not the fixture label, gates
-- serving; every other source, policy and erasure condition is unchanged.
CREATE OR REPLACE FUNCTION memory_embedding_vector_gate() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF (NEW.model_space->>'revision' LIKE '%.api-contract.v1' OR EXISTS(SELECT 1 FROM memory_embedding_spaces e WHERE e.model_space=NEW.model_space)) AND NOT EXISTS(
 SELECT 1 FROM memory_embedding_vector_lineage l
 JOIN memory_embedding_spaces e ON e.id=l.space_id AND e.binding_id=l.binding_id AND e.state<>'retired'
 JOIN memory_item_store_state s ON s.binding_id=l.binding_id
 JOIN memory_item_versions v ON v.tenant_id=l.tenant_id AND v.id=l.item_id
 WHERE l.tenant_id=NEW.tenant_id AND l.item_id=NEW.item_id AND l.model_space=NEW.model_space
 AND e.model_space=NEW.model_space AND l.item_revision=NEW.item_revision AND v.revision=NEW.item_revision
 AND v.binding_id=l.binding_id AND v.lineage_id=l.lineage AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL
 AND v.payload->>'review_status'='approved' AND v.payload->>'trust_tier'<>'derived_untrusted'
 AND v.payload->>'deleted_at' IS NULL AND v.payload->>'status'='active'
 AND (v.payload->>'instruction_risk'<>'high' OR v.payload->>'verified_at' IS NOT NULL)
 AND v.payload->'applicability'->>'kind'<>'quarantine'
 AND (v.payload->>'valid_from')::timestamptz<=clock_timestamp()
 AND (v.payload->>'valid_until' IS NULL OR (v.payload->>'valid_until')::timestamptz>clock_timestamp())
 AND (v.payload->>'expires_at' IS NULL OR (v.payload->>'expires_at')::timestamptz>clock_timestamp())
 AND l.applicability=v.payload->'applicability' AND s.restore_ready
 AND (l.policy_epochs,l.permission_revision,l.deletion_watermark)=(s.policy_epochs,s.permission_revision,s.deletion_watermark)
 AND cardinality(l.incarnations)>0
 AND l.incarnations=(SELECT array_agg(src.incarnation_id ORDER BY src.incarnation_id) FROM memory_item_sources src WHERE src.tenant_id=l.tenant_id AND src.item_id=l.item_id)
 AND NOT EXISTS(SELECT 1 FROM unnest(l.incarnations) i WHERE NOT EXISTS(
   SELECT 1 FROM memory_item_sources src WHERE src.tenant_id=l.tenant_id AND src.item_id=l.item_id
   AND src.incarnation_id=i AND src.payload IS NOT NULL AND src.payload->>'deleted_at' IS NULL
   AND coalesce(src.payload->>'revoked','false')<>'true' AND coalesce(src.payload->'metadata'->>'revoked','false')<>'true'))
 AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=l.tenant_id
   AND (f.lineage_id=l.lineage OR f.source_incarnation=ANY(l.incarnations)))
 ) THEN RAISE EXCEPTION 'embedding source or policy unavailable' USING ERRCODE='23514'; END IF;
 RETURN NEW;
END $$;
