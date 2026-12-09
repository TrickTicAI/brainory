-- EX-14: nothing waits for the owner. A session-capture fact the extraction
-- vote scored 0.50 or higher (0.70 when it once needed the owner) and a fact
-- the agent-write judge decided while holding its job lease may go live
-- without the second-opinion proof. The proof is durable and worker-written:
-- the consolidation decision row of this candidate, or the running judge job
-- queued for it. A caller-provided score or metadata alone never qualifies,
-- and the reflection evidence protection stays mandatory.
CREATE OR REPLACE FUNCTION memory_consolidation_publication_gate() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE candidate jsonb; selected_revision bigint; independently_resolved boolean; automatically_decided boolean;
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
  SELECT NEW.payload#>>'{metadata,automatic_decision,policy}'='tricktic.memory.automatic_decision.v1' AND (
    EXISTS(SELECT 1 FROM memory_consolidation_decisions d
      WHERE d.binding_id=NEW.binding_id AND d.candidate_id=NEW.payload->>'originating_candidate_id'
      AND d.payload->>'disposition' IN ('promoted','midband')
      AND (d.payload#>>'{quality,score}')::numeric>=CASE WHEN candidate->>'owner_required'='true' THEN 0.70 ELSE 0.50 END)
    OR EXISTS(SELECT 1 FROM memory_learning_queue q JOIN memory_jobs w ON w.id=q.job_id
      WHERE q.binding_id=NEW.binding_id AND q.kind='memory.agent_write_judge'
      AND q.subject=NEW.payload->>'originating_candidate_id' AND q.state='submitted'
      AND q.payload @> '{"automatic_decision":true}'
      AND w.state='running' AND w.lease_until>clock_timestamp())
  ) INTO automatically_decided;
  IF candidate IS NOT NULL AND (
   (NOT coalesce(automatically_decided,false) AND (
    ((candidate#>>'{proposal,record,metadata,independent_quality,verdict}' IS DISTINCT FROM 'approve'
      OR coalesce((candidate#>>'{proposal,record,metadata,independent_quality,score}')::numeric,0)<0.70)
      AND NOT independently_resolved)
    OR candidate->>'owner_required'='true'))
   OR (NEW.payload->>'created_by_actor_type'='memory_reflection_worker' AND jsonb_array_length(candidate#>'{proposal,sources}')<2)
  ) THEN RAISE EXCEPTION 'independent consolidation quality required' USING ERRCODE='23514'; END IF;
 END IF;
 RETURN NEW;
END $$;
