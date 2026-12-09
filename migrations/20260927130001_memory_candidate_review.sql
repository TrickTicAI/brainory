-- EX-CORE-10. Empty isolated target tables; no authority switch or source reads.
CREATE TABLE memory_write_admissions (
 id uuid PRIMARY KEY, binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL, credential_id uuid NOT NULL, fence jsonb NOT NULL,
 observation jsonb NOT NULL, sources jsonb NOT NULL, source_incarnations uuid[] NOT NULL,
 auto_promote boolean NOT NULL DEFAULT false,
 excluded boolean NOT NULL DEFAULT false, revoked_at timestamptz,
 expires_at timestamptz NOT NULL
);
CREATE TABLE memory_write_candidates (
 id text PRIMARY KEY, tenant_id uuid NOT NULL, binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL, credential_id uuid NOT NULL, admission_id uuid REFERENCES memory_write_admissions(id),
 revision bigint NOT NULL DEFAULT 1, status text NOT NULL DEFAULT 'pending'
 CHECK(status IN ('pending','deferred','promoted','merged','rejected','erased')),
 sensitivity text NOT NULL, lineages uuid[] NOT NULL, source_incarnations uuid[] NOT NULL,
 target_id text, target_revision bigint, result_id text,
 payload jsonb, created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX memory_write_candidates_binding ON memory_write_candidates(binding_id,id);
CREATE TABLE memory_write_reviews (
 id uuid PRIMARY KEY, candidate_id text NOT NULL REFERENCES memory_write_candidates(id),
 actor_id uuid NOT NULL, action text NOT NULL, payload jsonb,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE TABLE memory_write_approvals (
 id uuid PRIMARY KEY, binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL, credential_id uuid NOT NULL, grant_revision bigint NOT NULL,
 candidate_ids text[] NOT NULL, digest text, fence jsonb NOT NULL, scope jsonb NOT NULL,
 state text NOT NULL CHECK(state IN ('pending','approved','executed','rejected','revoked','expired','stale')),
 revision bigint NOT NULL DEFAULT 1, reviewer_id uuid, payload jsonb,
 expires_at timestamptz NOT NULL, created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE TABLE memory_write_receipts (
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id), actor_id uuid NOT NULL,
 authority_epoch bigint NOT NULL, idempotency_key text NOT NULL,
 receipt_id uuid NOT NULL, request_mac text, candidate_ids text[] NOT NULL,
 payload jsonb, PRIMARY KEY(binding_id,actor_id,authority_epoch,idempotency_key)
);
-- A D1 fence scrubs every D2 copy and revokes the entire affected batch before
-- acknowledgement. The binding state lock serializes this with every write.
CREATE FUNCTION memory_write_fence_copies() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE affected text[];
BEGIN
 SELECT coalesce(array_agg(id),'{}') INTO affected FROM memory_write_candidates
 WHERE tenant_id=NEW.tenant_id AND
 (NEW.lineage_id=ANY(lineages) OR NEW.source_incarnation=ANY(source_incarnations));
 UPDATE memory_write_candidates SET payload=NULL,status='erased',result_id=NULL,revision=revision+1 WHERE id=ANY(affected);
 UPDATE memory_write_reviews SET payload=NULL WHERE candidate_id=ANY(affected);
 UPDATE memory_write_approvals SET payload=NULL,digest=NULL,state='revoked',revision=revision+1
 WHERE candidate_ids && affected;
 UPDATE memory_write_receipts SET payload=NULL,request_mac=NULL WHERE candidate_ids && affected;
 UPDATE memory_write_admissions SET sources='[]',revoked_at=clock_timestamp()
 WHERE NEW.source_incarnation=ANY(source_incarnations) OR id IN (SELECT admission_id FROM memory_write_candidates WHERE id=ANY(affected));
 RETURN NEW;
END $$;
CREATE TRIGGER memory_write_fence_copies AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_write_fence_copies();
CREATE FUNCTION memory_write_evidence_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_OP='UPDATE' AND NEW IS NOT DISTINCT FROM OLD THEN RETURN NEW; END IF;
 IF TG_OP='UPDATE' AND NEW.payload IS NULL AND
 (to_jsonb(NEW)-'payload')=(to_jsonb(OLD)-'payload') AND
 EXISTS(SELECT 1 FROM memory_write_candidates c WHERE c.id=OLD.candidate_id AND c.status='erased') THEN RETURN NEW; END IF;
 RAISE EXCEPTION 'immutable memory review';
END $$;
CREATE TRIGGER memory_write_review_immutable BEFORE UPDATE OR DELETE ON memory_write_reviews
 FOR EACH ROW EXECUTE FUNCTION memory_write_evidence_immutable();

-- Compatibility is a server-issued credential property, never a caller flag.
ALTER TABLE memory_facade_grants ADD COLUMN legacy_memory_v1 boolean NOT NULL DEFAULT false;

CREATE FUNCTION memory_write_candidate_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_OP='DELETE' THEN RAISE EXCEPTION 'immutable memory candidate'; END IF;
 IF NEW.payload IS NOT DISTINCT FROM OLD.payload THEN RETURN NEW; END IF;
 IF NEW.payload IS NULL AND NEW.status='erased' AND EXISTS(
 SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=OLD.tenant_id
 AND (f.lineage_id=ANY(OLD.lineages) OR f.source_incarnation=ANY(OLD.source_incarnations))) THEN RETURN NEW; END IF;
 RAISE EXCEPTION 'immutable memory candidate';
END $$;
CREATE TRIGGER memory_write_candidate_immutable BEFORE UPDATE OR DELETE ON memory_write_candidates
 FOR EACH ROW EXECUTE FUNCTION memory_write_candidate_immutable();
