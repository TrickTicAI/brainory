-- Explicit isolated spaces. No provider, job or authority is activated here.
CREATE TABLE memory_embedding_spaces (
 id uuid PRIMARY KEY,
 binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 assignment_revision bigint NOT NULL CHECK(assignment_revision>0),
 assignment jsonb NOT NULL,
 model_space jsonb NOT NULL,
 state text NOT NULL DEFAULT 'building' CHECK(state IN ('building','ready','retired')),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE(binding_id,assignment_revision),
 UNIQUE(binding_id,model_space)
);
CREATE TABLE memory_embedding_reads (
 binding_id uuid PRIMARY KEY REFERENCES memory_item_store_state(binding_id),
 space_id uuid REFERENCES memory_embedding_spaces(id),
 previous_space_id uuid REFERENCES memory_embedding_spaces(id),
 revision bigint NOT NULL DEFAULT 0
);
CREATE TABLE memory_embedding_previews (
 id uuid PRIMARY KEY,
 binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 actor_id uuid NOT NULL,
 kind text NOT NULL CHECK(kind IN ('backfill','shadow')),
 request jsonb,
 context jsonb,
 digest text,
 response jsonb NOT NULL,
 expires_at timestamptz NOT NULL DEFAULT clock_timestamp()+interval '10 minutes'
);
CREATE TABLE memory_embedding_reindexes (
 id uuid PRIMARY KEY,
 binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 actor_id uuid NOT NULL,
 space_id uuid NOT NULL REFERENCES memory_embedding_spaces(id),
 selection jsonb,
 reference jsonb,
 revision bigint NOT NULL DEFAULT 1,
 state text NOT NULL DEFAULT 'running' CHECK(state IN ('running','paused','ready','needs_refresh','failed')),
 reason text,
 preview_id uuid NOT NULL UNIQUE REFERENCES memory_embedding_previews(id),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE TABLE memory_embedding_work (
 reindex_id uuid NOT NULL REFERENCES memory_embedding_reindexes(id),
 ordinal bigint NOT NULL,
 item_id text,
 item_revision bigint NOT NULL,
 lineage uuid NOT NULL,
 incarnations uuid[] NOT NULL,
 source jsonb,
 state text NOT NULL CHECK(state IN ('pending','queued','indexed','skipped')),
 job_id uuid REFERENCES memory_jobs(id),
 PRIMARY KEY(reindex_id,ordinal)
);
CREATE INDEX memory_embedding_work_lineage ON memory_embedding_work(lineage);
CREATE TABLE memory_embedding_vector_lineage (
 tenant_id uuid NOT NULL,
 item_id text NOT NULL,
 model_space jsonb NOT NULL,
 binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 space_id uuid NOT NULL REFERENCES memory_embedding_spaces(id),
 item_revision bigint NOT NULL,
 lineage uuid NOT NULL,
 incarnations uuid[] NOT NULL,
 applicability jsonb NOT NULL,
 policy_epochs bigint[] NOT NULL,
 permission_revision bigint NOT NULL,
 deletion_watermark bigint NOT NULL,
 PRIMARY KEY(tenant_id,item_id,model_space)
);
CREATE TABLE memory_embedding_shadows (
 id uuid PRIMARY KEY,
 binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 actor_id uuid NOT NULL,
 reindex_id uuid NOT NULL REFERENCES memory_embedding_reindexes(id),
 old_space uuid NOT NULL REFERENCES memory_embedding_spaces(id),
 target_space uuid NOT NULL REFERENCES memory_embedding_spaces(id),
 reference jsonb,
 query text,
 top_k integer NOT NULL CHECK(top_k BETWEEN 1 AND 20),
 phase integer NOT NULL DEFAULT 0 CHECK(phase BETWEEN 0 AND 2),
 old_vector double precision[],
 result jsonb,
 job_id uuid REFERENCES memory_jobs(id),
 revision bigint NOT NULL DEFAULT 1,
 preview_id uuid NOT NULL UNIQUE REFERENCES memory_embedding_previews(id),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 CHECK(octet_length(query)<=8192)
);
CREATE TABLE memory_embedding_mutations (
 binding_id uuid NOT NULL, actor_id uuid NOT NULL, request_key text NOT NULL,
 request_mac text, receipt_id uuid NOT NULL, response jsonb,
 PRIMARY KEY(binding_id,actor_id,request_key)
);

-- Managed space writes require a current, source-qualified lineage adapter.
-- Restoring only a vector/index cannot bypass policy or the independent ledger.
CREATE FUNCTION memory_embedding_vector_gate() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF (NEW.model_space->>'revision' LIKE '%.api-contract.v1' OR EXISTS(SELECT 1 FROM memory_embedding_spaces e WHERE e.model_space=NEW.model_space)) AND NOT EXISTS(
 SELECT 1 FROM memory_embedding_vector_lineage l
 JOIN memory_embedding_spaces e ON e.id=l.space_id AND e.binding_id=l.binding_id AND e.state<>'retired'
 JOIN memory_item_store_state s ON s.binding_id=l.binding_id
 JOIN memory_item_versions v ON v.tenant_id=l.tenant_id AND v.id=l.item_id
 WHERE l.tenant_id=NEW.tenant_id AND l.item_id=NEW.item_id AND l.model_space=NEW.model_space
 AND e.model_space=NEW.model_space AND l.item_revision=NEW.item_revision AND v.revision=NEW.item_revision
 AND v.binding_id=l.binding_id AND v.lineage_id=l.lineage AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL
 AND v.payload->>'review_status'='approved' AND v.payload->>'trust_tier'<>'derived_untrusted'
 AND v.payload->>'deleted_at' IS NULL AND v.payload->>'status'='active'
 AND (v.payload->>'instruction_risk'<>'high' OR v.payload->>'verified_at' IS NOT NULL)
 AND v.payload->'applicability'->>'kind'<>'quarantine'
 AND (v.payload->>'valid_from')::timestamptz<=clock_timestamp()
 AND (v.payload->>'valid_until' IS NULL OR (v.payload->>'valid_until')::timestamptz>clock_timestamp())
 AND (v.payload->>'expires_at' IS NULL OR (v.payload->>'expires_at')::timestamptz>clock_timestamp())
 AND l.applicability=v.payload->'applicability' AND s.restore_ready AND s.fixture_only
 AND (l.policy_epochs,l.permission_revision,l.deletion_watermark)=(s.policy_epochs,s.permission_revision,s.deletion_watermark)
 AND cardinality(l.incarnations)>0
 AND l.incarnations=(SELECT array_agg(src.incarnation_id ORDER BY src.incarnation_id) FROM memory_item_sources src WHERE src.tenant_id=l.tenant_id AND src.item_id=l.item_id)
 AND NOT EXISTS(SELECT 1 FROM unnest(l.incarnations) i WHERE NOT EXISTS(
   SELECT 1 FROM memory_item_sources src WHERE src.tenant_id=l.tenant_id AND src.item_id=l.item_id
   AND src.incarnation_id=i AND src.payload IS NOT NULL AND src.payload->>'deleted_at' IS NULL
   AND coalesce(src.payload->>'revoked','false')<>'true' AND coalesce(src.payload->'metadata'->>'revoked','false')<>'true'))
 AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=l.tenant_id
   AND (f.lineage_id=l.lineage OR f.source_incarnation=ANY(l.incarnations)))
 ) THEN RAISE EXCEPTION 'embedding source or policy unavailable' USING ERRCODE='23514'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_embedding_vector_gate BEFORE INSERT OR UPDATE ON memory_retrieval_vectors
 FOR EACH ROW EXECUTE FUNCTION memory_embedding_vector_gate();

