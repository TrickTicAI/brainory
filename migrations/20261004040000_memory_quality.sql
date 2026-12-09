ALTER TABLE memory_facade_bindings ADD COLUMN registered_at timestamptz NOT NULL DEFAULT clock_timestamp();
ALTER TABLE memory_capture_sources ADD COLUMN registered_at timestamptz NOT NULL DEFAULT clock_timestamp();
CREATE TABLE memory_quality_runs (
 id uuid PRIMARY KEY, binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 kind text NOT NULL CHECK(kind IN ('live_v1','promotion_audit','thresholds','pulse','causal_ab')),
 day date NOT NULL, state text NOT NULL, report jsonb NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(), UNIQUE(binding_id,kind,day)
);
CREATE TABLE memory_quality_schedules (
 generation bigint NOT NULL DEFAULT 0,
 binding_id uuid PRIMARY KEY REFERENCES memory_facade_bindings(id),
 scope jsonb NOT NULL, fence jsonb NOT NULL, enabled boolean NOT NULL DEFAULT false,
 interval_seconds bigint NOT NULL DEFAULT 86400 CHECK(interval_seconds BETWEEN 300 AND 604800),
 next_at timestamptz NOT NULL DEFAULT clock_timestamp(), last_state text NOT NULL DEFAULT 'pending'
);
CREATE TABLE memory_quality_cases (
 id uuid NOT NULL, revision bigint NOT NULL, binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL, source_receipt uuid NOT NULL REFERENCES memory_retrieval_receipts(id),
 query jsonb, snapshot jsonb, expected_ids text[] NOT NULL, expected_abstention boolean NOT NULL,
 source_ids text[] NOT NULL, review_note text, created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(id,revision), CHECK((expected_abstention AND cardinality(expected_ids)=0) OR (NOT expected_abstention AND cardinality(expected_ids)>0))
);
CREATE TABLE memory_quality_case_replays (
 id uuid PRIMARY KEY, case_id uuid NOT NULL, case_revision bigint NOT NULL,
 report jsonb, created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 FOREIGN KEY(case_id,case_revision) REFERENCES memory_quality_cases(id,revision)
);
CREATE TABLE memory_scorecards (
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id), day date NOT NULL,
 definitions_version text NOT NULL, source text NOT NULL CHECK(source IN ('computed','manual_baseline')),
 inputs jsonb, scores jsonb NOT NULL, created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(binding_id,day)
);
CREATE TABLE memory_quality_alarms (
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id), code text NOT NULL,
 active boolean NOT NULL, first_seen timestamptz NOT NULL DEFAULT clock_timestamp(),
 changed_at timestamptz NOT NULL DEFAULT clock_timestamp(), PRIMARY KEY(binding_id,code)
);
CREATE FUNCTION memory_quality_erasure() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_quality_cases c SET query=NULL,snapshot=NULL,review_note=NULL,expected_ids='{}',expected_abstention=true,source_ids='{}'
 WHERE c.binding_id=NEW.binding_id AND EXISTS(SELECT 1 FROM memory_item_versions v
 WHERE v.tenant_id=NEW.tenant_id AND v.lineage_id=NEW.lineage_id AND v.id=ANY(c.source_ids));
 UPDATE memory_quality_case_replays r SET report=NULL WHERE EXISTS(SELECT 1 FROM memory_quality_cases c
 WHERE c.id=r.case_id AND c.revision=r.case_revision AND c.binding_id=NEW.binding_id AND c.query IS NULL);
 RETURN NEW;
END $$;
CREATE TRIGGER memory_quality_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_quality_erasure();

CREATE TABLE memory_quality_alarm_events (
 id bigserial PRIMARY KEY,binding_id uuid NOT NULL,code text NOT NULL,active boolean NOT NULL,
 first_seen timestamptz NOT NULL,changed_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE FUNCTION memory_quality_alarm_history() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_OP='INSERT' OR NEW.active IS DISTINCT FROM OLD.active THEN
  INSERT INTO memory_quality_alarm_events(binding_id,code,active,first_seen) VALUES(NEW.binding_id,NEW.code,NEW.active,NEW.first_seen);
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_quality_alarm_history AFTER INSERT OR UPDATE ON memory_quality_alarms FOR EACH ROW EXECUTE FUNCTION memory_quality_alarm_history();
