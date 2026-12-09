-- EX-CORE-09. Scoped extraction of Metrix 0099 + structural-trust/versioning.
-- Empty target tables do not change the facade's selected authority.
CREATE TABLE memory_item_store_state (
    binding_id uuid PRIMARY KEY REFERENCES memory_facade_bindings(id),
    idempotency_secret uuid NOT NULL DEFAULT gen_random_uuid(),
    fixture_only boolean NOT NULL DEFAULT false,
    policy_epochs bigint[] NOT NULL CHECK (cardinality(policy_epochs)>0),
    permission_revision bigint NOT NULL CHECK (permission_revision>0),
    mode text NOT NULL DEFAULT 'read_only' CHECK (mode IN ('learn','read_only','off')),
    paused boolean NOT NULL DEFAULT false,
    snapshot_revision bigint NOT NULL DEFAULT 1,
    deletion_watermark bigint NOT NULL DEFAULT 0,
    restore_ready boolean NOT NULL DEFAULT false
);
CREATE TABLE memory_item_versions (
    tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id),
    binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
    id text NOT NULL,
    lineage_id uuid NOT NULL,
    revision bigint NOT NULL CHECK(revision>0),
    predecessor_id text,
    successor_id text,
    recorded_from timestamptz NOT NULL,
    recorded_until timestamptz,
    created_at timestamptz NOT NULL,
    is_latest boolean NOT NULL,
    status text NOT NULL CHECK(status IN ('active','archived','expired','superseded','deleted')),
    sensitivity text NOT NULL CHECK(sensitivity IN ('normal','internal','sensitive')),
    entity_id text,
    attribute_key text,
    -- Includes applicability in the truth key: worktree A cannot displace B.
    applicability_key uuid NOT NULL,
    payload jsonb,
    PRIMARY KEY(tenant_id,id),
    UNIQUE(tenant_id,lineage_id,revision),
    CHECK(recorded_until IS NULL OR recorded_until>=recorded_from),
    CHECK(is_latest = (recorded_until IS NULL)),
    FOREIGN KEY(tenant_id,predecessor_id) REFERENCES memory_item_versions(tenant_id,id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY(tenant_id,successor_id) REFERENCES memory_item_versions(tenant_id,id) DEFERRABLE INITIALLY DEFERRED
);
CREATE UNIQUE INDEX memory_item_lineage_head ON memory_item_versions(tenant_id,lineage_id) WHERE is_latest;
CREATE UNIQUE INDEX memory_item_current_truth ON memory_item_versions(tenant_id,binding_id,applicability_key,entity_id,attribute_key)
    WHERE is_latest AND status='active' AND payload IS NOT NULL AND entity_id IS NOT NULL;
CREATE INDEX memory_item_page ON memory_item_versions(binding_id,created_at,id);
CREATE TABLE memory_item_derivations (
    tenant_id uuid NOT NULL,
    child uuid NOT NULL,
    parent uuid NOT NULL,
    CHECK(child<>parent),
    PRIMARY KEY(tenant_id,child,parent)
);
CREATE TABLE memory_item_sources (
    tenant_id uuid NOT NULL,
    item_id text NOT NULL,
    id text NOT NULL,
    incarnation_id uuid NOT NULL,
    payload jsonb,
    PRIMARY KEY(tenant_id,item_id,id),
    FOREIGN KEY(tenant_id,item_id) REFERENCES memory_item_versions(tenant_id,id)
);
CREATE INDEX memory_item_source_incarnation ON memory_item_sources(tenant_id,incarnation_id);
-- Ledger contains only opaque identities. Its independent replication/restore
-- authority is EX-CORE-28; fixture snapshots never contain/overwrite this table.
CREATE TABLE memory_item_erasure_fences (
    tenant_id uuid NOT NULL,
    binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
    job_id uuid NOT NULL,
    ledger_seq bigint NOT NULL CHECK(ledger_seq>0),
    lineage_id uuid NOT NULL,
    source_incarnation uuid,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY(tenant_id,lineage_id,job_id),
    UNIQUE(binding_id,ledger_seq,lineage_id)
);
CREATE TABLE memory_item_receipts (
    binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
    actor_id uuid NOT NULL,
    authority_epoch bigint NOT NULL,
    idempotency_key text NOT NULL,
    request_id uuid NOT NULL,
    receipt_id uuid NOT NULL,
    -- Keyed digest prevents offline content guessing; scrubbed on erasure.
    request_mac text,
    lineage_id uuid NOT NULL,
    result_id text,
    operation text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY(binding_id,actor_id,authority_epoch,idempotency_key)
);
CREATE TABLE memory_item_previews (
    id uuid PRIMARY KEY,
    binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
    actor_id uuid NOT NULL,
    kind text NOT NULL CHECK(kind IN ('applicability','erasure')),
    snapshot_revision bigint NOT NULL,
    fence jsonb NOT NULL,
    -- Opaque random confirmation token, not a content-derived public hash.
    digest uuid NOT NULL,
    payload jsonb,
    expires_at timestamptz NOT NULL DEFAULT clock_timestamp()+interval '10 minutes'
);
CREATE FUNCTION memory_item_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='DELETE' THEN RAISE EXCEPTION 'immutable memory history'; END IF;
    IF NEW IS NOT DISTINCT FROM OLD THEN RETURN NEW; END IF;
    -- Only scrub under an already durable lineage fence. No general bypass flag.
    IF NEW.payload IS NULL AND NEW.entity_id IS NULL AND NEW.attribute_key IS NULL
       AND EXISTS (SELECT 1 FROM memory_item_erasure_fences f
          WHERE f.tenant_id=OLD.tenant_id AND f.lineage_id=OLD.lineage_id)
       AND (to_jsonb(NEW)-ARRAY['payload','entity_id','attribute_key']) =
           (to_jsonb(OLD)-ARRAY['payload','entity_id','attribute_key']) THEN RETURN NEW; END IF;
    -- Close a predecessor exactly once; no content/status rewriting on close.
    IF OLD.recorded_until IS NULL AND NEW.recorded_until IS NOT NULL
       AND NOT NEW.is_latest AND NEW.successor_id IS NOT NULL
       AND (to_jsonb(NEW)-ARRAY['recorded_until','is_latest','successor_id']) =
           (to_jsonb(OLD)-ARRAY['recorded_until','is_latest','successor_id']) THEN RETURN NEW; END IF;
    RAISE EXCEPTION 'immutable memory history';