CREATE FUNCTION memory_embedding_erased() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 DELETE FROM memory_retrieval_vectors v USING memory_embedding_vector_lineage l
 WHERE v.tenant_id=l.tenant_id AND v.item_id=l.item_id AND v.model_space=l.model_space
 AND l.binding_id=NEW.binding_id AND (l.lineage=NEW.lineage_id OR NEW.source_incarnation=ANY(l.incarnations));
 DELETE FROM memory_embedding_vector_lineage WHERE binding_id=NEW.binding_id
 AND (lineage=NEW.lineage_id OR NEW.source_incarnation=ANY(incarnations));
 UPDATE memory_embedding_work w SET item_id=NULL,source=NULL,state='skipped' FROM memory_embedding_reindexes r
 WHERE r.id=w.reindex_id AND r.binding_id=NEW.binding_id
 AND (w.lineage=NEW.lineage_id OR NEW.source_incarnation=ANY(w.incarnations));
 UPDATE memory_embedding_previews SET request=NULL,context=NULL,digest=NULL,response='{"state":"invalidated"}' WHERE binding_id=NEW.binding_id;
 UPDATE memory_embedding_shadows SET query=NULL,old_vector=NULL,result=NULL,reference=NULL,revision=revision+1 WHERE binding_id=NEW.binding_id;
 UPDATE memory_embedding_mutations SET response=NULL,request_mac=NULL WHERE binding_id=NEW.binding_id;
 UPDATE memory_embedding_reindexes SET selection=NULL,reference=NULL,state='needs_refresh',reason='source_erased',revision=revision+1 WHERE binding_id=NEW.binding_id;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_embedding_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_embedding_erased();

