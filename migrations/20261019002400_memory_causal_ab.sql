-- EX-24: disabled project experiments and content-free, session-level effort.
CREATE TABLE memory_causal_ab_settings (
 binding_id uuid PRIMARY KEY REFERENCES memory_facade_bindings(id),
 enabled boolean NOT NULL DEFAULT false,
 holdout_share double precision NOT NULL DEFAULT 0.1 CHECK(holdout_share BETWEEN 0.01 AND 0.5),
 revision bigint NOT NULL DEFAULT 1,
 scope jsonb, fence jsonb,
 generation bigint NOT NULL DEFAULT 0,
 next_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 last_state text NOT NULL DEFAULT 'disabled'
);
CREATE TABLE memory_causal_ab_sessions (
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL, session_id uuid NOT NULL,
 revision bigint NOT NULL, enrolled boolean NOT NULL, holdout boolean NOT NULL,
 telemetry_complete boolean NOT NULL DEFAULT true,
 assigned_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(binding_id,actor_id,session_id)
);
CREATE TABLE memory_causal_ab_effort (
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL, session_id uuid NOT NULL,
 source_id uuid NOT NULL REFERENCES memory_capture_sources(id),
 generation uuid NOT NULL, start_offset bigint NOT NULL, end_offset bigint NOT NULL,
 cumulative boolean NOT NULL,
 tokens bigint CHECK(tokens BETWEEN 0 AND 1000000000000),
 exploration bigint CHECK(exploration BETWEEN 0 AND 1000000000000),
 finished_at timestamptz,
 reported_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(source_id,generation,start_offset,end_offset)
);
CREATE INDEX memory_causal_ab_cohort ON memory_causal_ab_sessions(binding_id,revision,assigned_at);
CREATE INDEX memory_causal_ab_effort_session ON memory_causal_ab_effort(binding_id,actor_id,session_id);
-- Erasure must also remove the numeric session evidence; no content is copied.
CREATE FUNCTION memory_causal_ab_erasure() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.erased AND NOT OLD.erased THEN
  DELETE FROM memory_causal_ab_effort WHERE source_id=NEW.id;
  DELETE FROM memory_causal_ab_sessions WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id AND session_id=NEW.session_id;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_causal_ab_erasure AFTER UPDATE ON memory_capture_sources
 FOR EACH ROW EXECUTE FUNCTION memory_causal_ab_erasure();
