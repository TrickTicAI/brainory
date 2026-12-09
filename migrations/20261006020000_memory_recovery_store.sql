-- Inactive local recovery checkpoints and opaque independent-ledger receipts.
-- These rows are NOT independent ledger authority or permission to serve.
CREATE TABLE memory_recovery_state (
 binding_id uuid PRIMARY KEY REFERENCES memory_item_store_state(binding_id),
 identity jsonb NOT NULL CHECK(jsonb_typeof(identity)='object'),
 restore_id uuid NOT NULL,
 inventory_revision bigint NOT NULL CHECK(inventory_revision>0),
 applied_sequence bigint NOT NULL CHECK(applied_sequence>=0),
 applied_digest bytea NOT NULL CHECK(octet_length(applied_digest)=32)
);
CREATE TABLE memory_recovery_receipts (
 binding_id uuid NOT NULL REFERENCES memory_recovery_state(binding_id),
 request_id uuid NOT NULL,
 job_id uuid NOT NULL,
 actor_id uuid NOT NULL,
 grant_revision bigint NOT NULL CHECK(grant_revision>0),
 binding_revision bigint NOT NULL CHECK(binding_revision>0),
 intent_digest bytea NOT NULL CHECK(octet_length(intent_digest)=32),
 prepared_sequence bigint NOT NULL CHECK(prepared_sequence>0),
 prepared_digest bytea NOT NULL CHECK(octet_length(prepared_digest)=32),
 PRIMARY KEY(binding_id,request_id),
 UNIQUE(binding_id,job_id),
 UNIQUE(binding_id,prepared_sequence)
);
CREATE TRIGGER memory_recovery_receipt_immutable BEFORE UPDATE OR DELETE
 ON memory_recovery_receipts FOR EACH ROW EXECUTE FUNCTION memory_item_fence_immutable();
CREATE FUNCTION memory_recovery_state_monotonic() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.binding_id<>OLD.binding_id OR NEW.identity<>OLD.identity
    OR NEW.restore_id<>OLD.restore_id OR NEW.inventory_revision<OLD.inventory_revision
    OR NEW.applied_sequence<OLD.applied_sequence
    OR (NEW.applied_sequence=OLD.applied_sequence AND NEW.applied_digest<>OLD.applied_digest) THEN
  RAISE EXCEPTION 'memory recovery identity or checkpoint changed';
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_recovery_state_monotonic BEFORE UPDATE ON memory_recovery_state
 FOR EACH ROW EXECUTE FUNCTION memory_recovery_state_monotonic();
CREATE TRIGGER memory_recovery_state_immutable_delete BEFORE DELETE ON memory_recovery_state
 FOR EACH ROW EXECUTE FUNCTION memory_item_fence_immutable();
