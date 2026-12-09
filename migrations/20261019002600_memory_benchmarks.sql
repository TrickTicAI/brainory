-- Fixed membership/labels; question text stays in its original erasure-aware
-- receipt. Only aggregate reports cross the API boundary.
CREATE TABLE memory_benchmark_sets (
 id uuid PRIMARY KEY, binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 scope jsonb NOT NULL, created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE TABLE memory_benchmark_cases (
 set_id uuid NOT NULL REFERENCES memory_benchmark_sets(id),
 receipt_id uuid NOT NULL REFERENCES memory_retrieval_receipts(id),
 source_ids text[] NOT NULL,
 PRIMARY KEY(set_id,receipt_id)
);
CREATE TABLE memory_benchmark_labels (
 set_id uuid NOT NULL, receipt_id uuid NOT NULL,
 feedback_id uuid NOT NULL REFERENCES memory_feedback(id),
 item_id text NOT NULL, signal text NOT NULL CHECK(signal IN ('positive','negative','mixed')),
 PRIMARY KEY(set_id,receipt_id,item_id),
 FOREIGN KEY(set_id,receipt_id) REFERENCES memory_benchmark_cases(set_id,receipt_id) ON DELETE CASCADE
);
CREATE TABLE memory_benchmark_runs (
 sequence bigserial PRIMARY KEY, id uuid NOT NULL UNIQUE,
 set_id uuid NOT NULL REFERENCES memory_benchmark_sets(id),
 setting text NOT NULL, report jsonb NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX memory_benchmark_sets_binding ON memory_benchmark_sets(binding_id,created_at DESC);
CREATE INDEX memory_benchmark_runs_set ON memory_benchmark_runs(set_id,sequence DESC);

-- Losing any source removes the entire question, not just its negative label.
-- Reports for the old membership are removed so a reduced set cannot silently
-- compare with the old denominator. Set identity itself remains stable.
CREATE FUNCTION memory_benchmark_case_removed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 DELETE FROM memory_benchmark_runs WHERE set_id=OLD.set_id;
 RETURN OLD;
END $$;
CREATE TRIGGER memory_benchmark_case_removed AFTER DELETE ON memory_benchmark_cases
 FOR EACH ROW EXECUTE FUNCTION memory_benchmark_case_removed();
CREATE FUNCTION memory_benchmark_feedback_removed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_OP='DELETE' OR NEW.excluded THEN
  DELETE FROM memory_benchmark_cases c USING memory_benchmark_labels l
   WHERE l.feedback_id=OLD.id AND c.set_id=l.set_id AND c.receipt_id=l.receipt_id;
 END IF;
 IF TG_OP='DELETE' THEN RETURN OLD; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_benchmark_feedback_removed BEFORE DELETE OR UPDATE OF excluded ON memory_feedback
 FOR EACH ROW EXECUTE FUNCTION memory_benchmark_feedback_removed();
CREATE FUNCTION memory_benchmark_receipt_removed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.invalidated OR NEW.recall_request IS NULL OR NEW.snapshot IS NULL OR NEW.withheld OR NOT NEW.learning_allowed
 OR NEW.recall_request IS DISTINCT FROM OLD.recall_request
 OR NEW.snapshot IS DISTINCT FROM OLD.snapshot THEN
  DELETE FROM memory_benchmark_cases WHERE receipt_id=NEW.id;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_benchmark_receipt_removed AFTER UPDATE ON memory_retrieval_receipts
 FOR EACH ROW EXECUTE FUNCTION memory_benchmark_receipt_removed();
CREATE FUNCTION memory_benchmark_item_removed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.status='deleted' OR NEW.payload IS NULL THEN
  DELETE FROM memory_benchmark_cases c USING memory_benchmark_sets s
   WHERE c.set_id=s.id AND s.binding_id=NEW.binding_id AND EXISTS (
    SELECT 1 FROM memory_item_versions v WHERE v.tenant_id=NEW.tenant_id
      AND v.lineage_id=NEW.lineage_id AND v.id=ANY(c.source_ids));
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_benchmark_item_removed AFTER INSERT OR UPDATE OF status,payload ON memory_item_versions
 FOR EACH ROW EXECUTE FUNCTION memory_benchmark_item_removed();
CREATE FUNCTION memory_benchmark_source_removed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.erased OR NEW.excluded OR NEW.internal THEN
  DELETE FROM memory_benchmark_cases c USING memory_retrieval_receipts r
   WHERE c.receipt_id=r.id AND r.binding_id=NEW.binding_id AND r.session_id=NEW.session_id;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_benchmark_source_removed AFTER UPDATE OF erased,excluded,internal ON memory_capture_sources
 FOR EACH ROW EXECUTE FUNCTION memory_benchmark_source_removed();

CREATE FUNCTION memory_benchmark_erased() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 DELETE FROM memory_benchmark_cases c USING memory_benchmark_sets b
 WHERE c.set_id=b.id AND b.binding_id=NEW.binding_id AND (
   EXISTS(SELECT 1 FROM memory_item_versions v WHERE v.tenant_id=NEW.tenant_id
    AND v.id=ANY(c.source_ids) AND (v.lineage_id=NEW.lineage_id OR EXISTS(
      SELECT 1 FROM memory_item_sources s WHERE s.tenant_id=v.tenant_id AND s.item_id=v.id
      AND s.incarnation_id=NEW.source_incarnation)))
   OR EXISTS(SELECT 1 FROM memory_write_candidates w WHERE w.binding_id=NEW.binding_id
     AND w.id=ANY(c.source_ids) AND (NEW.lineage_id=ANY(w.lineages)
       OR NEW.source_incarnation=ANY(w.source_incarnations)))
   OR EXISTS(SELECT 1 FROM memory_retrieval_receipts r JOIN memory_capture_sources s
     ON s.binding_id=r.binding_id AND s.session_id=r.session_id WHERE r.id=c.receipt_id
     AND (s.lineage=NEW.lineage_id OR s.incarnation=NEW.source_incarnation)));
 RETURN NEW;
END $$;
CREATE TRIGGER memory_benchmark_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_benchmark_erased();
