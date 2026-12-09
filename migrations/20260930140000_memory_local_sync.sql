-- D3 local-source identity, reviewed whole-file admission and content-free receipts.
ALTER TABLE memory_item_previews DROP CONSTRAINT memory_item_previews_kind_check;
ALTER TABLE memory_item_previews ADD CHECK(kind IN ('applicability','erasure','local_resync'));
CREATE TABLE memory_local_roots (
 id uuid PRIMARY KEY,
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL,
 host_id uuid NOT NULL,
 workspace_id uuid NOT NULL,
 observation jsonb NOT NULL,
 directory text NOT NULL,
 workspace_root text NOT NULL,
 directory_file_id text NOT NULL,
 fence jsonb,
 last_seen timestamptz,
 retired boolean NOT NULL DEFAULT false,
 UNIQUE(binding_id,actor_id,host_id,workspace_id,directory)
);
CREATE TABLE memory_local_sources (
 id uuid PRIMARY KEY,
 tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id),
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 root_id uuid NOT NULL REFERENCES memory_local_roots(id),
 source_mac text NOT NULL,
 lineage uuid NOT NULL,
 incarnation uuid NOT NULL,
 path text,
 fingerprint text,
 item_id text,
 revision bigint NOT NULL DEFAULT 0,
 requires_review boolean NOT NULL DEFAULT true,
 user_opt_in boolean NOT NULL DEFAULT false,
 erased boolean NOT NULL DEFAULT false,
 policy_epochs bigint[] NOT NULL,
 deletion_watermark bigint NOT NULL,
 UNIQUE(binding_id,source_mac)
);
CREATE TABLE memory_local_admissions (
 id uuid PRIMARY KEY,
 source_id uuid NOT NULL REFERENCES memory_local_sources(id),
 actor_id uuid NOT NULL,
 fence jsonb NOT NULL,
 observation jsonb NOT NULL,
 reviewed boolean NOT NULL,
 revoked boolean NOT NULL DEFAULT false,
 expires_at timestamptz NOT NULL DEFAULT clock_timestamp()+interval '60 seconds'
);
CREATE TABLE memory_local_receipts (
 id uuid PRIMARY KEY,
 event_sequence bigserial UNIQUE,
 source_id uuid NOT NULL REFERENCES memory_local_sources(id),
 actor_id uuid NOT NULL,
 authority_epoch bigint NOT NULL,
 request_key text NOT NULL,
 request_mac text,
 disposition text NOT NULL CHECK(disposition IN ('created','corrected','unchanged','archived')),
 item_id text,
 source_revision bigint NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE(source_id,actor_id,authority_epoch,request_key)
);
CREATE INDEX memory_local_receipts_source ON memory_local_receipts(source_id,id);
CREATE TABLE memory_local_exclusions (
 id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
 tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id),
 scope_id uuid NOT NULL,
 repository_id uuid,
 workspace_id uuid,
 match_kind text NOT NULL CHECK(match_kind IN ('exact','prefix')),
 pattern text NOT NULL CHECK(length(pattern)>0 AND length(pattern)<=4096)
);
CREATE TRIGGER memory_local_exclusion_epoch AFTER INSERT OR UPDATE OR DELETE ON memory_local_exclusions
 FOR EACH ROW EXECUTE FUNCTION memory_document_exclusion_epoch();

CREATE FUNCTION memory_local_policy_fence() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF (NEW.policy_epochs,NEW.permission_revision,NEW.deletion_watermark,NEW.mode,NEW.paused)
    IS DISTINCT FROM (OLD.policy_epochs,OLD.permission_revision,OLD.deletion_watermark,OLD.mode,OLD.paused) THEN
   UPDATE memory_local_sources SET requires_review=true WHERE binding_id=NEW.binding_id;
   UPDATE memory_local_admissions SET revoked=true WHERE source_id IN
     (SELECT id FROM memory_local_sources WHERE binding_id=NEW.binding_id);
   UPDATE memory_local_roots SET fence=NULL WHERE binding_id=NEW.binding_id;
 END IF;
 RETURN NULL;
END $$;
CREATE TRIGGER memory_local_policy_fence AFTER UPDATE ON memory_item_store_state
 FOR EACH ROW EXECUTE FUNCTION memory_local_policy_fence();

CREATE FUNCTION memory_local_erasure_fence() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_local_sources SET erased=true,path=NULL,fingerprint=NULL,item_id=NULL,requires_review=true,
   deletion_watermark=greatest(deletion_watermark,NEW.ledger_seq)
 WHERE binding_id=NEW.binding_id AND (lineage=NEW.lineage_id OR incarnation=NEW.source_incarnation);
 UPDATE memory_local_admissions SET revoked=true,observation='{}' WHERE source_id IN
   (SELECT id FROM memory_local_sources WHERE binding_id=NEW.binding_id AND erased);
 UPDATE memory_local_receipts SET request_key='erased:'||id::text,request_mac=NULL,item_id=NULL
 WHERE source_id IN (SELECT id FROM memory_local_sources WHERE binding_id=NEW.binding_id AND erased);
 RETURN NEW;
END $$;
CREATE TRIGGER memory_local_erasure_fence AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_local_erasure_fence();
