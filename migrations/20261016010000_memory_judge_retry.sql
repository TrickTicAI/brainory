-- EX-19: why a model call failed, recorded on its usage receipt. The adapter
-- writes only fixed-vocabulary fields and numbers, never provider text,
-- prompts, evidence or credentials.
ALTER TABLE memory_provider_usage ADD COLUMN failure jsonb
 CHECK(failure IS NULL OR (jsonb_typeof(failure)='object' AND octet_length(failure::text)<=512));

-- A failed judge call is retried with backoff instead of rejecting the
-- proposal. Each retry is a new job under its own idempotency key.
ALTER TABLE memory_learning_queue ADD COLUMN attempts integer NOT NULL DEFAULT 0
 CHECK(attempts>=0);

-- Proposals rejected only because their judge call failed return to pending
-- and their judge work is queued again at once. Only a rejection that is still
-- the latest decision is reopened; anything the owner did since is kept. The
-- superseded failed job releases its queue slot.
WITH settled AS (
 SELECT DISTINCT ON (r.candidate_id) r.candidate_id,r.action,r.payload
 FROM memory_write_reviews r
 ORDER BY r.candidate_id,r.created_at DESC,r.id DESC
), reopened AS (
 UPDATE memory_write_candidates c SET status='pending',revision=c.revision+1
 FROM settled s, memory_learning_queue q
 WHERE s.candidate_id=c.id AND s.action='rejected'
  AND s.payload->>'policy'='tricktic.memory.automatic_decision.v1'
  AND s.payload->>'reason'='judge_failed'
  AND c.status='rejected' AND c.payload IS NOT NULL
  AND q.binding_id=c.binding_id AND q.kind='memory.agent_write_judge' AND q.subject=c.id
 RETURNING c.id,c.binding_id,c.revision
), reviews AS (
 INSERT INTO memory_write_reviews(id,candidate_id,actor_id,action,payload)
 SELECT gen_random_uuid(),o.id,(q.reference#>>'{scope,actor_id}')::uuid,'reopened',
  jsonb_build_object('policy','tricktic.memory.automatic_decision.v1','reason','judge_retry','previous','judge_failed')
 FROM reopened o JOIN memory_learning_queue q
  ON q.binding_id=o.binding_id AND q.kind='memory.agent_write_judge' AND q.subject=o.id
), released AS (
 UPDATE memory_jobs j SET payload=NULL
 FROM reopened o JOIN memory_learning_queue q
  ON q.binding_id=o.binding_id AND q.kind='memory.agent_write_judge' AND q.subject=o.id
 WHERE j.id=q.job_id AND j.state='failed'
), requeued AS (
 UPDATE memory_learning_queue q SET state='pending',job_id=NULL,attempts=q.attempts+1,
  available_at=clock_timestamp(),
  expires_at=greatest(q.expires_at,clock_timestamp()+interval '7 days'),
  reference=jsonb_set(q.reference,'{sources,0,revision}',to_jsonb(o.revision))
 FROM reopened o
 WHERE q.binding_id=o.binding_id AND q.kind='memory.agent_write_judge' AND q.subject=o.id
)
UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1
WHERE binding_id IN (SELECT binding_id FROM reopened);
