-- A revoked/deleted item source must scrub owned model/job copies immediately,
-- including failed jobs that could otherwise be explicitly retried later.
ALTER TABLE memory_provider_usage ADD COLUMN generation_mode text;
ALTER TABLE memory_provider_usage ADD COLUMN job_id uuid;
ALTER TABLE memory_provider_usage ADD COLUMN external_retention text;
ALTER TABLE memory_jobs DROP CONSTRAINT memory_jobs_reason_check;
ALTER TABLE memory_jobs ADD CONSTRAINT memory_jobs_reason_check CHECK(reason IN
 ('unavailable','version','retry_exhausted','permanent','policy','cancelled',
  'timeout','transient','invalid_output','refused','outcome_unknown','quota','credentials'));
CREATE FUNCTION memory_generation_source_changed() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE unavailable boolean;
BEGIN
 IF TG_OP='DELETE' THEN
  unavailable=true;
 ELSE
  unavailable=NEW.payload IS NULL
   OR coalesce(NEW.payload->>'revoked','false')='true'
   OR coalesce(NEW.payload->'metadata'->>'revoked','false')='true'
   OR NEW.payload->>'deleted_at' IS NOT NULL
   OR NEW.incarnation_id IS DISTINCT FROM OLD.incarnation_id;
 END IF;
 IF unavailable THEN
  UPDATE memory_provider_usage SET response=NULL,request_mac=NULL,
   state=CASE WHEN state='succeeded' THEN state ELSE 'cancelled' END
   WHERE tenant_id=OLD.tenant_id AND OLD.incarnation_id=ANY(incarnations);
  UPDATE memory_jobs SET payload=NULL,reference=NULL,request_mac=NULL,
   state=CASE WHEN state='succeeded' THEN state ELSE 'cancelled' END,
   reason=CASE WHEN state='succeeded' THEN reason ELSE 'policy' END,
   lease=NULL,lease_until=NULL
   WHERE binding_id IN (SELECT id FROM memory_facade_bindings WHERE account_id=OLD.tenant_id)
   AND OLD.incarnation_id=ANY(incarnations);
 END IF;
 IF TG_OP='DELETE' THEN RETURN OLD; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_generation_source_changed AFTER UPDATE OR DELETE ON memory_item_sources
 FOR EACH ROW EXECUTE FUNCTION memory_generation_source_changed();
