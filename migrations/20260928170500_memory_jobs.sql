-- Memory-only runtime. No terminal pool/queue and no authority activation.
CREATE TABLE memory_job_limits (
 singleton boolean PRIMARY KEY DEFAULT true CHECK(singleton),
 max_pending integer NOT NULL CHECK(max_pending BETWEEN 1 AND 10000),
 concurrency integer NOT NULL CHECK(concurrency BETWEEN 1 AND 16)
);
INSERT INTO memory_job_limits VALUES(true,256,4);
CREATE TABLE memory_jobs (
 id uuid PRIMARY KEY,
 binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 actor_id uuid NOT NULL,
 kind text NOT NULL,
 version integer NOT NULL,
 request_key uuid NOT NULL,
 request_mac text,
 reference jsonb,
 payload jsonb,
 lineages uuid[] NOT NULL,
 incarnations uuid[] NOT NULL,
 state text NOT NULL CHECK(state IN ('queued','running','succeeded','failed','cancelled')),
 reason text CHECK(reason IN ('unavailable','version','retry_exhausted','permanent','policy','cancelled','timeout','transient')),
 revision bigint NOT NULL DEFAULT 1,
 attempts integer NOT NULL DEFAULT 0,
 max_attempts integer NOT NULL DEFAULT 5 CHECK(max_attempts BETWEEN 1 AND 10),
 checkpoint bigint NOT NULL DEFAULT 0 CHECK(checkpoint>=0),
 lease uuid,
 lease_until timestamptz,
 available_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 dispatched boolean NOT NULL DEFAULT false,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE(binding_id,actor_id,request_key),
 CHECK(octet_length(payload::text)<=65536),
 CHECK(octet_length(reference::text)<=65536)
);
CREATE INDEX memory_jobs_due ON memory_jobs(available_at,id) WHERE state IN ('queued','running');
CREATE INDEX memory_jobs_binding ON memory_jobs(binding_id);
CREATE TABLE memory_job_effects (
 job_id uuid NOT NULL REFERENCES memory_jobs(id),
 checkpoint bigint NOT NULL,
 effect_id uuid NOT NULL UNIQUE,
 state text NOT NULL CHECK(state IN ('dispatching','acknowledged')),
 PRIMARY KEY(job_id,checkpoint)
);
-- Non-content progress outbox: downstream consumers deduplicate event_id.
CREATE TABLE memory_job_events (
 event_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
 job_id uuid NOT NULL REFERENCES memory_jobs(id),
 revision bigint NOT NULL,
 state text NOT NULL,
 reason text,
 checkpoint bigint NOT NULL,
 delivered_at timestamptz,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE(job_id,revision)
);
CREATE INDEX memory_job_events_pending ON memory_job_events(created_at,event_id) WHERE delivered_at IS NULL;
CREATE FUNCTION memory_job_progress() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 INSERT INTO memory_job_events(job_id,revision,state,reason,checkpoint)
 VALUES(NEW.id,NEW.revision,NEW.state,NEW.reason,NEW.checkpoint);
 RETURN NEW;
END $$;
-- AFTER avoids a forward FK on initial insert; update revision is separate.
CREATE FUNCTION memory_job_revision() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN NEW.revision=OLD.revision+1; NEW.updated_at=clock_timestamp(); RETURN NEW; END $$;
CREATE TRIGGER memory_job_revision BEFORE UPDATE ON memory_jobs FOR EACH ROW EXECUTE FUNCTION memory_job_revision();
CREATE TRIGGER memory_job_progress AFTER INSERT OR UPDATE ON memory_jobs FOR EACH ROW EXECUTE FUNCTION memory_job_progress();
CREATE FUNCTION memory_jobs_policy_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF (NEW.policy_epochs,NEW.permission_revision,NEW.mode,NEW.paused,NEW.deletion_watermark,NEW.restore_ready)
 IS DISTINCT FROM (OLD.policy_epochs,OLD.permission_revision,OLD.mode,OLD.paused,OLD.deletion_watermark,OLD.restore_ready) THEN
 UPDATE memory_jobs SET state='cancelled',reason='policy',payload=NULL,reference=NULL,request_mac=NULL,lease=NULL,lease_until=NULL
 WHERE binding_id=NEW.binding_id AND state IN ('queued','running','failed');
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_jobs_policy_changed AFTER UPDATE ON memory_item_store_state FOR EACH ROW EXECUTE FUNCTION memory_jobs_policy_changed();
CREATE FUNCTION memory_jobs_grant_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_jobs SET state='cancelled',reason='policy',payload=NULL,reference=NULL,request_mac=NULL,lease=NULL,lease_until=NULL
 WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id AND state IN ('queued','running','failed');
 RETURN NEW;
