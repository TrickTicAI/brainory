-- Content-free operational observations. No queries, items, actors or model output.
CREATE TABLE memory_recall_observations (
 id uuid PRIMARY KEY,
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 deadline_at timestamptz NOT NULL,
 finished_at timestamptz,
 automatic boolean NOT NULL,
 outcome text CHECK (outcome IN ('succeeded','degraded','failed')),
 failure_class text,
 CHECK ((outcome IS NULL) = (finished_at IS NULL))
);
CREATE INDEX memory_recall_observations_day ON memory_recall_observations(binding_id,created_at);

-- Preserve old unknowns; classify every newly terminal receipt, including a
-- cancellation caused by an existing erasure/policy trigger. No content added.
CREATE FUNCTION memory_provider_terminal_class() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.state IN ('failed','cancelled') THEN
  NEW.failure := coalesce(NEW.failure,jsonb_build_object('class',CASE WHEN NEW.state='cancelled' THEN 'cancelled' ELSE 'unknown' END,'subtype','terminal_without_report'));
  NEW.finished_at := coalesce(NEW.finished_at,clock_timestamp());
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_provider_terminal_class BEFORE INSERT OR UPDATE OF state ON memory_provider_usage
 FOR EACH ROW EXECUTE FUNCTION memory_provider_terminal_class();
