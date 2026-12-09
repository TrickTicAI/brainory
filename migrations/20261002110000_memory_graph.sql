-- Empty owned graph leaf. No authority or worker activation.
CREATE TABLE memory_graph_entities (
 id uuid PRIMARY KEY, binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 applicability_key uuid NOT NULL, kind text NOT NULL, canonical_name text NOT NULL,
 normalized_name text NOT NULL, revision bigint NOT NULL DEFAULT 1,
 merged_into uuid REFERENCES memory_graph_entities(id), updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX memory_graph_entity_identity ON memory_graph_entities(binding_id,applicability_key,kind,normalized_name) WHERE merged_into IS NULL;
CREATE TABLE memory_graph_evidence (
 id uuid PRIMARY KEY, binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 tenant_id uuid NOT NULL, family text NOT NULL CHECK(family IN ('items','candidates')),
 source_id text NOT NULL, revision bigint NOT NULL, lineage uuid NOT NULL, incarnation uuid NOT NULL,
 sensitivity text NOT NULL, applicability_key uuid NOT NULL, observation_id uuid,
 job_id uuid REFERENCES memory_jobs(id), lineages uuid[] NOT NULL, incarnations uuid[] NOT NULL, original_entity_id text,
 UNIQUE(binding_id,family,source_id,revision,incarnation)
);
CREATE INDEX memory_graph_evidence_source ON memory_graph_evidence(tenant_id,lineage,incarnation);
CREATE TABLE memory_graph_memberships (
 entity_id uuid NOT NULL REFERENCES memory_graph_entities(id) ON DELETE CASCADE,
 evidence_id uuid NOT NULL REFERENCES memory_graph_evidence(id) ON DELETE CASCADE,
 names jsonb NOT NULL CHECK(jsonb_array_length(names)<=50 AND octet_length(names::text)<=16384), PRIMARY KEY(entity_id,evidence_id)
);
CREATE TABLE memory_graph_relations (
 id uuid PRIMARY KEY, source_entity_id uuid NOT NULL REFERENCES memory_graph_entities(id),
 target_entity_id uuid NOT NULL REFERENCES memory_graph_entities(id),
 evidence_id uuid NOT NULL REFERENCES memory_graph_evidence(id) ON DELETE CASCADE,
 relation_kind text NOT NULL CHECK(relation_kind IN ('depends_on','rejected_for','supersedes','blocks','caused_by','relates_to')),
 confidence text NOT NULL, valid_from timestamptz NOT NULL, valid_until timestamptz,
 provenance jsonb NOT NULL CHECK(octet_length(provenance::text)<=65536),
 CHECK(source_entity_id<>target_entity_id),
 UNIQUE(source_entity_id,target_entity_id,evidence_id,relation_kind)
);
CREATE INDEX memory_graph_relations_source ON memory_graph_relations(source_entity_id,id);
CREATE INDEX memory_graph_relations_target ON memory_graph_relations(target_entity_id,id);
CREATE TABLE memory_graph_relation_history (
 id uuid PRIMARY KEY, edge_id uuid NOT NULL,
 evidence_id uuid NOT NULL REFERENCES memory_graph_evidence(id) ON DELETE CASCADE,
 payload jsonb NOT NULL CHECK(octet_length(payload::text)<=65536),
 recorded_at timestamptz NOT NULL DEFAULT now(), reason text NOT NULL
);
CREATE INDEX memory_graph_relation_history_evidence ON memory_graph_relation_history(evidence_id,id);
CREATE TABLE memory_graph_previews (
 id uuid PRIMARY KEY, binding_id uuid NOT NULL, actor_id uuid NOT NULL,
 snapshot bigint NOT NULL, source_id uuid NOT NULL, target_id uuid NOT NULL,
 source_revision bigint NOT NULL, target_revision bigint NOT NULL,
 digest text NOT NULL, expires_at timestamptz NOT NULL
);
-- Durable non-content dependency receipt exists before any extraction egress.
CREATE TABLE memory_graph_enrichment (
 job_id uuid PRIMARY KEY REFERENCES memory_jobs(id), tenant_id uuid NOT NULL,
 binding_id uuid NOT NULL, actor_id uuid NOT NULL, lineages uuid[] NOT NULL,
 incarnations uuid[] NOT NULL, sensitivities text[] NOT NULL, CHECK(cardinality(lineages)<=128 AND cardinality(incarnations)<=128)
);
CREATE FUNCTION memory_graph_provider_dependencies() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE r memory_graph_enrichment%ROWTYPE;
BEGIN
 IF EXISTS(SELECT 1 FROM memory_jobs WHERE id=NEW.job_id AND kind='memory.entities') THEN
  SELECT * INTO r FROM memory_graph_enrichment WHERE job_id=NEW.job_id AND tenant_id=NEW.tenant_id AND binding_id=NEW.binding_id AND actor_id=NEW.actor_id;
  IF NOT FOUND OR EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=NEW.tenant_id AND (f.lineage_id=ANY(r.lineages) OR f.source_incarnation=ANY(r.incarnations))) THEN
   RAISE EXCEPTION 'graph enrichment source fenced' USING ERRCODE='23514';
  END IF;
  NEW.lineages=ARRAY(SELECT DISTINCT unnest(NEW.lineages||r.lineages));
  NEW.incarnations=ARRAY(SELECT DISTINCT unnest(NEW.incarnations||r.incarnations));
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_graph_provider_dependencies BEFORE INSERT ON memory_provider_usage FOR EACH ROW EXECUTE FUNCTION memory_graph_provider_dependencies();
-- Visibility precedes counts, suggestions, traversal, export and hydration.
CREATE FUNCTION memory_graph_visible_evidence(b uuid, p_sensitivities text[], p_workspace uuid, p_observation uuid)
RETURNS TABLE(id uuid, current_item_id text, candidate_id text, record jsonb) LANGUAGE sql STABLE AS $$
 SELECT e.id, CASE WHEN e.family='items' THEN v.id ELSE c.result_id END,
 CASE WHEN e.family='candidates' THEN c.id ELSE NULL END,
 CASE WHEN e.family='items' THEN v.payload ELSE c.payload->'proposal'->'record' END
 FROM memory_graph_evidence e
 LEFT JOIN memory_item_versions v ON e.family='items' AND v.binding_id=e.binding_id AND v.tenant_id=e.tenant_id AND v.lineage_id=e.lineage AND v.is_latest
 LEFT JOIN memory_write_candidates c ON e.family='candidates' AND c.binding_id=e.binding_id AND c.id=e.source_id
 LEFT JOIN memory_write_admissions a ON a.id=c.admission_id
 WHERE e.binding_id=b AND e.sensitivity=ANY(p_sensitivities)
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
CREATE FUNCTION memory_graph_cleanup(b uuid) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
 -- Shared entities keep only names supported by surviving source evidence.
 UPDATE memory_graph_entities g SET canonical_name=m.names->>0, normalized_name=g.id::text, revision=g.revision+1
 FROM (SELECT DISTINCT ON(entity_id) entity_id,names FROM memory_graph_memberships ORDER BY entity_id,evidence_id) m
 WHERE g.binding_id=b AND g.id=m.entity_id AND NOT EXISTS(SELECT 1 FROM memory_graph_memberships x WHERE x.entity_id=g.id AND x.names ? g.canonical_name);
 DELETE FROM memory_graph_previews WHERE binding_id=b;
 -- Orphan identities remain opaque for merge continuity; copied names are scrubbed.
 UPDATE memory_graph_entities g SET canonical_name='', normalized_name=g.id::text, revision=revision+1
 WHERE binding_id=b AND NOT EXISTS(SELECT 1 FROM memory_graph_memberships m WHERE m.entity_id=g.id);
 UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=b;
