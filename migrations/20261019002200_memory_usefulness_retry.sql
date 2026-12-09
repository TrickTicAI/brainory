-- Usefulness failures are not verdicts. Keep their receipt-bound work and retry
-- after the same two-minute-to-twelve-hour backoff used by EX-19.
ALTER TABLE memory_feedback_judge_queue
 ADD COLUMN attempts integer NOT NULL DEFAULT 0 CHECK(attempts >= 0),
 ADD COLUMN available_at timestamptz NOT NULL DEFAULT clock_timestamp();
CREATE INDEX memory_feedback_judge_due
 ON memory_feedback_judge_queue(available_at,binding_id) WHERE state='pending';
-- Session deduplication looks across all queue states and all final spans.
CREATE INDEX memory_feedback_judge_session_item
 ON memory_feedback_judge_queue(binding_id,item_id,handoff_id);
CREATE INDEX memory_retrieval_session_learning
 ON memory_retrieval_receipts(binding_id,actor_id,session_id,created_at DESC,id)
 WHERE purpose='recall' AND learning_allowed AND NOT withheld AND NOT invalidated;
