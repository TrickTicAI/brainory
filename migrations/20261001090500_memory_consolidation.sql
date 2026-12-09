-- EX-CORE-17: owned decisions and processing copies. No live source import.
CREATE TABLE memory_consolidation_runs (
 job_id uuid PRIMARY KEY REFERENCES memory_jobs(id),
 tenant_id uuid NOT NULL, binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 actor_id uuid NOT NULL, reflection boolean NOT NULL, sensitivity text NOT NULL,
 reference jsonb, snapshot jsonb, options jsonb, facts jsonb, qualities jsonb, embedding_space jsonb,
 fact_count integer NOT NULL CHECK(fact_count BETWEEN 0 AND 3),
 dropped integer NOT NULL CHECK(dropped BETWEEN 0 AND 29),
 lineages uuid[] NOT NULL, incarnations uuid[] NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 CHECK(octet_length(snapshot::text)<=32768), CHECK(octet_length(facts::text)<=40000)
);
CREATE TABLE memory_consolidation_decisions (
 id uuid PRIMARY KEY, job_id uuid NOT NULL REFERENCES memory_consolidation_runs(job_id),
 tenant_id uuid NOT NULL, binding_id uuid NOT NULL, actor_id uuid NOT NULL,
 ordinal integer NOT NULL CHECK(ordinal BETWEEN -1 AND 2),
 operation text NOT NULL CHECK(operation IN ('add','update','supersede','noop')),
 reason text NOT NULL, candidate_id text REFERENCES memory_write_candidates(id), target_id text,
 lineages uuid[] NOT NULL, incarnations uuid[] NOT NULL, payload jsonb,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(), UNIQUE(job_id,ordinal),
 CHECK(octet_length(payload::text)<=65536)
);
CREATE INDEX memory_consolidation_decisions_binding ON memory_consolidation_decisions(binding_id,id);
CREATE TABLE memory_reflection_windows (
 binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 applicability_id uuid NOT NULL, job_id uuid NOT NULL REFERENCES memory_jobs(id),
 new_items_at timestamptz NOT NULL, reserved_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(binding_id,applicability_id)
);

CREATE FUNCTION memory_consolidation_decision_lineage() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_consolidation_runs SET lineages=ARRAY(SELECT DISTINCT unnest(lineages||NEW.lineages)) WHERE job_id=NEW.job_id;
 UPDATE memory_provider_usage u SET lineages=ARRAY(SELECT DISTINCT unnest(u.lineages||NEW.lineages))
 FROM memory_job_effects e WHERE e.job_id=NEW.job_id AND u.id=e.effect_id;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_consolidation_decision_lineage AFTER INSERT ON memory_consolidation_decisions
 FOR EACH ROW EXECUTE FUNCTION memory_consolidation_decision_lineage();

-- Register committed output/target copies after reconciliation closes the old
-- target version. Registering them earlier would cancel our own UPDATE.
CREATE FUNCTION memory_consolidation_completed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.state='succeeded' AND OLD.state IS DISTINCT FROM NEW.state THEN
  UPDATE memory_jobs j SET lineages=r.lineages FROM memory_consolidation_runs r
  WHERE j.id=NEW.id AND r.job_id=j.id;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_consolidation_completed AFTER UPDATE ON memory_jobs
 FOR EACH ROW EXECUTE FUNCTION memory_consolidation_completed();

