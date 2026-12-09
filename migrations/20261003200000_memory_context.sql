-- D5 context copies and bounded non-learning delivery/task-ready evidence.
-- Nothing selects or migrates a production memory authority.
CREATE TABLE memory_context_adapters (
 id uuid PRIMARY KEY, tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id),
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 subject_kind text NOT NULL CHECK(subject_kind IN ('task','board_unit')),
 subject_id text NOT NULL, revision bigint NOT NULL CHECK(revision>0),
 incarnation uuid NOT NULL, lineage uuid NOT NULL, sensitivity text NOT NULL,
 payload jsonb, UNIQUE(binding_id,subject_kind,subject_id)
);
CREATE TABLE memory_context_packs (
 id uuid PRIMARY KEY, pack_id text NOT NULL UNIQUE,
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL, request_key text NOT NULL, request_mac text,
 scope jsonb, fence jsonb, source_revision bigint NOT NULL,
 source_id uuid REFERENCES memory_capture_sources(id), observation_id uuid,
 sources jsonb, lineages uuid[] NOT NULL, incarnations uuid[] NOT NULL,
 payload jsonb, retrieval_id uuid, created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 expires_at timestamptz NOT NULL DEFAULT clock_timestamp()+interval '24 hours',
 UNIQUE(binding_id,actor_id,request_key)
);
CREATE TABLE memory_context_deliveries (
 id uuid PRIMARY KEY, pack_id uuid NOT NULL REFERENCES memory_context_packs(id),
 source_id uuid NOT NULL REFERENCES memory_capture_sources(id), observation_id uuid NOT NULL,
 surface text NOT NULL CHECK(surface IN ('managed_launch','prompt','proactive')),
 sequence bigint NOT NULL CHECK(sequence>=0),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE(pack_id,source_id,surface,sequence)
);
CREATE TABLE memory_context_ready (
 delivery_id uuid PRIMARY KEY REFERENCES memory_context_deliveries(id),
 handoff_id uuid REFERENCES memory_capture_handoffs(id), payload jsonb,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX memory_context_family ON memory_context_packs(binding_id,id);
-- Every retained content-bearing copy is fenced immediately, even before the
-- resumable family erasure runs. Original Git/independent transcripts are external.
CREATE FUNCTION memory_context_erasure_fence() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_context_adapters SET payload=NULL WHERE tenant_id=NEW.tenant_id
 AND (lineage=NEW.lineage_id OR incarnation=NEW.source_incarnation);
 UPDATE memory_context_packs SET payload=NULL,sources=NULL,scope=NULL,fence=NULL,request_mac=NULL
 WHERE binding_id IN (SELECT id FROM memory_facade_bindings WHERE account_id=NEW.tenant_id)
 AND (NEW.lineage_id=ANY(lineages) OR NEW.source_incarnation=ANY(incarnations));
 UPDATE memory_context_ready SET payload=NULL WHERE delivery_id IN
 (SELECT d.id FROM memory_context_deliveries d JOIN memory_context_packs p ON p.id=d.pack_id WHERE p.payload IS NULL);
 RETURN NEW;
END $$;
CREATE TRIGGER memory_context_erasure AFTER INSERT ON memory_item_erasure_fences
FOR EACH ROW EXECUTE FUNCTION memory_context_erasure_fence();
