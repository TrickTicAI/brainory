CREATE TABLE memory_effect_receipts (
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),actor_id uuid NOT NULL,
 authority_epoch bigint NOT NULL,request_key text NOT NULL,receipt_id uuid NOT NULL UNIQUE,
 digest text,item_ids text[] NOT NULL,payload jsonb,
 PRIMARY KEY(binding_id,actor_id,authority_epoch,request_key)
);
-- EXUSE-41 and usefulness evidence. Unknown and retired labels have no vote.
ALTER TABLE memory_retrieval_receipts
 ADD COLUMN query_cluster text,
 ADD COLUMN query_text text,
 ADD COLUMN recall_request jsonb,
 ADD COLUMN rerank_timeout boolean NOT NULL DEFAULT false,
 ADD COLUMN snapshot jsonb,
 ADD COLUMN session_id uuid,
 ADD COLUMN hook boolean NOT NULL DEFAULT false,
 ADD COLUMN learning_allowed boolean NOT NULL DEFAULT false,
 ADD COLUMN withheld boolean NOT NULL DEFAULT false;
CREATE TABLE memory_feedback (
 id uuid PRIMARY KEY,
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 tenant_id uuid NOT NULL,
 receipt_id uuid NOT NULL REFERENCES memory_retrieval_receipts(id),
 item_id text NOT NULL,
 item_revision bigint NOT NULL,
 source text NOT NULL CHECK(source IN ('explicit.v1','judged.v1','feedback.v1','implicit.v2','repeat_recall.v1','unused_demotion.v1','implicit.v1.retired')),
 signal text NOT NULL CHECK(signal IN ('positive','negative','mixed','unknown')),
 score double precision NOT NULL CHECK(score BETWEEN -1 AND 1),
 actor_id uuid NOT NULL,
 handoff_id uuid REFERENCES memory_capture_handoffs(id),
 model_identity jsonb,
 reason text,
 recorded_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 excluded boolean NOT NULL DEFAULT false,
 FOREIGN KEY(tenant_id,item_id) REFERENCES memory_item_versions(tenant_id,id),
 UNIQUE(receipt_id,item_id,source),
 CHECK((signal='positive' AND score>=0) OR (signal='negative' AND score<=0)
    OR (signal='mixed' AND score BETWEEN -0.5 AND 0.5) OR (signal='unknown' AND score=0))
);
CREATE FUNCTION memory_feedback_weight(source text) RETURNS double precision
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$ SELECT CASE source
 WHEN 'explicit.v1' THEN 8.0 WHEN 'judged.v1' THEN 4.0 WHEN 'feedback.v1' THEN 2.0 WHEN 'implicit.v2' THEN 1.0
 WHEN 'repeat_recall.v1' THEN 0.5 WHEN 'unused_demotion.v1' THEN 0.25 ELSE 0.0 END $$;
CREATE VIEW memory_feedback_eligible AS
 SELECT f.*,r.query_cluster,r.session_id,r.created_at AS injected_at
 FROM memory_feedback f JOIN memory_retrieval_receipts r ON r.id=f.receipt_id AND r.binding_id=f.binding_id
 JOIN memory_item_versions v ON v.tenant_id=f.tenant_id AND v.id=f.item_id AND v.binding_id=f.binding_id
 WHERE NOT f.excluded AND NOT r.invalidated AND r.learning_allowed AND NOT r.withheld
 AND r.purpose='recall' AND f.source<>'implicit.v1.retired' AND v.payload IS NOT NULL
 AND v.status<>'deleted' AND v.revision=f.item_revision
 AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=v.tenant_id AND e.lineage_id=v.lineage_id)
 AND (r.session_id IS NULL OR NOT EXISTS(SELECT 1 FROM memory_capture_sources s
    WHERE s.binding_id=r.binding_id AND s.session_id=r.session_id AND (s.internal OR s.excluded OR s.erased)))
 AND (f.handoff_id IS NULL OR EXISTS(SELECT 1 FROM memory_capture_handoffs h
    JOIN memory_capture_sources s ON s.id=h.source_id WHERE h.id=f.handoff_id
    AND s.binding_id=f.binding_id AND h.payload IS NOT NULL AND NOT s.internal AND NOT s.excluded AND NOT s.erased));
