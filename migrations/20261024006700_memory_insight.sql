-- EX-67: insight projections over records the service already keeps. No
-- memory content is copied: the delivery and write-decision ledgers read
-- memory_retrieval_receipts and memory_consolidation_decisions in place.

-- Which synthetic caller asked, when the request named one (query_source). A
-- recall marked here is never user traffic. Older receipts keep NULL and are
-- classified from their purpose.
ALTER TABLE memory_retrieval_receipts
 ADD COLUMN traffic text CHECK(traffic IN ('probe','internal','setup','replay'));

-- Newest-first paging for both ledgers.
CREATE INDEX memory_retrieval_receipts_ledger
 ON memory_retrieval_receipts(binding_id,created_at DESC,id DESC);
CREATE INDEX memory_consolidation_decisions_ledger
 ON memory_consolidation_decisions(binding_id,created_at DESC,id DESC);

-- Per-binding alarm settings for Health. Absent row = the built-in defaults.
CREATE TABLE memory_health_config (
 binding_id uuid PRIMARY KEY REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
 enabled boolean NOT NULL,
 stale_after_hours integer NOT NULL CHECK(stale_after_hours BETWEEN 1 AND 720),
 banner_snooze_hours integer NOT NULL CHECK(banner_snooze_hours BETWEEN 1 AND 720),
 renotify_after_hours integer NOT NULL CHECK(renotify_after_hours BETWEEN 1 AND 720),
 revision bigint NOT NULL CHECK(revision>0),
 updated_by uuid NOT NULL,
 updated_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

-- Replay lifecycle. A replay is recorded as running before it starts so it can
-- be inspected and cancelled; older rows were written finished.
ALTER TABLE memory_quality_case_replays
 ADD COLUMN status text NOT NULL DEFAULT 'completed'
  CHECK(status IN ('running','completed','unavailable','cancelled')),
 ADD COLUMN revision bigint NOT NULL DEFAULT 1 CHECK(revision>0),
 ADD COLUMN actor_id uuid,
 ADD COLUMN accept_approximate boolean NOT NULL DEFAULT false,
 ADD COLUMN finished_at timestamptz,
 ADD COLUMN latency_ms integer CHECK(latency_ms>=0);
UPDATE memory_quality_case_replays
 SET status=CASE WHEN report->>'status'='unavailable' THEN 'unavailable' ELSE 'completed' END,
 finished_at=created_at;
CREATE INDEX memory_quality_case_replays_case ON memory_quality_case_replays(case_id,created_at DESC);
