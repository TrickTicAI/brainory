-- Owned rerank copies and lineage. No authority, endpoint or trained model is enabled.
CREATE TABLE memory_rerank_exports (
 id uuid PRIMARY KEY, binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 actor_id uuid NOT NULL, rows jsonb, manifest jsonb, context jsonb,
 dataset_sha256 text NOT NULL, lineages uuid[] NOT NULL, incarnations uuid[] NOT NULL,
 state text NOT NULL DEFAULT 'available' CHECK(state IN ('available','invalidated')),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE TABLE memory_rerank_artifacts (
 id uuid PRIMARY KEY, binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 export_id uuid NOT NULL REFERENCES memory_rerank_exports(id),
 model jsonb NOT NULL, weights_sha256 text NOT NULL, files jsonb,
 lineages uuid[] NOT NULL, incarnations uuid[] NOT NULL,
 state text NOT NULL DEFAULT 'ready' CHECK(state IN ('ready','quarantined','retired')),
 reason text, revision bigint NOT NULL DEFAULT 1,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE(binding_id,weights_sha256)
);
CREATE TABLE memory_rerank_evaluations (
 id uuid PRIMARY KEY, binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 artifact_id uuid NOT NULL REFERENCES memory_rerank_artifacts(id),
 fixture_sha256 text NOT NULL, evidence jsonb,
 lineages uuid[] NOT NULL, incarnations uuid[] NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE TABLE memory_rerank_serving (
 binding_id uuid PRIMARY KEY REFERENCES memory_item_store_state(binding_id),
 artifact_id uuid REFERENCES memory_rerank_artifacts(id),
 previous_artifact_id uuid REFERENCES memory_rerank_artifacts(id),
 evaluation_id uuid REFERENCES memory_rerank_evaluations(id),
 revision bigint NOT NULL DEFAULT 0
);
CREATE TABLE memory_rerank_mutations (
 binding_id uuid NOT NULL, actor_id uuid NOT NULL, request_key text NOT NULL,
 request_mac text, response jsonb, receipt_id uuid NOT NULL,
 PRIMARY KEY(binding_id,actor_id,request_key)
);
CREATE TABLE memory_rerank_calibrations (
 id uuid PRIMARY KEY,binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 model jsonb NOT NULL,evidence jsonb NOT NULL,created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE FUNCTION memory_rerank_artifact_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_OP='UPDATE' AND (NEW.id,NEW.binding_id,NEW.export_id,NEW.model,NEW.weights_sha256,NEW.lineages,NEW.incarnations)
 IS DISTINCT FROM (OLD.id,OLD.binding_id,OLD.export_id,OLD.model,OLD.weights_sha256,OLD.lineages,OLD.incarnations)
 THEN RAISE EXCEPTION 'rerank artifact identity is immutable' USING ERRCODE='23514'; END IF;
 IF TG_OP='UPDATE' AND OLD.state<>'ready' AND NEW.state='ready'
 THEN RAISE EXCEPTION 'quarantined artifacts require a new rebuild' USING ERRCODE='23514'; END IF;
 IF NEW.state='ready' AND NOT EXISTS(
 SELECT 1 FROM memory_rerank_exports e WHERE e.id=NEW.export_id AND e.binding_id=NEW.binding_id
 AND e.state='available' AND e.rows IS NOT NULL AND e.lineages=NEW.lineages AND e.incarnations=NEW.incarnations
 AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.binding_id=e.binding_id
 AND (f.lineage_id=ANY(e.lineages) OR f.source_incarnation=ANY(e.incarnations))))
 THEN RAISE EXCEPTION 'rerank training source unavailable' USING ERRCODE='23514'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_rerank_artifact_guard BEFORE INSERT OR UPDATE ON memory_rerank_artifacts
 FOR EACH ROW EXECUTE FUNCTION memory_rerank_artifact_guard();
CREATE FUNCTION memory_rerank_serving_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.artifact_id IS NOT NULL AND NOT EXISTS(
 SELECT 1 FROM memory_rerank_artifacts a JOIN memory_rerank_exports e ON e.id=a.export_id
 JOIN memory_rerank_evaluations v ON v.artifact_id=a.id AND v.binding_id=a.binding_id
 WHERE a.id=NEW.artifact_id AND a.binding_id=NEW.binding_id AND a.state='ready'
 AND e.state='available' AND e.context IS NOT NULL AND v.id=NEW.evaluation_id AND v.evidence IS NOT NULL
 AND v.evidence->>'promotable'='true')
 THEN RAISE EXCEPTION 'rerank serving evidence unavailable' USING ERRCODE='23514'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_rerank_serving_guard BEFORE INSERT OR UPDATE ON memory_rerank_serving
 FOR EACH ROW EXECUTE FUNCTION memory_rerank_serving_guard();
CREATE FUNCTION memory_rerank_invalidate(b uuid, l uuid, i uuid, cause text) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_rerank_exports SET rows=NULL,manifest=NULL,context=NULL,state='invalidated'
 WHERE binding_id=b AND (l IS NULL AND i IS NULL OR l=ANY(lineages) OR i=ANY(incarnations));
 UPDATE memory_rerank_artifacts SET state='quarantined',reason=cause,files=NULL,revision=revision+1
 WHERE binding_id=b AND state='ready' AND (l IS NULL AND i IS NULL OR l=ANY(lineages) OR i=ANY(incarnations));
 UPDATE memory_rerank_evaluations SET evidence=NULL WHERE binding_id=b
 AND (l IS NULL AND i IS NULL OR l=ANY(lineages) OR i=ANY(incarnations));
 UPDATE memory_rerank_serving s SET artifact_id=NULL,previous_artifact_id=NULL,evaluation_id=NULL,revision=s.revision+1
 WHERE s.binding_id=b AND (EXISTS(SELECT 1 FROM memory_rerank_artifacts a WHERE a.id=s.artifact_id AND a.state<>'ready')
 OR EXISTS(SELECT 1 FROM memory_rerank_artifacts a WHERE a.id=s.previous_artifact_id AND a.state<>'ready'));
 UPDATE memory_rerank_mutations SET response=NULL,request_mac=NULL WHERE binding_id=b;
 -- Learned responses depend on training sources as well as recalled candidates.
 UPDATE memory_provider_usage SET response=NULL,request_mac=NULL,state=CASE WHEN state='succeeded' THEN state ELSE 'cancelled' END
 WHERE binding_id=b AND surface='memory.learned_rerank';
 DELETE FROM memory_retrieval_cache WHERE binding_id=b;
END $$;
CREATE FUNCTION memory_rerank_erased() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 PERFORM memory_rerank_invalidate(NEW.binding_id,NEW.lineage_id,NEW.source_incarnation,'source_erased');
 RETURN NEW;
END $$;
CREATE TRIGGER memory_rerank_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_rerank_erased();
CREATE FUNCTION memory_rerank_source_changed() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE b uuid;
BEGIN
 IF TG_TABLE_NAME='memory_item_versions' THEN
   IF TG_OP='INSERT' OR (NEW.is_latest,NEW.status,NEW.payload) IS DISTINCT FROM (OLD.is_latest,OLD.status,OLD.payload) THEN
     PERFORM memory_rerank_invalidate(NEW.binding_id,NEW.lineage_id,NULL,'source_changed');
   END IF;
 ELSE
   IF NEW.payload IS DISTINCT FROM OLD.payload THEN
     FOR b IN SELECT DISTINCT binding_id FROM memory_item_versions WHERE tenant_id=NEW.tenant_id AND id=NEW.item_id LOOP
       PERFORM memory_rerank_invalidate(b,NULL,NEW.incarnation_id,'source_changed');
     END LOOP;
   END IF;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_rerank_item_changed AFTER INSERT OR UPDATE ON memory_item_versions
 FOR EACH ROW EXECUTE FUNCTION memory_rerank_source_changed();
CREATE TRIGGER memory_rerank_source_changed AFTER UPDATE ON memory_item_sources
 FOR EACH ROW EXECUTE FUNCTION memory_rerank_source_changed();
CREATE FUNCTION memory_rerank_policy_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 -- Ordinary pause/Off epochs fence live calls but preserve committed memory.
 -- Current grant, source and egress checks still apply to every later call.
 IF (NEW.permission_revision,NEW.deletion_watermark,NEW.restore_ready)
 IS DISTINCT FROM (OLD.permission_revision,OLD.deletion_watermark,OLD.restore_ready) THEN
   PERFORM memory_rerank_invalidate(NEW.binding_id,NULL,NULL,'policy_changed');
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_rerank_policy_changed AFTER UPDATE ON memory_item_store_state
 FOR EACH ROW EXECUTE FUNCTION memory_rerank_policy_changed();
CREATE FUNCTION memory_rerank_configuration_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 DELETE FROM memory_retrieval_cache WHERE binding_id=coalesce(NEW.binding_id,OLD.binding_id);
 UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=coalesce(NEW.binding_id,OLD.binding_id);
 RETURN NULL;
END $$;
CREATE TRIGGER memory_rerank_assignment_changed AFTER INSERT OR UPDATE OR DELETE ON memory_provider_assignments
 FOR EACH ROW EXECUTE FUNCTION memory_rerank_configuration_changed();
CREATE TRIGGER memory_rerank_serving_changed AFTER INSERT OR UPDATE OR DELETE ON memory_rerank_serving
 FOR EACH ROW EXECUTE FUNCTION memory_rerank_configuration_changed();
CREATE TRIGGER memory_rerank_artifact_changed AFTER INSERT OR UPDATE OR DELETE ON memory_rerank_artifacts
 FOR EACH ROW EXECUTE FUNCTION memory_rerank_configuration_changed();
CREATE TRIGGER memory_rerank_calibration_changed AFTER INSERT OR UPDATE OR DELETE ON memory_rerank_calibrations
 FOR EACH ROW EXECUTE FUNCTION memory_rerank_configuration_changed();
