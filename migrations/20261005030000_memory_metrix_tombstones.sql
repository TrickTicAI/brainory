-- Original Metrix IDs remain fenced across scope bindings and account rebuilds
-- for that source owner. Audit payload/content and hashes are deliberately absent.
CREATE TABLE memory_metrix_tombstones (
 source_owner text NOT NULL, audit_id text NOT NULL,
 scope_type text NOT NULL, scope_id text NOT NULL,
 object_type text NOT NULL CHECK(object_type IN ('memory_item','memory_candidate')),
 object_id text NOT NULL, deleted_at timestamptz NOT NULL,
 PRIMARY KEY(source_owner,audit_id)
);
CREATE INDEX memory_metrix_deleted_identity ON memory_metrix_tombstones(source_owner,object_type,object_id);
CREATE FUNCTION memory_metrix_tombstone_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 RAISE EXCEPTION 'immutable source deletion receipt' USING ERRCODE='23514';
END $$;
CREATE TRIGGER memory_metrix_tombstone_immutable BEFORE UPDATE OR DELETE ON memory_metrix_tombstones
 FOR EACH ROW EXECUTE FUNCTION memory_metrix_tombstone_immutable();
CREATE TRIGGER memory_metrix_tombstone_no_truncate BEFORE TRUNCATE ON memory_metrix_tombstones
 FOR EACH STATEMENT EXECUTE FUNCTION memory_metrix_tombstone_immutable();
CREATE FUNCTION memory_metrix_tombstone_admission() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 PERFORM pg_advisory_xact_lock(hashtextextended('metrix-deletion:'||NEW.source_owner,3403));
 IF EXISTS(SELECT 1 FROM memory_item_versions v JOIN memory_facade_accounts a ON a.id=v.tenant_id
   WHERE a.upstream_owner_id=NEW.source_owner AND NEW.object_type='memory_item' AND v.id=NEW.object_id AND v.payload IS NOT NULL)
 OR EXISTS(SELECT 1 FROM memory_write_candidates c JOIN memory_facade_accounts a ON a.id=c.tenant_id
   WHERE a.upstream_owner_id=NEW.source_owner AND NEW.object_type='memory_candidate' AND c.id=NEW.object_id AND c.payload IS NOT NULL) THEN
  RAISE EXCEPTION 'source deletion requires target erasure first' USING ERRCODE='23514';
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_metrix_tombstone_admission BEFORE INSERT ON memory_metrix_tombstones
 FOR EACH ROW EXECUTE FUNCTION memory_metrix_tombstone_admission();
CREATE FUNCTION memory_metrix_prevent_resurrection() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE kind text; owner_identity text;
BEGIN
 kind=CASE TG_TABLE_NAME WHEN 'memory_item_versions' THEN 'memory_item' ELSE 'memory_candidate' END;
 SELECT upstream_owner_id INTO owner_identity FROM memory_facade_accounts WHERE id=NEW.tenant_id;
 IF NEW.payload IS NOT NULL THEN
  PERFORM pg_advisory_xact_lock(hashtextextended('metrix-deletion:'||owner_identity,3403));
 END IF;
 IF NEW.payload IS NOT NULL AND EXISTS(
  SELECT 1 FROM memory_metrix_tombstones d JOIN memory_facade_accounts a ON a.upstream_owner_id=d.source_owner
  WHERE a.id=NEW.tenant_id AND d.object_type=kind AND d.object_id=NEW.id
 ) THEN
  RAISE EXCEPTION 'source identity was hard deleted' USING ERRCODE='23514';
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_metrix_prevent_item_resurrection BEFORE INSERT OR UPDATE ON memory_item_versions
 FOR EACH ROW EXECUTE FUNCTION memory_metrix_prevent_resurrection();
CREATE TRIGGER memory_metrix_prevent_candidate_resurrection BEFORE INSERT OR UPDATE ON memory_write_candidates
 FOR EACH ROW EXECUTE FUNCTION memory_metrix_prevent_resurrection();