CREATE FUNCTION memory_embedding_policy_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF (NEW.policy_epochs,NEW.permission_revision,NEW.deletion_watermark,NEW.restore_ready)
 IS DISTINCT FROM (OLD.policy_epochs,OLD.permission_revision,OLD.deletion_watermark,OLD.restore_ready) THEN
 DELETE FROM memory_retrieval_vectors v USING memory_embedding_vector_lineage l
 WHERE v.tenant_id=l.tenant_id AND v.item_id=l.item_id AND v.model_space=l.model_space AND l.binding_id=NEW.binding_id;
 DELETE FROM memory_embedding_vector_lineage WHERE binding_id=NEW.binding_id;
 UPDATE memory_embedding_previews SET request=NULL,context=NULL,digest=NULL WHERE binding_id=NEW.binding_id;
 UPDATE memory_embedding_shadows SET query=NULL,old_vector=NULL,result=NULL,reference=NULL,revision=revision+1 WHERE binding_id=NEW.binding_id;
 UPDATE memory_embedding_mutations SET response=NULL,request_mac=NULL WHERE binding_id=NEW.binding_id;
 END IF;
 IF (NEW.policy_epochs,NEW.permission_revision,NEW.deletion_watermark,NEW.restore_ready,NEW.mode,NEW.paused)
 IS DISTINCT FROM (OLD.policy_epochs,OLD.permission_revision,OLD.deletion_watermark,OLD.restore_ready,OLD.mode,OLD.paused) THEN
 UPDATE memory_embedding_reindexes SET state='needs_refresh',reason='policy_changed',reference=NULL,revision=revision+1 WHERE binding_id=NEW.binding_id;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_embedding_policy_changed AFTER UPDATE ON memory_item_store_state
 FOR EACH ROW EXECUTE FUNCTION memory_embedding_policy_changed();
CREATE FUNCTION memory_embedding_item_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT NEW.is_latest OR NEW.status<>'active' OR NEW.payload IS NULL THEN
 DELETE FROM memory_retrieval_vectors v USING memory_embedding_vector_lineage l
 WHERE v.tenant_id=l.tenant_id AND v.item_id=l.item_id AND v.model_space=l.model_space
 AND l.tenant_id=NEW.tenant_id AND l.lineage=NEW.lineage_id;
 DELETE FROM memory_embedding_vector_lineage WHERE tenant_id=NEW.tenant_id AND lineage=NEW.lineage_id;
 UPDATE memory_embedding_work SET state='skipped' WHERE lineage=NEW.lineage_id AND state IN ('pending','queued');
 END IF;
 IF TG_OP='INSERT' OR NEW.payload IS DISTINCT FROM OLD.payload OR NEW.is_latest IS DISTINCT FROM OLD.is_latest THEN
 UPDATE memory_embedding_shadows SET query=NULL,old_vector=NULL,result=NULL,reference=NULL,revision=revision+1 WHERE binding_id=NEW.binding_id;
 UPDATE memory_embedding_mutations SET response=NULL,request_mac=NULL WHERE binding_id=NEW.binding_id;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_embedding_item_changed AFTER INSERT OR UPDATE ON memory_item_versions
 FOR EACH ROW EXECUTE FUNCTION memory_embedding_item_changed();
