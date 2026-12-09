-- The service and worker share this switch. The first background sweep
-- settles pre-upgrade work under the worker's own authority.
CREATE TABLE memory_usefulness_grading (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    enabled boolean NOT NULL,
    changed_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
INSERT INTO memory_usefulness_grading(enabled) VALUES (false);

ALTER TABLE memory_feedback_judge_queue DROP CONSTRAINT memory_feedback_judge_queue_settlement_reason_check;
ALTER TABLE memory_feedback_judge_queue ADD CHECK (settlement_reason IN
    ('denied','conflict','not_found','expired','source_unavailable','switched_off'));

-- A toggle is service-wide. A worker sweeping an upgraded database may only
-- settle bindings belonging to its own runtime authority.
CREATE FUNCTION memory_settle_switched_off_grades(fixture boolean) RETURNS void LANGUAGE sql AS $$
    UPDATE memory_jobs j SET state='cancelled', reason='cancelled', lease=NULL, lease_until=NULL
    FROM memory_item_store_state st WHERE st.binding_id=j.binding_id
      AND (fixture IS NULL OR (st.fixture_only=fixture AND st.restore_ready))
      AND j.kind='memory.usefulness_judge' AND j.state IN ('queued','running');
    UPDATE memory_feedback_judge_queue q SET state='settled', settlement_reason='switched_off'
    FROM memory_item_store_state st WHERE st.binding_id=q.binding_id
      AND (fixture IS NULL OR (st.fixture_only=fixture AND st.restore_ready))
      AND q.state IN ('pending','submitted');
$$;

CREATE FUNCTION memory_change_usefulness_grading() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    -- Also drain before re-enabling if the first post-upgrade sweep has not run.
    PERFORM memory_settle_switched_off_grades(NULL);
    NEW.changed_at := clock_timestamp();
    RETURN NEW;
END $$;
CREATE TRIGGER memory_change_usefulness_grading BEFORE UPDATE OF enabled ON memory_usefulness_grading
    FOR EACH ROW WHEN (OLD.enabled IS DISTINCT FROM NEW.enabled)
    EXECUTE FUNCTION memory_change_usefulness_grading();

-- Implicit feedback retains the session cap even when there is no judge queue.
CREATE INDEX memory_feedback_implicit_handoff ON memory_feedback(handoff_id,item_id)
    WHERE source='implicit.v2';

CREATE INDEX memory_feedback_judge_unfinished ON memory_feedback_judge_queue(binding_id)
    WHERE state IN ('pending','submitted');
