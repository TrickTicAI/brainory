-- A submitted audit is not a completed one. Preserve terminal failure evidence
-- instead of leaving failed/cancelled daily attempts labelled queued forever.
WITH terminal AS (
  SELECT r.id,j.state,j.reason
  FROM memory_quality_runs r
  JOIN memory_item_store_state st USING(binding_id)
  JOIN LATERAL (
    SELECT state,reason FROM memory_jobs j
    WHERE j.binding_id=r.binding_id AND j.kind='memory.auto_promotion_audit'
      AND j.created_at >= r.day::timestamp AT TIME ZONE 'UTC'
      AND j.created_at < (r.day+1)::timestamp AT TIME ZONE 'UTC'
    ORDER BY j.created_at DESC,j.id DESC LIMIT 1
  ) j ON j.state IN ('failed','cancelled')
  WHERE r.kind='promotion_audit' AND r.state='queued' AND st.fixture_only=$1
    AND st.restore_ready
  ORDER BY r.day,r.id LIMIT 100 FOR UPDATE OF r SKIP LOCKED
)
UPDATE memory_quality_runs r SET state='unavailable',
  report=jsonb_build_object('reason','The independent promotion audit ended without a valid completed sample.',
                           'job_state',t.state,'job_reason',t.reason)
FROM terminal t WHERE r.id=t.id AND r.state='queued'
