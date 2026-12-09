-- EX-91: transactional invalidation, bounded reconciliation, existing job leases.
-- This cache holds identifiers and aggregate lifecycle state, never source text.
ALTER TABLE memory_embedding_reindexes ADD COLUMN continuous boolean NOT NULL DEFAULT false;
CREATE TABLE memory_embedding_pending (
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 item_id text NOT NULL,
 item_revision bigint NOT NULL,
 state text NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','queued','indexed','excluded','failed','paused')),
 reason text,
 identity_mac text,
 reindex_id uuid REFERENCES memory_embedding_reindexes(id),
 first_pending_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 checked_at timestamptz,
 available_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(binding_id,item_id)
);
CREATE INDEX memory_embedding_pending_due ON memory_embedding_pending(available_at,binding_id,item_id);
CREATE FUNCTION memory_continuous_item_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT NEW.is_latest OR NEW.status<>'active' OR NEW.payload IS NULL THEN
   DELETE FROM memory_embedding_pending WHERE binding_id=NEW.binding_id AND item_id=NEW.id;
 ELSE
   INSERT INTO memory_embedding_pending(binding_id,item_id,item_revision)
   VALUES(NEW.binding_id,NEW.id,NEW.revision)
   ON CONFLICT(binding_id,item_id) DO UPDATE SET available_at=clock_timestamp();
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_continuous_item_changed AFTER INSERT OR UPDATE ON memory_item_versions
 FOR EACH ROW EXECUTE FUNCTION memory_continuous_item_changed();
CREATE FUNCTION memory_continuous_erased() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 DELETE FROM memory_embedding_pending q USING memory_item_versions v
 WHERE v.binding_id=q.binding_id AND v.id=q.item_id AND v.tenant_id=NEW.tenant_id
 AND (v.lineage_id=NEW.lineage_id OR EXISTS(SELECT 1 FROM memory_item_sources s
 WHERE s.tenant_id=v.tenant_id AND s.item_id=v.id AND s.incarnation_id=NEW.source_incarnation));
 RETURN NEW;
END $$;
CREATE TRIGGER memory_continuous_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_continuous_erased();
-- The cache is rebuilt after restore, not exported as durable knowledge.
CREATE INDEX memory_embedding_work_item ON memory_embedding_work(item_id,item_revision);
