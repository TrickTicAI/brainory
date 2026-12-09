-- EX-CORE-13: isolated capture target only, never a live authority switch.
CREATE TABLE memory_capture_sources (
 id uuid PRIMARY KEY, binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL, session_id uuid NOT NULL, host_id uuid NOT NULL,
 workspace_id uuid NOT NULL, repository_id uuid NOT NULL, observation jsonb NOT NULL,
 client_version integer NOT NULL DEFAULT 0,
 agent text NOT NULL CHECK(agent IN ('claude','codex','muse')),
 run_id uuid, source_kind text NOT NULL DEFAULT 'transcript',
 incarnation uuid NOT NULL, lineage uuid NOT NULL,
 excluded boolean NOT NULL DEFAULT false, internal boolean NOT NULL DEFAULT false,
 erased boolean NOT NULL DEFAULT false, generation uuid, cursor bigint NOT NULL DEFAULT 0,
 fence jsonb, last_seen timestamptz,
 UNIQUE(binding_id,actor_id,session_id,incarnation)
);
CREATE TABLE memory_capture_admissions (
 id uuid PRIMARY KEY, source_id uuid NOT NULL REFERENCES memory_capture_sources(id),
 generation uuid NOT NULL, start_offset bigint NOT NULL CHECK(start_offset>=0),
 end_offset bigint NOT NULL CHECK(end_offset>=start_offset),
 fence jsonb NOT NULL, scope jsonb NOT NULL, credential_id uuid NOT NULL, observation jsonb NOT NULL,
 expires_at timestamptz NOT NULL, revoked boolean NOT NULL DEFAULT false
);
CREATE TABLE memory_capture_boundaries (
 seq bigserial UNIQUE, admission_id uuid REFERENCES memory_capture_admissions(id),
 id uuid PRIMARY KEY, source_id uuid NOT NULL REFERENCES memory_capture_sources(id),
 generation uuid NOT NULL, start_offset bigint NOT NULL, end_offset bigint NOT NULL,
 reason text NOT NULL, policy_epochs bigint[] NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE TABLE memory_capture_handoffs (
 id uuid PRIMARY KEY, source_id uuid NOT NULL REFERENCES memory_capture_sources(id),
 admission_id uuid NOT NULL REFERENCES memory_capture_admissions(id),
 generation uuid NOT NULL, start_offset bigint NOT NULL, end_offset bigint NOT NULL,
 phase text NOT NULL CHECK(phase IN ('checkpoint','compact','final')),
 request_mac text, payload jsonb, observation jsonb,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE(source_id,generation,start_offset,end_offset,phase)
);
CREATE TABLE memory_capture_requests (
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id), actor_id uuid NOT NULL,
 authority_epoch bigint NOT NULL, request_key text NOT NULL,
 receipt_id uuid NOT NULL REFERENCES memory_capture_handoffs(id), request_mac text,
 PRIMARY KEY(binding_id,actor_id,authority_epoch,request_key)
);
CREATE INDEX memory_capture_binding ON memory_capture_sources(binding_id,actor_id);
CREATE INDEX memory_capture_source_handoffs ON memory_capture_handoffs(source_id,id);
CREATE FUNCTION memory_capture_policy_fence() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.policy_epochs IS DISTINCT FROM OLD.policy_epochs OR NEW.mode IS DISTINCT FROM OLD.mode
 OR NEW.paused IS DISTINCT FROM OLD.paused OR NEW.permission_revision IS DISTINCT FROM OLD.permission_revision
 OR NEW.deletion_watermark IS DISTINCT FROM OLD.deletion_watermark THEN
  UPDATE memory_capture_admissions SET revoked=true WHERE source_id IN
   (SELECT id FROM memory_capture_sources WHERE binding_id=NEW.binding_id);
  UPDATE memory_capture_sources SET fence=NULL WHERE binding_id=NEW.binding_id;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_capture_policy_fence AFTER UPDATE ON memory_item_store_state
 FOR EACH ROW EXECUTE FUNCTION memory_capture_policy_fence();
CREATE FUNCTION memory_capture_erasure_fence() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_capture_sources SET erased=true,fence=NULL,observation='{}'
 WHERE binding_id=NEW.binding_id AND (lineage=NEW.lineage_id OR incarnation=NEW.source_incarnation);
 UPDATE memory_capture_admissions SET revoked=true,observation='{}',scope='{}' WHERE source_id IN
 (SELECT id FROM memory_capture_sources WHERE binding_id=NEW.binding_id AND erased);
 UPDATE memory_capture_requests SET request_mac=NULL WHERE receipt_id IN
 (SELECT h.id FROM memory_capture_handoffs h JOIN memory_capture_sources s ON s.id=h.source_id WHERE s.binding_id=NEW.binding_id AND s.erased);
 UPDATE memory_capture_handoffs SET payload=NULL,request_mac=NULL,observation=NULL WHERE source_id IN
 (SELECT id FROM memory_capture_sources WHERE binding_id=NEW.binding_id AND erased);
 RETURN NEW;
END $$;
CREATE TRIGGER memory_capture_erasure_fence AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_capture_erasure_fence();

CREATE FUNCTION memory_capture_source_restriction() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF (NEW.excluded,NEW.internal,NEW.client_version) IS DISTINCT FROM (OLD.excluded,OLD.internal,OLD.client_version) THEN
  UPDATE memory_capture_admissions SET revoked=true WHERE source_id=NEW.id;
  NEW.fence=NULL;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_capture_source_restriction BEFORE UPDATE ON memory_capture_sources
 FOR EACH ROW EXECUTE FUNCTION memory_capture_source_restriction();
CREATE FUNCTION memory_capture_grant_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW IS DISTINCT FROM OLD THEN
  UPDATE memory_capture_admissions SET revoked=true WHERE source_id IN
   (SELECT id FROM memory_capture_sources WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id);
  UPDATE memory_capture_sources SET fence=NULL WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_capture_grant_changed AFTER UPDATE ON memory_facade_grants
 FOR EACH ROW EXECUTE FUNCTION memory_capture_grant_changed();
