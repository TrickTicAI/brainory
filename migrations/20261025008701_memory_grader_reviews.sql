-- Owner audit labels are separate, append-only observations. They do not
-- silently overwrite judged.v1 or become calibration labels.
CREATE TABLE memory_grader_reviews (
 id uuid PRIMARY KEY,
 feedback_id uuid NOT NULL REFERENCES memory_feedback(id) ON DELETE CASCADE,
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL,
 verdict text NOT NULL CHECK(verdict IN ('positive','negative','mixed','unknown')),
 recorded_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX memory_grader_reviews_feedback ON memory_grader_reviews(feedback_id,recorded_at);
