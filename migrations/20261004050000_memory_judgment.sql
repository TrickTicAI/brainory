CREATE TABLE memory_candidate_judgments (
 job_id uuid PRIMARY KEY REFERENCES memory_jobs(id),binding_id uuid NOT NULL,
 candidate_id text NOT NULL REFERENCES memory_write_candidates(id),candidate_revision bigint NOT NULL,
 primary_identity jsonb NOT NULL,audit_identity jsonb NOT NULL,
 primary_vote jsonb,audit_vote jsonb,decision text,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 CHECK(primary_identity<>audit_identity)
);
ALTER TABLE memory_write_candidates ADD COLUMN owner_action_required boolean NOT NULL DEFAULT false;
CREATE TABLE memory_promotion_audits (
 job_id uuid PRIMARY KEY REFERENCES memory_jobs(id),binding_id uuid NOT NULL,
 item_ids text[] NOT NULL,lineages uuid[] NOT NULL,model_identity jsonb NOT NULL,
 producer_identity jsonb NOT NULL,report jsonb,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 CHECK(model_identity<>producer_identity)
);
CREATE FUNCTION memory_judgments_erased() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_candidate_judgments j SET primary_vote=NULL,audit_vote=NULL
 FROM memory_write_candidates c WHERE c.id=j.candidate_id AND c.binding_id=NEW.binding_id
 AND (NEW.lineage_id=ANY(c.lineages) OR NEW.source_incarnation=ANY(c.source_incarnations));
 UPDATE memory_promotion_audits SET report=NULL WHERE binding_id=NEW.binding_id AND NEW.lineage_id=ANY(lineages);
 RETURN NEW;
END $$;
CREATE TRIGGER memory_judgments_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_judgments_erased();

-- Extend the existing publication guard with durable, independent second-
-- opinion proof. Age, a caller-provided score, or a changed candidate cannot
-- qualify. Original owner and reflection evidence protections remain mandatory.
CREATE OR REPLACE FUNCTION memory_consolidation_publication_gate() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE candidate jsonb; selected_revision bigint; independently_resolved boolean;
BEGIN
 IF NEW.payload->>'created_by_actor_type' IN ('memory_consolidation_worker','memory_reflection_worker')
 AND NEW.payload->>'status'='active' AND NEW.payload->>'trust_tier'='derived_trusted'
 AND coalesce((NEW.payload->>'read_only')::boolean,false)=false THEN
  SELECT c.payload,c.revision INTO candidate,selected_revision FROM memory_write_candidates c
  JOIN memory_consolidation_decisions d ON d.candidate_id=c.id
  WHERE c.tenant_id=NEW.tenant_id AND c.binding_id=NEW.binding_id
  AND c.id=NEW.payload->>'originating_candidate_id' LIMIT 1;
  SELECT EXISTS(SELECT 1 FROM memory_candidate_judgments j JOIN memory_jobs w ON w.id=j.job_id
    WHERE j.binding_id=NEW.binding_id AND j.candidate_id=NEW.payload->>'originating_candidate_id'
    AND j.candidate_revision=selected_revision AND j.decision='approve'
    AND (j.primary_vote->>'score')::numeric>=0.70 AND (j.audit_vote->>'score')::numeric>=0.70
    AND j.audit_vote->>'approved'='true'
    AND (j.primary_identity->>'model' IS DISTINCT FROM j.audit_identity->>'model'
      OR j.primary_identity->>'provider' IS DISTINCT FROM j.audit_identity->>'provider')
    AND w.kind='memory.candidate_judge' AND w.state='running' AND w.checkpoint=1
    AND w.lease_until>clock_timestamp()
    AND (SELECT count(*) FROM memory_job_effects e WHERE e.job_id=j.job_id AND e.checkpoint IN (0,1) AND e.state='acknowledged')=2
  ) INTO independently_resolved;
  IF candidate IS NOT NULL AND (
   ((candidate#>>'{proposal,record,metadata,independent_quality,verdict}' IS DISTINCT FROM 'approve'
     OR coalesce((candidate#>>'{proposal,record,metadata,independent_quality,score}')::numeric,0)<0.70)
     AND NOT independently_resolved)
   OR candidate->>'owner_required'='true'
   OR (NEW.payload->>'created_by_actor_type'='memory_reflection_worker' AND jsonb_array_length(candidate#>'{proposal,sources}')<2)
  ) THEN RAISE EXCEPTION 'independent consolidation quality required' USING ERRCODE='23514'; END IF;
 END IF;
 RETURN NEW;
END $$;
