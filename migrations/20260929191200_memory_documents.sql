-- EX-CORE-15: isolated owned document intake. Originals are never retained.
CREATE TABLE memory_document_exclusions (
 id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
 tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id),
 scope_id uuid NOT NULL,
 source_kind text NOT NULL CHECK (source_kind IN ('path','url')),
 match_kind text NOT NULL CHECK (match_kind IN ('exact','prefix')),
 pattern text NOT NULL CHECK (length(pattern) BETWEEN 1 AND 600),
 UNIQUE(tenant_id,scope_id,source_kind,match_kind,pattern)
);
CREATE TABLE memory_document_sources (
 id uuid PRIMARY KEY,
 tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id),
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL,
 source_mac text NOT NULL CHECK (length(source_mac)=64),
 version_mac text NOT NULL CHECK (length(version_mac)=64),
 lineage uuid NOT NULL,
 incarnation uuid NOT NULL,
 source_kind text NOT NULL CHECK (source_kind IN ('path','url')),
 source_ref text,
 media_type text NOT NULL CHECK (media_type IN ('text','markdown','pdf','html')),
 title text,
 fingerprint text,
 policy_epochs bigint[] NOT NULL,
 deletion_watermark bigint NOT NULL,
 chunk_count integer NOT NULL CHECK (chunk_count BETWEEN 1 AND 300),
 erased boolean NOT NULL DEFAULT false,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE(binding_id,actor_id,version_mac)
);
CREATE INDEX memory_document_source_family ON memory_document_sources(binding_id,actor_id,id);
CREATE TABLE memory_document_handoffs (
 id uuid PRIMARY KEY,
 source_id uuid NOT NULL REFERENCES memory_document_sources(id),
 chunk_index integer NOT NULL,
 char_start integer NOT NULL,
 char_end integer NOT NULL,
 excerpt text,
 excerpt_sha256 text,
 review_policy text NOT NULL DEFAULT 'owner_required' CHECK (review_policy='owner_required'),
 delivery_state text NOT NULL DEFAULT 'queued' CHECK (delivery_state IN ('queued','delivered','failed','erased')),
 safe_failure text,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE(source_id,chunk_index), CHECK (char_end>char_start)
);
CREATE INDEX memory_document_handoffs_source ON memory_document_handoffs(source_id,id);
CREATE TABLE memory_document_handoff_events (
 id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
 source_id uuid NOT NULL REFERENCES memory_document_sources(id),
 handoff_id uuid NOT NULL REFERENCES memory_document_handoffs(id),
 state text NOT NULL CHECK (state IN ('queued','delivered','failed','erased')),
 safe_reason text,
 occurred_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX memory_document_handoff_events_source ON memory_document_handoff_events(source_id,id);
CREATE TABLE memory_document_requests (
 id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL,
 authority_epoch bigint NOT NULL,
 request_key text NOT NULL,
 request_mac text,
 source_id uuid NOT NULL REFERENCES memory_document_sources(id),
 UNIQUE(binding_id,actor_id,authority_epoch,request_key)
);

CREATE FUNCTION memory_document_exclusion_epoch() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE owner uuid; selected uuid;
BEGIN
 IF TG_OP = 'DELETE' THEN
   owner := OLD.tenant_id;
   selected := OLD.scope_id;
 ELSE
   owner := NEW.tenant_id;
   selected := NEW.scope_id;
 END IF;
 UPDATE memory_item_store_state s SET policy_epochs=ARRAY[
   s.policy_epochs[1]+CASE WHEN selected=owner THEN 1 ELSE 0 END,
   s.policy_epochs[2]+CASE WHEN selected=s.binding_id THEN 1 ELSE 0 END,
   s.policy_epochs[3]]
 FROM memory_facade_bindings b WHERE b.id=s.binding_id AND b.account_id=owner
 AND selected IN (owner,s.binding_id);
 IF TG_OP = 'UPDATE' AND (OLD.tenant_id,OLD.scope_id) IS DISTINCT FROM (NEW.tenant_id,NEW.scope_id) THEN
   UPDATE memory_item_store_state s SET policy_epochs=ARRAY[
     s.policy_epochs[1]+CASE WHEN OLD.scope_id=OLD.tenant_id THEN 1 ELSE 0 END,
     s.policy_epochs[2]+CASE WHEN OLD.scope_id=s.binding_id THEN 1 ELSE 0 END,
     s.policy_epochs[3]]
   FROM memory_facade_bindings b WHERE b.id=s.binding_id AND b.account_id=OLD.tenant_id
   AND OLD.scope_id IN (OLD.tenant_id,s.binding_id);
 END IF;
 RETURN NULL;
END $$;
CREATE TRIGGER memory_document_exclusion_epoch AFTER INSERT OR UPDATE OR DELETE ON memory_document_exclusions
 FOR EACH ROW EXECUTE FUNCTION memory_document_exclusion_epoch();

CREATE FUNCTION memory_document_policy_fence() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.policy_epochs IS DISTINCT FROM OLD.policy_epochs OR NEW.paused IS DISTINCT FROM OLD.paused
    OR NEW.mode IS DISTINCT FROM OLD.mode OR NEW.deletion_watermark IS DISTINCT FROM OLD.deletion_watermark THEN
   UPDATE memory_document_handoffs h SET excerpt=NULL,excerpt_sha256=NULL,
     delivery_state='failed',safe_failure='policy_changed'
   FROM memory_document_sources d WHERE h.source_id=d.id AND d.binding_id=NEW.binding_id
     AND h.delivery_state='queued' AND d.policy_epochs IS DISTINCT FROM NEW.policy_epochs;
 END IF;
 RETURN NULL;
END $$;
CREATE TRIGGER memory_document_policy_fence AFTER UPDATE ON memory_item_store_state
 FOR EACH ROW EXECUTE FUNCTION memory_document_policy_fence();

CREATE FUNCTION memory_document_handoff_history() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 INSERT INTO memory_document_handoff_events(source_id,handoff_id,state,safe_reason)
 VALUES(NEW.source_id,NEW.id,NEW.delivery_state,NEW.safe_failure);
 RETURN NULL;
END $$;
CREATE TRIGGER memory_document_handoff_history AFTER INSERT OR UPDATE OF delivery_state ON memory_document_handoffs
 FOR EACH ROW EXECUTE FUNCTION memory_document_handoff_history();

CREATE FUNCTION memory_document_erasure_fence() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_document_sources SET erased=true,source_ref=NULL,title=NULL,fingerprint=NULL
 WHERE binding_id=NEW.binding_id AND (lineage=NEW.lineage_id OR incarnation=NEW.source_incarnation);
 UPDATE memory_document_handoffs h SET excerpt=NULL,excerpt_sha256=NULL,
   delivery_state='erased',safe_failure=NULL
 WHERE h.source_id IN (SELECT id FROM memory_document_sources WHERE binding_id=NEW.binding_id AND erased)
   AND (h.delivery_state<>'erased' OR h.excerpt IS NOT NULL OR h.excerpt_sha256 IS NOT NULL OR h.safe_failure IS NOT NULL);
 UPDATE memory_document_requests SET request_key='erased:'||id::text,request_mac=NULL
 WHERE source_id IN (SELECT id FROM memory_document_sources WHERE binding_id=NEW.binding_id AND erased)
   AND (request_mac IS NOT NULL OR request_key NOT LIKE 'erased:%');
 RETURN NEW;
END $$;
CREATE TRIGGER memory_document_erasure_fence AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_document_erasure_fence();