END $$;
CREATE TRIGGER memory_jobs_grant_changed AFTER UPDATE ON memory_facade_grants FOR EACH ROW EXECUTE FUNCTION memory_jobs_grant_changed();
CREATE FUNCTION memory_jobs_erased() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_jobs SET state=CASE WHEN state='succeeded' THEN state ELSE 'cancelled' END,reason='policy',payload=NULL,reference=NULL,request_mac=NULL,lease=NULL,lease_until=NULL
 WHERE binding_id=NEW.binding_id AND (NEW.lineage_id=ANY(lineages) OR NEW.source_incarnation=ANY(incarnations));
 RETURN NEW;
END $$;
CREATE TRIGGER memory_jobs_erased AFTER INSERT ON memory_item_erasure_fences FOR EACH ROW EXECUTE FUNCTION memory_jobs_erased();
-- Future provider cards populate only explicitly approved assignments. Saving
-- a key alone does not enable dispatch. Any revision change cancels old work.
CREATE TABLE memory_job_egress (
 binding_id uuid PRIMARY KEY REFERENCES memory_item_store_state(binding_id),
 revision bigint NOT NULL DEFAULT 1,
 model_allowed boolean NOT NULL DEFAULT false,
 cloud_allowed boolean NOT NULL DEFAULT false
);
CREATE FUNCTION memory_jobs_binding_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_jobs SET state='cancelled',reason='policy',payload=NULL,reference=NULL,request_mac=NULL,lease=NULL,lease_until=NULL
 WHERE binding_id=NEW.id AND state IN ('queued','running','failed');
 RETURN NEW;
END $$;
CREATE TRIGGER memory_jobs_binding_changed AFTER UPDATE ON memory_facade_bindings FOR EACH ROW EXECUTE FUNCTION memory_jobs_binding_changed();
CREATE FUNCTION memory_jobs_authority_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_jobs j SET state='cancelled',reason='policy',payload=NULL,reference=NULL,request_mac=NULL,lease=NULL,lease_until=NULL
 FROM memory_facade_bindings b JOIN memory_facade_accounts a ON a.id=b.account_id
 WHERE j.binding_id=b.id AND (a.id=NEW.id OR a.authority_id=NEW.id) AND j.state IN ('queued','running','failed');
 RETURN NEW;
END $$;
CREATE TRIGGER memory_jobs_account_changed AFTER UPDATE ON memory_facade_accounts FOR EACH ROW EXECUTE FUNCTION memory_jobs_authority_changed();
CREATE TRIGGER memory_jobs_authority_changed AFTER UPDATE ON memory_facade_authorities FOR EACH ROW EXECUTE FUNCTION memory_jobs_authority_changed();
CREATE FUNCTION memory_jobs_egress_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 NEW.revision=OLD.revision+1;
 UPDATE memory_jobs SET state='cancelled',reason='policy',payload=NULL,reference=NULL,request_mac=NULL,lease=NULL,lease_until=NULL
 WHERE binding_id=OLD.binding_id AND state IN ('queued','running','failed');
 RETURN NEW;
END $$;
CREATE TRIGGER memory_jobs_egress_changed BEFORE UPDATE ON memory_job_egress FOR EACH ROW EXECUTE FUNCTION memory_jobs_egress_changed();
-- Source replacements, forgetting and erasure cannot leave failed payloads
-- parked for a later explicit retry. An active handler's lease is fenced too.
CREATE FUNCTION memory_jobs_item_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.status='deleted' OR NEW.payload IS NULL OR NOT NEW.is_latest THEN
 UPDATE memory_jobs SET state='cancelled',reason='policy',payload=NULL,reference=NULL,request_mac=NULL,lease=NULL,lease_until=NULL
 WHERE binding_id=NEW.binding_id AND NEW.lineage_id=ANY(lineages) AND state IN ('queued','running','failed');
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_jobs_item_changed AFTER INSERT OR UPDATE ON memory_item_versions FOR EACH ROW EXECUTE FUNCTION memory_jobs_item_changed();
