-- EX-95: content-free task identity and task outcomes for the causal A/B
-- experiment. Assignment stays per session; the client hashes the task identity
-- (board unit, task id or branch) into a UUID-shaped key, so no raw identifier,
-- prompt or content is stored here.
CREATE TABLE memory_causal_ab_tasks (
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL, session_id uuid NOT NULL,
 task_key uuid NOT NULL,
 task_kind text NOT NULL CHECK(task_kind IN ('board_unit','task','branch')),
 first_seen timestamptz NOT NULL DEFAULT clock_timestamp(),
 last_seen timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(binding_id,actor_id,session_id,task_key)
);
CREATE INDEX memory_causal_ab_tasks_key ON memory_causal_ab_tasks(binding_id,task_key,first_seen);
CREATE TABLE memory_causal_ab_outcomes (
 id uuid PRIMARY KEY,
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL, session_id uuid,
 task_key uuid NOT NULL,
 kind text NOT NULL CHECK(kind IN ('correctness','completion','rework')),
 value text NOT NULL CHECK(value IN ('pass','fail','unknown')),
 source text NOT NULL CHECK(source IN ('ci','board','owner','client')),
 idempotency_key text NOT NULL CHECK(length(idempotency_key) BETWEEN 1 AND 128),
 request_digest text NOT NULL,
 observed_at timestamptz NOT NULL,
 recorded_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE(binding_id,idempotency_key)
);
CREATE INDEX memory_causal_ab_outcomes_task ON memory_causal_ab_outcomes(binding_id,task_key,observed_at);
-- Erasure also removes the session's task identities and outcomes, and any
-- task-level outcome whose task no longer has a remaining session.
CREATE OR REPLACE FUNCTION memory_causal_ab_erasure() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE keys uuid[];
BEGIN
 IF NEW.erased AND NOT OLD.erased THEN
  DELETE FROM memory_causal_ab_effort WHERE source_id=NEW.id;
  DELETE FROM memory_causal_ab_sessions WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id AND session_id=NEW.session_id;
  SELECT coalesce(array_agg(task_key),'{}') INTO keys FROM memory_causal_ab_tasks
   WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id AND session_id=NEW.session_id;
  DELETE FROM memory_causal_ab_tasks WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id AND session_id=NEW.session_id;
  DELETE FROM memory_causal_ab_outcomes o WHERE o.binding_id=NEW.binding_id
   AND (o.session_id=NEW.session_id
    OR (o.task_key=ANY(keys) AND NOT EXISTS(SELECT 1 FROM memory_causal_ab_tasks t WHERE t.binding_id=NEW.binding_id AND t.task_key=o.task_key)));
 END IF;
 RETURN NEW;
END $$;
