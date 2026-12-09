-- When a model call left for the provider and when it ended, so the time spent
-- before dispatch (admission) and waiting on the provider can be told apart.
-- Rows written before this migration keep both unknown.
ALTER TABLE memory_provider_usage
 ADD COLUMN dispatched_at timestamptz,
 ADD COLUMN finished_at timestamptz;
