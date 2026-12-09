-- Inactive operator custody projection. This is not a restore or serving permit.
CREATE TABLE memory_cutover_generations (
 binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 root_id uuid NOT NULL,
 revision bigint NOT NULL CHECK(revision>0),
 restore_generation uuid NOT NULL,
 publication_id uuid NOT NULL,
 manifest_sha256 text NOT NULL CHECK(manifest_sha256 ~ '^[0-9a-f]{64}$'),
 import_pin jsonb NOT NULL CHECK(jsonb_typeof(import_pin)='object'),
 PRIMARY KEY(binding_id,root_id,revision),
 UNIQUE(binding_id,restore_generation)
);
CREATE TRIGGER memory_cutover_generation_immutable BEFORE UPDATE OR DELETE
 ON memory_cutover_generations FOR EACH ROW EXECUTE FUNCTION memory_item_fence_immutable();
CREATE TABLE memory_cutover_current_generation (
 binding_id uuid PRIMARY KEY REFERENCES memory_item_store_state(binding_id),
 root_id uuid NOT NULL,
 revision bigint NOT NULL,
 FOREIGN KEY(binding_id,root_id,revision)
   REFERENCES memory_cutover_generations(binding_id,root_id,revision)
);
CREATE FUNCTION memory_cutover_generation_monotonic() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.binding_id<>OLD.binding_id OR NEW.root_id<>OLD.root_id OR NEW.revision<=OLD.revision THEN
  RAISE EXCEPTION 'cutover generation did not advance';
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_cutover_generation_monotonic BEFORE UPDATE ON memory_cutover_current_generation
 FOR EACH ROW EXECUTE FUNCTION memory_cutover_generation_monotonic();
CREATE TRIGGER memory_cutover_generation_current_immutable_delete BEFORE DELETE ON memory_cutover_current_generation
 FOR EACH ROW EXECUTE FUNCTION memory_item_fence_immutable();
