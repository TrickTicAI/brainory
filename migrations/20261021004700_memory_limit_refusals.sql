-- Unsent admissions, aggregated without prompts, models, keys or memory content.
CREATE TABLE memory_provider_limit_refusals (
 tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
 day date NOT NULL,
 surface text NOT NULL,
 reason text NOT NULL CHECK(reason IN ('concurrency','hourly','spend')),
 refusals bigint NOT NULL CHECK(refusals>0),
 PRIMARY KEY(tenant_id,binding_id,day,surface,reason)
);
ALTER TABLE memory_jobs DROP CONSTRAINT memory_jobs_reason_check;
ALTER TABLE memory_jobs ADD CONSTRAINT memory_jobs_reason_check CHECK(reason IN
 ('unavailable','version','retry_exhausted','permanent','policy','cancelled',
  'timeout','transient','invalid_output','refused','outcome_unknown','quota','credentials',
  'judge_is_writer','concurrency'));
ALTER TABLE memory_account_settings_history DROP CONSTRAINT memory_account_settings_history_kind_check;
ALTER TABLE memory_account_settings_history ADD CONSTRAINT memory_account_settings_history_kind_check
 CHECK(kind IN ('account','model','index','worker','limits'));