CREATE FUNCTION memory_embedding_source_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.payload IS NULL OR NEW.payload->>'deleted_at' IS NOT NULL OR coalesce(NEW.payload->>'revoked','false')='true'
 OR coalesce(NEW.payload->'metadata'->>'revoked','false')='true' THEN
 DELETE FROM memory_retrieval_vectors v USING memory_embedding_vector_lineage l
 WHERE v.tenant_id=l.tenant_id AND v.item_id=l.item_id AND v.model_space=l.model_space
 AND l.tenant_id=NEW.tenant_id AND NEW.incarnation_id=ANY(l.incarnations);
 DELETE FROM memory_embedding_vector_lineage WHERE tenant_id=NEW.tenant_id AND NEW.incarnation_id=ANY(incarnations);
 UPDATE memory_embedding_work SET source=NULL,state='skipped' WHERE NEW.incarnation_id=ANY(incarnations);
 UPDATE memory_embedding_shadows SET query=NULL,old_vector=NULL,result=NULL,reference=NULL,revision=revision+1
 WHERE binding_id IN(SELECT binding_id FROM memory_item_versions WHERE tenant_id=NEW.tenant_id AND id=NEW.item_id);
 UPDATE memory_embedding_mutations SET response=NULL,request_mac=NULL
 WHERE binding_id IN(SELECT binding_id FROM memory_item_versions WHERE tenant_id=NEW.tenant_id AND id=NEW.item_id);
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_embedding_source_changed AFTER UPDATE ON memory_item_sources
 FOR EACH ROW EXECUTE FUNCTION memory_embedding_source_changed();

-- Stable export snapshots include assignment spaces, lineage and checkpoints.
CREATE FUNCTION memory_embedding_copy_changed() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE b uuid;
BEGIN
 IF TG_TABLE_NAME='memory_embedding_work' THEN
   SELECT binding_id INTO b FROM memory_embedding_reindexes WHERE id=coalesce(NEW.reindex_id,OLD.reindex_id);
 ELSE b:=coalesce(NEW.binding_id,OLD.binding_id); END IF;
 UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=b;
 RETURN NULL;
END $$;
CREATE TRIGGER memory_embedding_spaces_changed AFTER INSERT OR UPDATE OR DELETE ON memory_embedding_spaces FOR EACH ROW EXECUTE FUNCTION memory_embedding_copy_changed();
CREATE TRIGGER memory_embedding_reads_changed AFTER INSERT OR UPDATE OR DELETE ON memory_embedding_reads FOR EACH ROW EXECUTE FUNCTION memory_embedding_copy_changed();
CREATE TRIGGER memory_embedding_runs_changed AFTER INSERT OR UPDATE OR DELETE ON memory_embedding_reindexes FOR EACH ROW EXECUTE FUNCTION memory_embedding_copy_changed();
CREATE TRIGGER memory_embedding_work_changed AFTER INSERT OR UPDATE OR DELETE ON memory_embedding_work FOR EACH ROW EXECUTE FUNCTION memory_embedding_copy_changed();
CREATE TRIGGER memory_embedding_lineage_changed AFTER INSERT OR UPDATE OR DELETE ON memory_embedding_vector_lineage FOR EACH ROW EXECUTE FUNCTION memory_embedding_copy_changed();
CREATE TRIGGER memory_embedding_shadows_changed AFTER INSERT OR UPDATE OR DELETE ON memory_embedding_shadows FOR EACH ROW EXECUTE FUNCTION memory_embedding_copy_changed();

CREATE FUNCTION memory_embedding_space_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF (NEW.id,NEW.binding_id,NEW.assignment_revision,NEW.assignment,NEW.model_space)
 IS DISTINCT FROM (OLD.id,OLD.binding_id,OLD.assignment_revision,OLD.assignment,OLD.model_space)
 THEN RAISE EXCEPTION 'embedding space is immutable' USING ERRCODE='23514'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_embedding_space_immutable BEFORE UPDATE ON memory_embedding_spaces FOR EACH ROW EXECUTE FUNCTION memory_embedding_space_immutable();
