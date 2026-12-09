-- Desired owner cutover membership only. The independent operator filesystem
-- head authenticates this projection; none of these rows authorize serving.
CREATE TABLE memory_cutover_publications (
 binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 root_id uuid NOT NULL,
 revision bigint NOT NULL CHECK(revision>0),
 publication_id uuid NOT NULL,
 manifest_sha256 text NOT NULL CHECK(manifest_sha256 ~ '^[0-9a-f]{64}$'),
 manifest jsonb NOT NULL CHECK(jsonb_typeof(manifest)='object'),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(binding_id,revision),
 UNIQUE(root_id,revision),
 UNIQUE(publication_id)
);
CREATE TABLE memory_cutover_rosters (
 binding_id uuid PRIMARY KEY REFERENCES memory_item_store_state(binding_id),
 root_id uuid NOT NULL UNIQUE,
 revision bigint NOT NULL CHECK(revision>0),
 manifest_sha256 text NOT NULL CHECK(manifest_sha256 ~ '^[0-9a-f]{64}$'),
 FOREIGN KEY(binding_id,revision) REFERENCES memory_cutover_publications(binding_id,revision)
);
CREATE TRIGGER memory_cutover_publication_immutable BEFORE UPDATE OR DELETE
 ON memory_cutover_publications FOR EACH ROW EXECUTE FUNCTION memory_item_fence_immutable();
CREATE FUNCTION memory_cutover_roster_monotonic() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.binding_id<>OLD.binding_id OR NEW.root_id<>OLD.root_id
    OR NEW.revision<OLD.revision
    OR (NEW.revision=OLD.revision AND NEW.manifest_sha256<>OLD.manifest_sha256) THEN
  RAISE EXCEPTION 'memory cutover roster identity or revision changed';
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_cutover_roster_monotonic BEFORE UPDATE ON memory_cutover_rosters
 FOR EACH ROW EXECUTE FUNCTION memory_cutover_roster_monotonic();
CREATE TRIGGER memory_cutover_roster_immutable_delete BEFORE DELETE ON memory_cutover_rosters
 FOR EACH ROW EXECUTE FUNCTION memory_item_fence_immutable();
-- The migration owner publishes; runtime/backup roles receive SELECT only at
-- explicit deployment provisioning. No cluster-global role is created here.
REVOKE ALL ON memory_cutover_publications,memory_cutover_rosters FROM PUBLIC;
