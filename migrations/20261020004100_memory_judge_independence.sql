-- Add a visible terminal reason. No assignments, judgments or history change.
ALTER TABLE memory_jobs DROP CONSTRAINT memory_jobs_reason_check;
ALTER TABLE memory_jobs ADD CONSTRAINT memory_jobs_reason_check CHECK(reason IN
 ('unavailable','version','retry_exhausted','permanent','policy','cancelled',
  'timeout','transient','invalid_output','refused','outcome_unknown','quota','credentials',
  'judge_is_writer'));
