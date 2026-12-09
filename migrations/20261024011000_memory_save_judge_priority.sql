-- EX-76: bounded admission diagnostics contain no source content.
CREATE TABLE memory_job_admission_skips (
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 kind text NOT NULL,
 reason text NOT NULL,
 skips bigint NOT NULL DEFAULT 1,
 last_seen timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(binding_id,kind,reason)
);
-- Work-volume limits, not monetary budgets or changes to provider choices.
-- Account-wide across projects and model adapters; retries consume the same
-- allowance as first attempts. Owners can tune this configuration separately.
CREATE TABLE memory_usefulness_limits (
 singleton boolean PRIMARY KEY DEFAULT true CHECK(singleton),
 requests_per_hour integer NOT NULL DEFAULT 12 CHECK(requests_per_hour BETWEEN 1 AND 1000),
 requests_per_day integer NOT NULL DEFAULT 100 CHECK(requests_per_day BETWEEN 1 AND 10000)
);
INSERT INTO memory_usefulness_limits(singleton) VALUES(true);
CREATE FUNCTION memory_usefulness_limited(tenant uuid,requests integer DEFAULT 1)
RETURNS boolean LANGUAGE sql STABLE AS $$
 SELECT EXISTS (
   SELECT 1 FROM memory_usefulness_limits l WHERE
     (SELECT coalesce(sum(requests_reserved),0) FROM memory_provider_usage
      WHERE tenant_id=tenant AND surface='memory.usefulness_judge'
        AND created_at>now()-interval '1 hour')+requests>l.requests_per_hour
     OR (SELECT coalesce(sum(requests_reserved),0) FROM memory_provider_usage
      WHERE tenant_id=tenant AND surface='memory.usefulness_judge'
        AND created_at>now()-interval '1 day')+requests>l.requests_per_day
 ) OR EXISTS (
   SELECT 1 FROM memory_jobs j JOIN memory_facade_bindings b ON b.id=j.binding_id
   WHERE b.account_id=tenant AND j.kind IN ('memory.agent_write_judge','memory.candidate_judge')
     AND j.state IN ('queued','running') AND j.payload IS NOT NULL
 ) OR EXISTS (
   SELECT 1 FROM memory_learning_queue q JOIN memory_facade_bindings b ON b.id=q.binding_id
   WHERE b.account_id=tenant AND q.kind='memory.agent_write_judge'
     AND q.state='pending' AND q.expires_at>now() AND q.available_at<=now()
     AND EXISTS(SELECT 1 FROM memory_job_egress e WHERE e.binding_id=q.binding_id AND e.model_allowed)
     AND (NOT q.payload @> '{"automatic_decision":true}' OR EXISTS(SELECT 1 FROM memory_write_candidates c WHERE c.binding_id=q.binding_id AND c.id=q.subject AND c.payload IS NOT NULL AND c.status IN ('pending','deferred')))
 )
$$;
CREATE OR REPLACE FUNCTION memory_background_limited(binding uuid,kind text,checkpoint bigint DEFAULT 0,job uuid DEFAULT NULL)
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
 ) OR (kind='memory.usefulness_judge' AND EXISTS(
   SELECT 1 FROM memory_facade_bindings b WHERE b.id=binding AND memory_usefulness_limited(b.account_id)
 ))
$$;
-- Keep the liveness probe bounded by save backlog rather than all history.
CREATE INDEX memory_learning_queue_save_waiting ON memory_learning_queue(binding_id,created_at)
 WHERE kind='memory.agent_write_judge' AND state IN ('pending','submitted');
CREATE INDEX memory_jobs_save_waiting ON memory_jobs(binding_id,created_at)
 WHERE kind IN ('memory.agent_write_judge','memory.candidate_judge')
   AND state IN ('queued','running') AND payload IS NOT NULL;
-- One row per outstanding save, including saves not yet admitted to the job
-- queue. Automatic decisions exclude owner-only review and completed saves.
CREATE VIEW memory_waiting_saves AS
 SELECT q.binding_id,q.created_at
 FROM memory_learning_queue q
 LEFT JOIN memory_jobs j ON j.id=q.job_id
 WHERE q.kind='memory.agent_write_judge'
   AND (q.state='pending' OR (q.state='submitted' AND (j.id IS NULL OR j.state IN ('queued','running','failed'))))
   AND q.expires_at>now()
   AND (NOT q.payload @> '{"automatic_decision":true}' OR EXISTS(
     SELECT 1 FROM memory_write_candidates c WHERE c.binding_id=q.binding_id AND c.id=q.subject
       AND c.payload IS NOT NULL AND c.status IN ('pending','deferred')))
 UNION ALL
 SELECT j.binding_id,j.created_at FROM memory_jobs j
 WHERE j.kind IN ('memory.agent_write_judge','memory.candidate_judge')
   AND j.state IN ('queued','running') AND j.payload IS NOT NULL
   AND NOT EXISTS(SELECT 1 FROM memory_learning_queue q WHERE q.job_id=j.id);
