-- EX-55: aggregate scheduling metadata only; benchmark cases and reports keep
-- their existing erasure-aware lifetime. No stored credentials or model calls.
ALTER TABLE memory_benchmark_sets ADD COLUMN automatic_threshold bigint CHECK(automatic_threshold > 0);
CREATE TABLE memory_benchmark_schedules (
 binding_id uuid PRIMARY KEY REFERENCES memory_facade_bindings(id),
 checked_commit text NOT NULL DEFAULT '',
 next_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 last_state text NOT NULL DEFAULT 'pending'
);
CREATE INDEX memory_benchmark_schedules_due ON memory_benchmark_schedules(next_at,binding_id);
