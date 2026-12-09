-- Account-level circuit shared by every background generation surface.
-- No credentials or model content. A key replacement is a different generation.
CREATE TABLE memory_background_accounts (
 tenant_id uuid NOT NULL,
 provider text NOT NULL,
 credential_revision bigint NOT NULL,
 paused_until timestamptz,
 reset_known boolean NOT NULL DEFAULT false,
 failures integer NOT NULL DEFAULT 0,
 probe_effect uuid,
 probe_until timestamptz,
 last_success_at timestamptz,
 updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(tenant_id,provider,credential_revision)
);
ALTER TABLE memory_feedback_judge_queue
 ADD COLUMN dispatch_at timestamptz,
 ADD COLUMN settlement_reason text CHECK(settlement_reason IN ('denied','conflict','not_found','expired','source_unavailable'));
-- Settled entries retain their original identity and never become a vote.
ALTER TABLE memory_feedback_judge_queue DROP CONSTRAINT memory_feedback_judge_queue_state_check;
ALTER TABLE memory_feedback_judge_queue ADD CHECK(state IN ('pending','submitted','completed','settled'));
-- Recover only retained quota refusals, not uncertain calls or superseded retries.
-- Claim-time admission still enforces every source/grant/erasure fence.
WITH recovered AS (
 UPDATE memory_jobs j SET state='queued',attempts=greatest(0,attempts-1),available_at=clock_timestamp()
 WHERE state='failed' AND reason='quota' AND payload IS NOT NULL AND reference IS NOT NULL
 AND (kind IN ('memory.consolidate','memory.auto_promotion_audit')
      OR EXISTS(SELECT 1 FROM memory_feedback_judge_queue q WHERE q.job_id=j.id AND q.state='submitted')
      OR EXISTS(SELECT 1 FROM memory_learning_queue q WHERE q.job_id=j.id AND q.state='submitted'))
 RETURNING id,checkpoint
)
UPDATE memory_job_effects e SET effect_id=gen_random_uuid()
FROM recovered r WHERE e.job_id=r.id AND e.checkpoint=r.checkpoint AND e.state='dispatching';
ALTER TABLE memory_feedback_judge_queue
 ADD COLUMN renewed_admission_id uuid REFERENCES memory_capture_admissions(id),
 ADD COLUMN renewals integer NOT NULL DEFAULT 0;
ALTER TABLE memory_background_accounts ADD COLUMN adapters text[] NOT NULL DEFAULT '{}';
-- Scheduling hint only: the provider rechecks the circuit atomically at call
-- admission. Mapping is recorded by the registered adapter, never caller input.
CREATE FUNCTION memory_background_surface(kind text,checkpoint bigint DEFAULT 0,job uuid DEFAULT NULL)
RETURNS text LANGUAGE sql STABLE AS $$
 SELECT CASE kind
      WHEN 'memory.usefulness_judge' THEN 'memory.usefulness_judge'
      WHEN 'memory.auto_promotion_audit' THEN 'memory.auto_promotion_audit_judge'
      WHEN 'memory.agent_write_judge' THEN 'memory.distill_quality_judge'
      WHEN 'memory.candidate_judge' THEN 'memory.distill_quality_judge'
      WHEN 'memory.entities' THEN 'memory.distill'
      WHEN 'memory.reflect' THEN CASE WHEN checkpoint=0 THEN 'memory.distill' WHEN checkpoint%2=0 AND EXISTS(SELECT 1 FROM memory_consolidation_runs WHERE job_id=job AND embedding_space IS NOT NULL AND embedding_space<>'null'::jsonb) THEN 'memory.embedding' ELSE 'memory.distill_quality_judge' END
      WHEN 'memory.consolidate' THEN CASE WHEN checkpoint=0 THEN 'memory.distill' WHEN checkpoint%2=0 AND EXISTS(SELECT 1 FROM memory_consolidation_runs WHERE job_id=job AND embedding_space IS NOT NULL AND embedding_space<>'null'::jsonb) THEN 'memory.embedding' ELSE 'memory.distill_quality_judge' END
      ELSE kind END
$$;
CREATE FUNCTION memory_background_limited(binding uuid,kind text,checkpoint bigint DEFAULT 0,job uuid DEFAULT NULL)
RETURNS boolean LANGUAGE sql STABLE AS $$
 SELECT EXISTS(
  SELECT 1 FROM memory_provider_assignments m
  JOIN memory_facade_bindings b ON b.id=m.binding_id
  JOIN memory_background_accounts p ON p.tenant_id=b.account_id
    AND m.active#>>'{selection,provider}'=ANY(p.adapters)
  LEFT JOIN memory_provider_account_credentials c ON c.tenant_id=p.tenant_id AND c.provider=p.provider
  WHERE m.binding_id=binding
    AND m.surface=memory_background_surface(kind,checkpoint,job)
    AND p.credential_revision=coalesce(c.revision,0)
    AND (p.paused_until>now() OR p.probe_until>now())
 )
$$;