CREATE FUNCTION memory_consolidation_erased() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_jobs j SET state=CASE WHEN j.state='succeeded' THEN j.state ELSE 'cancelled' END,
 reason='policy',payload=NULL,reference=NULL,request_mac=NULL,lease=NULL,lease_until=NULL
 WHERE j.binding_id=NEW.binding_id AND j.kind IN ('memory.consolidate','memory.reflect')
 AND EXISTS(SELECT 1 FROM memory_item_versions v WHERE v.tenant_id=NEW.tenant_id AND v.lineage_id=NEW.lineage_id AND v.id=j.payload#>>'{supersedes,id}');
 UPDATE memory_jobs j SET state=CASE WHEN j.state='succeeded' THEN j.state ELSE 'cancelled' END,
 reason='policy',payload=NULL,reference=NULL,request_mac=NULL,lease=NULL,lease_until=NULL
 FROM memory_consolidation_runs r WHERE r.job_id=j.id AND r.tenant_id=NEW.tenant_id
 AND (NEW.lineage_id=ANY(r.lineages) OR NEW.source_incarnation=ANY(r.incarnations));
 UPDATE memory_consolidation_runs SET reference=NULL,snapshot=NULL,options=NULL,facts=NULL,qualities=NULL,embedding_space=NULL
 WHERE tenant_id=NEW.tenant_id AND (NEW.lineage_id=ANY(lineages) OR NEW.source_incarnation=ANY(incarnations));
 UPDATE memory_consolidation_decisions SET payload=NULL,candidate_id=NULL,target_id=NULL
 WHERE tenant_id=NEW.tenant_id AND (NEW.lineage_id=ANY(lineages) OR NEW.source_incarnation=ANY(incarnations));
 RETURN NEW;
END $$;
CREATE TRIGGER memory_consolidation_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_consolidation_erased();

-- Cancellation invalidates model outputs as well as the runtime's payload.
CREATE FUNCTION memory_consolidation_cancelled() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.state='cancelled' THEN
  UPDATE memory_consolidation_runs SET reference=NULL,snapshot=NULL,options=NULL,facts=NULL,qualities=NULL,embedding_space=NULL WHERE job_id=NEW.id;
  UPDATE memory_write_admissions SET revoked_at=clock_timestamp()
  WHERE id IN (SELECT c.admission_id FROM memory_write_candidates c JOIN memory_consolidation_decisions d ON d.candidate_id=c.id WHERE d.job_id=NEW.id);
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_consolidation_cancelled AFTER UPDATE ON memory_jobs
 FOR EACH ROW EXECUTE FUNCTION memory_consolidation_cancelled();
CREATE FUNCTION memory_consolidation_policy_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF (NEW.policy_epochs,NEW.permission_revision,NEW.mode,NEW.paused,NEW.deletion_watermark,NEW.restore_ready)
 IS DISTINCT FROM (OLD.policy_epochs,OLD.permission_revision,OLD.mode,OLD.paused,OLD.deletion_watermark,OLD.restore_ready) THEN
  UPDATE memory_write_admissions SET revoked_at=clock_timestamp()
  WHERE binding_id=NEW.binding_id AND id IN (SELECT c.admission_id FROM memory_write_candidates c JOIN memory_consolidation_decisions d ON d.candidate_id=c.id);
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_consolidation_policy_changed AFTER UPDATE ON memory_item_store_state
 FOR EACH ROW EXECUTE FUNCTION memory_consolidation_policy_changed();

-- A completed job's retained candidate is fenced when its source is revoked.
-- The source family still owns the source itself and its exclusion policy.
CREATE FUNCTION memory_consolidation_invalidate(b uuid, l uuid, i uuid, actor uuid DEFAULT NULL)
RETURNS void LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_write_admissions a SET revoked_at=clock_timestamp()
 FROM memory_write_candidates c JOIN memory_consolidation_decisions d ON d.candidate_id=c.id
 JOIN memory_consolidation_runs r ON r.job_id=d.job_id
 WHERE a.id=c.admission_id AND r.binding_id=b
 AND (actor IS NULL OR r.actor_id=actor) AND (l IS NULL AND i IS NULL OR EXISTS(
  SELECT 1 FROM jsonb_array_elements(r.reference->'sources') src
  WHERE src->>'lineage'=l::text OR src->>'incarnation'=i::text));
 UPDATE memory_jobs j SET state='cancelled',reason='policy',payload=NULL,reference=NULL,
 request_mac=NULL,lease=NULL,lease_until=NULL
 WHERE j.binding_id=b AND j.kind IN ('memory.consolidate','memory.reflect')
 AND j.state IN ('queued','running','failed') AND (actor IS NULL OR j.actor_id=actor)
 AND (l IS NULL AND i IS NULL OR l=ANY(j.lineages) OR i=ANY(j.incarnations));
END $$;
CREATE FUNCTION memory_consolidation_source_changed() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE b uuid; inc uuid;
BEGIN
 IF TG_TABLE_NAME='memory_item_versions' THEN
  IF NOT NEW.is_latest OR NEW.status<>'active' OR NEW.payload IS NULL THEN
   PERFORM memory_consolidation_invalidate(NEW.binding_id,NEW.lineage_id,NULL);
  END IF;
 ELSIF TG_TABLE_NAME='memory_item_sources' THEN
  IF NEW.payload IS DISTINCT FROM OLD.payload THEN
   FOR b IN SELECT DISTINCT binding_id FROM memory_item_versions WHERE tenant_id=NEW.tenant_id AND id=NEW.item_id LOOP
    PERFORM memory_consolidation_invalidate(b,NULL,NEW.incarnation_id);
   END LOOP;
  END IF;
 ELSIF TG_TABLE_NAME='memory_capture_admissions' THEN
  IF NEW.revoked AND NOT OLD.revoked THEN
   SELECT binding_id,incarnation INTO b,inc FROM memory_capture_sources WHERE id=NEW.source_id;
   PERFORM memory_consolidation_invalidate(b,NULL,inc);
  END IF;
 ELSE
  PERFORM memory_consolidation_invalidate(NEW.binding_id,NULL,NULL,NEW.actor_id);
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_consolidation_item_changed AFTER UPDATE ON memory_item_versions
 FOR EACH ROW EXECUTE FUNCTION memory_consolidation_source_changed();
CREATE TRIGGER memory_consolidation_source_changed AFTER UPDATE ON memory_item_sources
 FOR EACH ROW EXECUTE FUNCTION memory_consolidation_source_changed();
CREATE TRIGGER memory_consolidation_capture_changed AFTER UPDATE ON memory_capture_admissions
 FOR EACH ROW EXECUTE FUNCTION memory_consolidation_source_changed();
CREATE TRIGGER memory_consolidation_grant_changed AFTER UPDATE ON memory_facade_grants
 FOR EACH ROW EXECUTE FUNCTION memory_consolidation_source_changed();

-- Reinforcement evidence is append-only. An ordinary candidate review must
-- carry it into the materialized item as well as its erasure closure.
CREATE FUNCTION memory_consolidation_promoted() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.status='promoted' AND OLD.status IS DISTINCT FROM NEW.status AND NEW.result_id IS NOT NULL THEN
  INSERT INTO memory_item_derivations(tenant_id,child,parent)
  SELECT NEW.tenant_id,v.lineage_id,parent FROM memory_item_versions v
  JOIN memory_consolidation_decisions d ON d.candidate_id=NEW.id
  CROSS JOIN LATERAL unnest(d.lineages) parent
  WHERE v.tenant_id=NEW.tenant_id AND v.id=NEW.result_id AND v.lineage_id<>parent AND d.payload IS NOT NULL
  ON CONFLICT DO NOTHING;
  INSERT INTO memory_item_sources(tenant_id,item_id,id,incarnation_id,payload)
  SELECT NEW.tenant_id,NEW.result_id,source->>'id',(source->>'incarnation_id')::uuid,source
  FROM memory_consolidation_decisions d CROSS JOIN LATERAL jsonb_array_elements(d.payload->'sources') source
  WHERE d.candidate_id=NEW.id AND d.payload IS NOT NULL ON CONFLICT DO NOTHING;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_consolidation_promoted AFTER UPDATE ON memory_write_candidates
 FOR EACH ROW EXECUTE FUNCTION memory_consolidation_promoted();

CREATE FUNCTION memory_consolidation_decision_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_OP='UPDATE' AND NEW IS NOT DISTINCT FROM OLD THEN RETURN NEW; END IF;
 IF TG_OP='UPDATE' AND NEW.payload IS NULL AND NEW.candidate_id IS NULL AND NEW.target_id IS NULL
 AND (to_jsonb(NEW)-ARRAY['payload','candidate_id','target_id'])=(to_jsonb(OLD)-ARRAY['payload','candidate_id','target_id'])
 AND EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=OLD.tenant_id AND (f.lineage_id=ANY(OLD.lineages) OR f.source_incarnation=ANY(OLD.incarnations))) THEN RETURN NEW; END IF;
 RAISE EXCEPTION 'immutable consolidation decision';
