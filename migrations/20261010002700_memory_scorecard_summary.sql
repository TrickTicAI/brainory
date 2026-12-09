-- Aggregate-only summaries: one immutable result after each daily score snapshot.
CREATE TABLE memory_scorecard_summaries (
 binding_id uuid NOT NULL,
 day date NOT NULL,
 report jsonb NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(binding_id,day),
 FOREIGN KEY(binding_id,day) REFERENCES memory_scorecards(binding_id,day)
);
