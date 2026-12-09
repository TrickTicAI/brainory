-- Business applicability extends the existing authority and capture families.
-- Enrollment is evidence, not a second credential or memory corpus.
CREATE TABLE memory_business_enrollments (
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id), actor_id uuid NOT NULL,
 specialist_id uuid NOT NULL REFERENCES specialists(id),
 config_version_id uuid NOT NULL REFERENCES specialist_config_versions(id),
 config_revision bigint NOT NULL CHECK(config_revision>0),
 context_revision bigint NOT NULL CHECK(context_revision>0),
 grant_revision bigint NOT NULL CHECK(grant_revision>0),
 mode text NOT NULL CHECK(mode IN ('learn','read_only','off')),
 capabilities jsonb NOT NULL, native_coverage jsonb NOT NULL, runtime jsonb NOT NULL,
 PRIMARY KEY(binding_id,actor_id)
);
ALTER TABLE memory_capture_sources ALTER COLUMN session_id DROP NOT NULL;
ALTER TABLE memory_capture_sources ALTER COLUMN host_id DROP NOT NULL;
ALTER TABLE memory_capture_sources ALTER COLUMN workspace_id DROP NOT NULL;
ALTER TABLE memory_capture_sources ALTER COLUMN repository_id DROP NOT NULL;
ALTER TABLE memory_capture_sources ADD COLUMN business_applicability jsonb;
ALTER TABLE memory_capture_sources DROP CONSTRAINT memory_capture_sources_agent_check;
ALTER TABLE memory_capture_sources ADD CONSTRAINT memory_capture_source_identity CHECK (
 (source_kind='transcript' AND session_id IS NOT NULL AND host_id IS NOT NULL
  AND workspace_id IS NOT NULL AND repository_id IS NOT NULL
  AND business_applicability IS NULL AND agent IN ('claude','codex','muse')) OR
 (source_kind='business' AND session_id IS NULL AND workspace_id IS NULL
  AND repository_id IS NULL AND business_applicability IS NOT NULL
  AND agent='specialist'));
CREATE UNIQUE INDEX memory_business_source_incarnation ON memory_capture_sources(binding_id,incarnation)
 WHERE source_kind='business';
CREATE FUNCTION memory_business_source_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF (NEW.business_applicability,NEW.excluded,NEW.internal) IS DISTINCT FROM (OLD.business_applicability,OLD.excluded,OLD.internal) THEN
  UPDATE memory_capture_admissions SET revoked=true WHERE source_id=NEW.id;
  UPDATE memory_write_admissions SET revoked_at=clock_timestamp()
   WHERE binding_id=NEW.binding_id AND NEW.incarnation=ANY(source_incarnations);
  NEW.fence=NULL;
 END IF;
 IF NEW.erased THEN NEW.business_applicability='{}'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_business_source_changed BEFORE UPDATE ON memory_capture_sources
 FOR EACH ROW WHEN (OLD.source_kind='business') EXECUTE FUNCTION memory_business_source_changed();
-- Enrollment/config/source changes also invalidate ID-only retrieval caches.
CREATE FUNCTION memory_business_enrollment_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=NEW.binding_id;
 DELETE FROM memory_retrieval_cache WHERE binding_id=NEW.binding_id;
 UPDATE memory_capture_sources SET fence=NULL WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id;
 UPDATE memory_capture_admissions SET revoked=true WHERE source_id IN
  (SELECT id FROM memory_capture_sources WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id);
 UPDATE memory_write_admissions SET revoked_at=clock_timestamp() WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_business_enrollment_changed AFTER INSERT OR UPDATE ON memory_business_enrollments
 FOR EACH ROW EXECUTE FUNCTION memory_business_enrollment_changed();
CREATE FUNCTION memory_business_grant_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW IS DISTINCT FROM OLD AND EXISTS(SELECT 1 FROM memory_business_enrollments WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id) THEN
  UPDATE memory_write_admissions SET revoked_at=clock_timestamp() WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_business_grant_changed AFTER UPDATE ON memory_facade_grants
 FOR EACH ROW EXECUTE FUNCTION memory_business_grant_changed();