END $$;
CREATE TRIGGER memory_consolidation_decision_immutable BEFORE UPDATE OR DELETE ON memory_consolidation_decisions
 FOR EACH ROW EXECUTE FUNCTION memory_consolidation_decision_immutable();

-- Other judge slices may route these candidates, but cannot upgrade a prior
-- uncertain quality result to trusted memory. Explicit owner review is distinct.
CREATE FUNCTION memory_consolidation_publication_gate() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE candidate jsonb;
BEGIN
 IF NEW.payload->>'created_by_actor_type' IN ('memory_consolidation_worker','memory_reflection_worker')
 AND NEW.payload->>'status'='active' AND NEW.payload->>'trust_tier'='derived_trusted'
 AND coalesce((NEW.payload->>'read_only')::boolean,false)=false THEN
  SELECT c.payload INTO candidate FROM memory_write_candidates c
  JOIN memory_consolidation_decisions d ON d.candidate_id=c.id
  WHERE c.tenant_id=NEW.tenant_id AND c.binding_id=NEW.binding_id
  AND c.id=NEW.payload->>'originating_candidate_id' LIMIT 1;
  IF candidate IS NOT NULL AND (
   candidate#>>'{proposal,record,metadata,independent_quality,verdict}' IS DISTINCT FROM 'approve'
   OR coalesce((candidate#>>'{proposal,record,metadata,independent_quality,score}')::numeric,0)<0.70
   OR candidate->>'owner_required'='true'
   OR (NEW.payload->>'created_by_actor_type'='memory_reflection_worker' AND jsonb_array_length(candidate#>'{proposal,sources}')<2)
  ) THEN RAISE EXCEPTION 'independent consolidation quality required' USING ERRCODE='23514'; END IF;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_consolidation_publication_gate BEFORE INSERT ON memory_item_versions
 FOR EACH ROW EXECUTE FUNCTION memory_consolidation_publication_gate();

CREATE FUNCTION memory_consolidation_space_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.space_id IS DISTINCT FROM OLD.space_id THEN
  UPDATE memory_jobs SET state='cancelled',reason='policy',payload=NULL,reference=NULL,request_mac=NULL,lease=NULL,lease_until=NULL
  WHERE binding_id=NEW.binding_id AND kind IN ('memory.consolidate','memory.reflect') AND state IN ('queued','running','failed');
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_consolidation_space_changed AFTER UPDATE ON memory_embedding_reads
 FOR EACH ROW EXECUTE FUNCTION memory_consolidation_space_changed();

CREATE FUNCTION memory_consolidation_provider_lineage() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE extras uuid[];
BEGIN
 SELECT coalesce(r.lineages,'{}'::uuid[])||coalesce(array_agg(v.lineage_id) FILTER(WHERE v.lineage_id IS NOT NULL),'{}'::uuid[]) INTO extras
 FROM memory_job_effects e JOIN memory_jobs j ON j.id=e.job_id
 LEFT JOIN memory_consolidation_runs r ON r.job_id=j.id
 LEFT JOIN memory_item_versions v ON v.tenant_id=NEW.tenant_id AND v.binding_id=j.binding_id AND v.id=j.payload#>>'{supersedes,id}'
 WHERE e.effect_id=NEW.id AND j.kind IN ('memory.consolidate','memory.reflect') GROUP BY r.lineages;
 IF extras IS NOT NULL THEN
  IF EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=NEW.tenant_id AND f.lineage_id=ANY(extras))
  THEN RAISE EXCEPTION 'consolidation provider reference fenced' USING ERRCODE='23514'; END IF;
  NEW.lineages=ARRAY(SELECT DISTINCT unnest(NEW.lineages||extras));
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_consolidation_provider_lineage BEFORE INSERT ON memory_provider_usage
 FOR EACH ROW EXECUTE FUNCTION memory_consolidation_provider_lineage();
