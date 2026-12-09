-- EX-101: explicit, tested account backup; no existing assignment is changed.
CREATE TABLE memory_generation_backups (
 tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id),
 surface text NOT NULL CHECK(surface IN ('memory.distill','memory.distill_quality_judge','memory.usefulness_judge','memory.auto_promotion_audit_judge')),
 revision bigint NOT NULL DEFAULT 1,
 enabled boolean NOT NULL DEFAULT false,
 primary_model jsonb NOT NULL,
 backup_model jsonb NOT NULL,
 updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(tenant_id,surface)
);
ALTER TABLE memory_background_accounts ADD COLUMN reason text CHECK(reason IN ('quota','provider_outage'));
ALTER TABLE memory_jobs DROP CONSTRAINT memory_jobs_reason_check;
ALTER TABLE memory_jobs ADD CONSTRAINT memory_jobs_reason_check CHECK(reason IN
 ('unavailable','version','retry_exhausted','permanent','policy','cancelled',
  'timeout','transient','invalid_output','refused','outcome_unknown','quota','credentials',
  'judge_is_writer','concurrency','provider_outage'));
ALTER TABLE memory_provider_usage ADD COLUMN routing jsonb;
-- Scheduling remains a hint; dispatch elects recovery probes atomically.
CREATE FUNCTION memory_generation_paused(tenant uuid,model jsonb)
RETURNS boolean LANGUAGE sql STABLE AS $$
 SELECT EXISTS(SELECT 1 FROM memory_background_accounts p
 LEFT JOIN memory_provider_account_credentials c ON c.tenant_id=p.tenant_id AND c.provider=p.provider
 WHERE p.tenant_id=tenant AND model->>'provider'=ANY(p.adapters)
 AND p.credential_revision=coalesce(c.revision,0)
 AND (p.paused_until>now() OR p.probe_until>now()))
$$;
CREATE OR REPLACE FUNCTION memory_background_limited(binding uuid,kind text,checkpoint bigint DEFAULT 0,job uuid DEFAULT NULL)
RETURNS boolean LANGUAGE sql STABLE AS $$
 SELECT EXISTS(
 SELECT 1 FROM memory_provider_assignments m JOIN memory_facade_bindings b ON b.id=m.binding_id
 LEFT JOIN memory_generation_backups f ON f.tenant_id=b.account_id AND f.surface=m.surface
   AND f.enabled AND f.primary_model=m.active->'selection'
 WHERE m.binding_id=binding AND m.surface=memory_background_surface(kind,checkpoint,job)
 AND memory_generation_paused(b.account_id,m.active->'selection')
 AND (f.backup_model IS NULL OR memory_generation_paused(b.account_id,f.backup_model))
 ) OR (kind='memory.usefulness_judge' AND EXISTS(
 SELECT 1 FROM memory_facade_bindings b WHERE b.id=binding AND memory_usefulness_limited(b.account_id)))
$$;