-- Keep independent observations for calibration/history, but only the strongest
-- non-abstaining label on an injection votes in ranking (EXUSE-41 precedence).
CREATE VIEW memory_feedback_votes AS
 SELECT f.* FROM memory_feedback_eligible f WHERE f.signal<>'unknown'
 AND NOT EXISTS(SELECT 1 FROM memory_feedback_eligible stronger
 WHERE stronger.binding_id=f.binding_id AND stronger.receipt_id=f.receipt_id
 AND stronger.item_id=f.item_id AND stronger.signal<>'unknown'
 AND memory_feedback_weight(stronger.source)>memory_feedback_weight(f.source));
CREATE VIEW memory_feedback_scores AS
 WITH source_votes AS (SELECT binding_id,item_id,source,avg(score) AS score,memory_feedback_weight(source) AS weight,
 bool_or(signal IN ('positive','negative')) AS decisive
 FROM memory_feedback_votes GROUP BY binding_id,item_id,source)
 SELECT binding_id,item_id,sum(score*weight)/nullif(sum(weight),0) AS score,
 bool_or(source IN ('explicit.v1','judged.v1') AND decisive) AS authoritative
 FROM source_votes GROUP BY binding_id,item_id;
CREATE VIEW memory_feedback_misses AS
 SELECT binding_id,item_id,query_cluster,count(DISTINCT receipt_id) AS negatives,max(recorded_at) AS last_negative_at
 FROM memory_feedback_votes WHERE source='judged.v1' AND signal='negative' AND query_cluster IS NOT NULL
 GROUP BY binding_id,item_id,query_cluster;
CREATE INDEX memory_feedback_lookup ON memory_feedback(binding_id,item_id,source,recorded_at);
CREATE TABLE memory_maintenance_evidence (
 id uuid PRIMARY KEY, binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 item_id text NOT NULL, item_revision bigint NOT NULL, action text NOT NULL,
 evidence jsonb NOT NULL, created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE(binding_id,item_id,item_revision,action)
);
CREATE TABLE memory_implicit_calibrations (
 id uuid PRIMARY KEY, binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 policy_version text NOT NULL, report jsonb NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE FUNCTION memory_feedback_erasure() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_effect_receipts r SET digest=NULL,payload=NULL,item_ids='{}' WHERE r.binding_id=NEW.binding_id
 AND EXISTS(SELECT 1 FROM memory_item_versions v WHERE v.tenant_id=NEW.tenant_id AND v.lineage_id=NEW.lineage_id AND v.id=ANY(r.item_ids));
 DELETE FROM memory_feedback f USING memory_item_versions v WHERE f.tenant_id=v.tenant_id AND f.item_id=v.id
 AND v.tenant_id=NEW.tenant_id AND v.lineage_id=NEW.lineage_id;
 UPDATE memory_retrieval_receipts SET query_text=NULL,recall_request=NULL,snapshot=NULL,query_cluster=NULL
 WHERE binding_id=NEW.binding_id AND invalidated;
 DELETE FROM memory_feedback f USING memory_capture_handoffs h,memory_capture_sources s
 WHERE f.handoff_id=h.id AND h.source_id=s.id AND s.binding_id=NEW.binding_id
 AND (s.incarnation=NEW.source_incarnation OR s.lineage=NEW.lineage_id);
 DELETE FROM memory_retrieval_cache WHERE binding_id=NEW.binding_id;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_usefulness_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_feedback_erasure();
-- Late source exclusion immediately invalidates cached aggregates/ranking.
CREATE FUNCTION memory_feedback_source_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.erased OR NEW.internal OR NEW.excluded THEN
  UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=NEW.binding_id;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_feedback_source_changed AFTER UPDATE OF erased,internal,excluded ON memory_capture_sources
 FOR EACH ROW EXECUTE FUNCTION memory_feedback_source_changed();
-- The final handoff wakes the judging queue immediately. Only an explicitly
-- composed judge consumes it; absent models keep visible pending work.
CREATE TABLE memory_feedback_judge_queue (
 handoff_id uuid NOT NULL REFERENCES memory_capture_handoffs(id),
 receipt_id uuid NOT NULL REFERENCES memory_retrieval_receipts(id),
 item_id text NOT NULL,item_revision bigint NOT NULL,binding_id uuid NOT NULL,
 state text NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','submitted','completed')),
 request_key uuid,job_id uuid,created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(handoff_id,receipt_id,item_id)
);
CREATE INDEX memory_feedback_judge_pending ON memory_feedback_judge_queue(binding_id,created_at) WHERE state='pending';
