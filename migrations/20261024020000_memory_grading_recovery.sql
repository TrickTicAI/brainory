-- EX-83: 2 reserved attempts/call made the old defaults 6 judgments/hour
-- and 50/day. 60/hour can drain 235 waiting pairs in <5h at 8.33 arrivals/h.
-- Only replace the shipped defaults; preserve explicit operator tuning.
UPDATE memory_usefulness_limits SET requests_per_hour=120,requests_per_day=1440
 WHERE requests_per_hour=12 AND requests_per_day=100;
ALTER TABLE memory_usefulness_limits ALTER COLUMN requests_per_hour SET DEFAULT 120;
ALTER TABLE memory_usefulness_limits ALTER COLUMN requests_per_day SET DEFAULT 1440;
-- Save jobs retain claim priority. A pending save without a runnable provider
-- must not veto every usefulness call across the account indefinitely.
CREATE OR REPLACE FUNCTION memory_usefulness_limited(tenant uuid,requests integer DEFAULT 1)
RETURNS boolean LANGUAGE sql STABLE AS $$
 SELECT EXISTS (
   SELECT 1 FROM memory_usefulness_limits l WHERE
     (SELECT coalesce(sum(requests_reserved),0) FROM memory_provider_usage
      WHERE tenant_id=tenant AND surface='memory.usefulness_judge'
        AND created_at>now()-interval '1 hour')+requests>l.requests_per_hour
     OR (SELECT coalesce(sum(requests_reserved),0) FROM memory_provider_usage
      WHERE tenant_id=tenant AND surface='memory.usefulness_judge'
        AND created_at>now()-interval '1 day')+requests>l.requests_per_day
 )
$$;
-- Metadata refresh / expiry extension is not a policy change. Actual identity,
-- grant generation, credential, permission or revocation changes still fence
-- all jobs immediately; an expiry reduction remains a fence too.
CREATE OR REPLACE FUNCTION memory_jobs_grant_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF (to_jsonb(NEW)-'expires_at') IS DISTINCT FROM (to_jsonb(OLD)-'expires_at')
    OR NEW.expires_at<OLD.expires_at OR OLD.expires_at<=clock_timestamp() THEN
  UPDATE memory_jobs SET state='cancelled',reason='policy',payload=NULL,reference=NULL,request_mac=NULL,lease=NULL,lease_until=NULL
  WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id AND state IN ('queued','running','failed');
 END IF;
 RETURN NEW;
END $$;
-- Apply the same benign-refresh distinction to retained source admission and
-- in-flight provider receipts; otherwise a surviving job still loses evidence.
CREATE OR REPLACE FUNCTION memory_capture_grant_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF (to_jsonb(NEW)-'expires_at') IS DISTINCT FROM (to_jsonb(OLD)-'expires_at')
    OR NEW.expires_at<OLD.expires_at OR OLD.expires_at<=clock_timestamp() THEN
  UPDATE memory_capture_admissions SET revoked=true WHERE source_id IN
   (SELECT id FROM memory_capture_sources WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id);
  UPDATE memory_capture_sources SET fence=NULL WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id;
 END IF;
 RETURN NEW;
END $$;
CREATE OR REPLACE FUNCTION memory_provider_grant_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF (to_jsonb(NEW)-'expires_at') IS DISTINCT FROM (to_jsonb(OLD)-'expires_at')
    OR NEW.expires_at<OLD.expires_at OR OLD.expires_at<=clock_timestamp() THEN
  UPDATE memory_provider_usage SET response=NULL,request_mac=NULL,
   state=CASE WHEN state='succeeded' THEN state ELSE 'cancelled' END
   WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id;
 END IF;
 RETURN NEW;
END $$;
-- Older workers permanently settled a policy-cancelled current attempt.
-- Recover only retained, unrevoked source work, through fresh job admission.
-- Explicit cancellations, old superseded attempts and completed votes stay put.
UPDATE memory_feedback_judge_queue q SET state='pending',settlement_reason=NULL,
 job_id=NULL,request_key=NULL,attempts=q.attempts+1,available_at=clock_timestamp()
FROM memory_jobs j,memory_capture_handoffs h,memory_capture_sources s,memory_capture_admissions ca
WHERE q.state='settled' AND q.settlement_reason='denied' AND q.job_id=j.id
 AND j.state='cancelled' AND j.reason='policy'
 AND h.id=q.handoff_id AND s.id=h.source_id AND ca.id=h.admission_id
 AND h.payload IS NOT NULL AND NOT s.erased AND NOT s.internal AND NOT s.excluded
 AND NOT ca.revoked AND ca.expires_at>clock_timestamp();
-- Independent from daily provider-backed quality work, with its own lease.
ALTER TABLE memory_scorecard_schedule
 ADD COLUMN alarms_next_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 ADD COLUMN alarms_generation bigint NOT NULL DEFAULT 0,
 ADD COLUMN alarms_last_state text NOT NULL DEFAULT 'pending';
