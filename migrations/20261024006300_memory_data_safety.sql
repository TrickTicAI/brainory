-- EX-63: backups with proven restores, and the owner's export and erase.
-- Backup settings are per account; the archive itself is the whole memory
-- database, so only an install's single account may configure or run one.
-- No secret is stored in clear: the WebDAV app password is sealed by the
-- same custody key as model keys and is never returned.
CREATE TABLE memory_backup_settings (
 tenant_id uuid PRIMARY KEY REFERENCES memory_facade_accounts(id),
 revision bigint NOT NULL CHECK(revision>0),
 enabled boolean NOT NULL,
 interval_seconds integer NOT NULL CHECK(interval_seconds BETWEEN 3600 AND 604800),
 retention_count integer NOT NULL CHECK(retention_count BETWEEN 1 AND 365),
 verify_restore boolean NOT NULL,
 -- {base_url, username, backup_path, enabled}; never a password.
 nextcloud jsonb CHECK(nextcloud IS NULL OR NOT nextcloud ?| ARRAY['app_password','password']),
 credential_id uuid,
 credential_revision bigint,
 credential_sealed bytea,
 connection_check jsonb,
 updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 CHECK((credential_sealed IS NULL)=(credential_id IS NULL) AND (credential_id IS NULL)=(credential_revision IS NULL))
);
CREATE TABLE memory_backup_runs (
 id uuid PRIMARY KEY,
 tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id),
 trigger text NOT NULL CHECK(trigger IN ('schedule','manual','recorded')),
 backup_kind text NOT NULL DEFAULT 'database' CHECK(backup_kind='database'),
 status text NOT NULL CHECK(status IN ('queued','running','succeeded','failed')),
 -- An operator script manifest to verify and record (trigger 'recorded').
 manifest_name text CHECK(manifest_name IS NULL OR manifest_name ~ '^memory-[0-9TZ]+-[0-9a-f]{32}\.json$'),
 archive_name text,
 byte_count bigint CHECK(byte_count IS NULL OR byte_count>=0),
 archive_digest text CHECK(archive_digest IS NULL OR archive_digest ~ '^[0-9a-f]{64}$'),
 -- Row counts taken inside the dump's own snapshot; a restore must match them.
 table_counts jsonb,
 migration_head bigint,
 stages jsonb NOT NULL DEFAULT '[]',
 failure_code text,
 offsite boolean NOT NULL DEFAULT false,
 attempt integer NOT NULL DEFAULT 0,
 not_before timestamptz NOT NULL DEFAULT clock_timestamp(),
 lease_until timestamptz,
 restore_status text CHECK(restore_status IN ('queued','running','verified','failed')),
 restore_attempt integer NOT NULL DEFAULT 0,
 restore_lease_until timestamptz,
 restore_failure_code text,
 restore_checks jsonb,
 restore_verified_at timestamptz,
 verified_archive_digest text CHECK(verified_archive_digest IS NULL OR verified_archive_digest ~ '^[0-9a-f]{64}$'),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 started_at timestamptz,
 finished_at timestamptz,
 -- Set when retention removed the archive; the history row stays.
 expired_at timestamptz,
 -- A proof is only ever of the exact bytes that were recorded.
 CHECK(verified_archive_digest IS NULL OR verified_archive_digest=archive_digest)
);
CREATE INDEX memory_backup_runs_history ON memory_backup_runs(tenant_id,created_at DESC);
CREATE INDEX memory_backup_runs_queue ON memory_backup_runs(status,not_before) WHERE status IN ('queued','running');
CREATE INDEX memory_backup_runs_proofs ON memory_backup_runs(restore_status) WHERE restore_status IN ('queued','running');

-- An impact preview the owner reviews before an export or erase. Single use;
-- the execution request quotes its digest and the selection is recomputed.
CREATE TABLE memory_data_previews (
 id uuid PRIMARY KEY,
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL,
 operation text NOT NULL CHECK(operation IN ('export','erase')),
 selector jsonb NOT NULL,
 lineages uuid[] NOT NULL,
 families jsonb NOT NULL,
 complete boolean NOT NULL,
 digest text NOT NULL CHECK(digest ~ '^[0-9a-f]{64}$'),
 expires_at timestamptz NOT NULL
);
CREATE INDEX memory_data_previews_expiry ON memory_data_previews(expires_at);
CREATE TABLE memory_data_jobs (
 id uuid PRIMARY KEY,
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 tenant_id uuid NOT NULL,
 actor_id uuid NOT NULL,
 grant_id uuid NOT NULL REFERENCES memory_facade_grants(id),
 idempotency_key text,
 operation text NOT NULL CHECK(operation IN ('export','erase')),
 state text NOT NULL CHECK(state IN ('queued','running','completed','failed','partial')),
 revision bigint NOT NULL DEFAULT 1 CHECK(revision>0),
 digest text NOT NULL,
 lineages uuid[] NOT NULL,
 -- Item-store erasure jobs this erase fenced, in order.
 fence_jobs uuid[] NOT NULL DEFAULT '{}',
 progress jsonb NOT NULL DEFAULT '[]',
 failure_code text,
 attempt integer NOT NULL DEFAULT 0,
 lease_until timestamptz,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE(binding_id,actor_id,idempotency_key)
);
CREATE INDEX memory_data_jobs_history ON memory_data_jobs(binding_id,created_at DESC);
CREATE INDEX memory_data_jobs_queue ON memory_data_jobs(state) WHERE state IN ('queued','running');
-- The export file the service holds until it expires or is revoked.
CREATE TABLE memory_data_exports (
 job_id uuid PRIMARY KEY REFERENCES memory_data_jobs(id),
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 content bytea,
 byte_count bigint NOT NULL CHECK(byte_count>=0),
 digest text NOT NULL CHECK(digest ~ '^[0-9a-f]{64}$'),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 expires_at timestamptz NOT NULL,
 revoked_at timestamptz
);
-- One-time download handles: only a hash is stored.
CREATE TABLE memory_data_downloads (
 handle_hash text PRIMARY KEY,
 job_id uuid NOT NULL REFERENCES memory_data_exports(job_id),
 binding_id uuid NOT NULL,
 actor_id uuid NOT NULL,
 expires_at timestamptz NOT NULL
);

-- Any erasure in a project revokes the exports the service still holds for
-- it and drops their bytes, so no managed copy of erased content survives.
CREATE FUNCTION memory_data_exports_erased() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_data_exports SET content=NULL,revoked_at=coalesce(revoked_at,clock_timestamp())
  WHERE binding_id=NEW.binding_id AND (content IS NOT NULL OR revoked_at IS NULL);
 DELETE FROM memory_data_downloads WHERE binding_id=NEW.binding_id;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_data_exports_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_data_exports_erased();