END $$;
CREATE FUNCTION memory_graph_erased() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE affected uuid[]; current_binding uuid;
BEGIN
 SELECT array_agg(DISTINCT binding_id) INTO affected FROM memory_graph_evidence WHERE tenant_id=NEW.tenant_id AND (NEW.lineage_id=ANY(lineages) OR NEW.source_incarnation=ANY(incarnations));
 UPDATE memory_provider_usage u SET response=NULL,request_mac=NULL FROM memory_graph_evidence e WHERE EXISTS(SELECT 1 FROM memory_job_effects x WHERE x.job_id=e.job_id AND x.effect_id=u.id) AND e.tenant_id=NEW.tenant_id AND (NEW.lineage_id=ANY(e.lineages) OR NEW.source_incarnation=ANY(e.incarnations));
 DELETE FROM memory_graph_evidence WHERE tenant_id=NEW.tenant_id AND (NEW.lineage_id=ANY(lineages) OR NEW.source_incarnation=ANY(incarnations));
 DELETE FROM memory_graph_enrichment WHERE tenant_id=NEW.tenant_id AND (NEW.lineage_id=ANY(lineages) OR NEW.source_incarnation=ANY(incarnations));
 FOREACH current_binding IN ARRAY coalesce(affected,ARRAY[NEW.binding_id]) LOOP
  PERFORM memory_graph_cleanup(current_binding);
 END LOOP;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_graph_erased AFTER INSERT ON memory_item_erasure_fences FOR EACH ROW EXECUTE FUNCTION memory_graph_erased();
CREATE FUNCTION memory_graph_source_revision() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_TABLE_NAME='memory_item_versions' THEN
  IF (NEW.is_latest,NEW.status,NEW.sensitivity,NEW.payload) IS DISTINCT FROM (OLD.is_latest,OLD.status,OLD.sensitivity,OLD.payload) THEN
   UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=NEW.binding_id;
  END IF;
 ELSIF TG_TABLE_NAME='memory_write_candidates' THEN
  IF (NEW.revision,NEW.status,NEW.payload) IS DISTINCT FROM (OLD.revision,OLD.status,OLD.payload) THEN
   UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=NEW.binding_id;
  END IF;
 ELSE
  IF NEW.payload IS DISTINCT FROM OLD.payload THEN
   UPDATE memory_item_store_state s SET snapshot_revision=snapshot_revision+1 WHERE binding_id IN(SELECT DISTINCT binding_id FROM memory_graph_evidence WHERE tenant_id=NEW.tenant_id AND incarnation=NEW.incarnation_id);
  END IF;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_graph_item_revision AFTER UPDATE ON memory_item_versions FOR EACH ROW EXECUTE FUNCTION memory_graph_source_revision();
CREATE TRIGGER memory_graph_candidate_revision AFTER UPDATE ON memory_write_candidates FOR EACH ROW EXECUTE FUNCTION memory_graph_source_revision();
CREATE TRIGGER memory_graph_source_revision AFTER UPDATE ON memory_item_sources FOR EACH ROW EXECUTE FUNCTION memory_graph_source_revision();

-- Grant only the invoker-rights serving helpers. Trigger functions stay private.
REVOKE EXECUTE ON FUNCTION memory_graph_cleanup(uuid), memory_graph_visible_evidence(uuid,text[],uuid,uuid) FROM PUBLIC;
DO $grant$ BEGIN
 IF EXISTS (SELECT FROM pg_roles WHERE rolname='rs_runtime') THEN
  GRANT EXECUTE ON FUNCTION memory_graph_cleanup(uuid), memory_graph_visible_evidence(uuid,text[],uuid,uuid) TO rs_runtime;
 END IF;
END $grant$;