END $$;
CREATE TRIGGER memory_item_immutable BEFORE UPDATE OR DELETE ON memory_item_versions
    FOR EACH ROW EXECUTE FUNCTION memory_item_immutable();
CREATE FUNCTION memory_item_source_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='UPDATE' AND NEW IS NOT DISTINCT FROM OLD THEN RETURN NEW; END IF;
    IF TG_OP='UPDATE' AND NEW.payload IS NULL
       AND to_jsonb(NEW)-'payload'=to_jsonb(OLD)-'payload'
       AND EXISTS(SELECT 1 FROM memory_item_versions v JOIN memory_item_erasure_fences f
          ON f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id
          WHERE v.tenant_id=OLD.tenant_id AND v.id=OLD.item_id) THEN RETURN NEW; END IF;
    RAISE EXCEPTION 'immutable memory source';
END $$;
CREATE TRIGGER memory_item_source_immutable BEFORE UPDATE OR DELETE ON memory_item_sources
    FOR EACH ROW EXECUTE FUNCTION memory_item_source_immutable();
CREATE FUNCTION memory_item_fence_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE EXCEPTION 'immutable memory fence'; END $$;
CREATE TRIGGER memory_item_fence_immutable BEFORE UPDATE OR DELETE ON memory_item_erasure_fences
    FOR EACH ROW EXECUTE FUNCTION memory_item_fence_immutable();

CREATE TRIGGER memory_item_derivations_immutable BEFORE UPDATE OR DELETE ON memory_item_derivations
    FOR EACH ROW EXECUTE FUNCTION memory_item_fence_immutable();

CREATE TABLE memory_item_erasure_jobs (
    binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
    job_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    ledger_seq bigint NOT NULL,
    preview_id uuid NOT NULL,
    digest uuid NOT NULL,
    selector_mac text NOT NULL,
    lineage_count bigint NOT NULL,
    PRIMARY KEY(binding_id,job_id),
    UNIQUE(binding_id,ledger_seq)
);

CREATE FUNCTION memory_item_monotonic_state() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.snapshot_revision<OLD.snapshot_revision
       OR NEW.deletion_watermark<OLD.deletion_watermark
       OR NEW.permission_revision<OLD.permission_revision
       OR cardinality(NEW.policy_epochs)<>cardinality(OLD.policy_epochs)
       OR EXISTS(SELECT 1 FROM generate_subscripts(OLD.policy_epochs,1) i
                 WHERE NEW.policy_epochs[i]<OLD.policy_epochs[i]) THEN
        RAISE EXCEPTION 'memory fence rollback';
    END IF;
    IF (NEW.mode<>OLD.mode OR NEW.paused<>OLD.paused)
       AND NEW.policy_epochs=OLD.policy_epochs THEN
        RAISE EXCEPTION 'memory policy requires a new epoch';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER memory_item_monotonic_state BEFORE UPDATE ON memory_item_store_state
    FOR EACH ROW EXECUTE FUNCTION memory_item_monotonic_state();
