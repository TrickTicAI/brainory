//! Backup configuration, history and the worker's runs (EX-63, ADR 0006).
//!
//! A run publishes one archive into the local directory with the operator
//! script's method, copies it to the Nextcloud folder when one is enabled,
//! keeps the configured number of archives and, when asked, proves a restore
//! of those exact bytes into a disposable database. Every outcome is a row:
//! a failure is recorded with its code and never only logged.
use super::{
    dump::{self, Archive},
    webdav, Error, Result, Settings,
};
use memory_protocol::Uuid;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use std::{collections::BTreeMap, sync::Arc};

/// The custody "provider" the offsite app password is sealed under.
const CREDENTIAL: &str = "nextcloud-backup";
const MAX_ATTEMPTS: i32 = 3;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    pub enabled: bool,
    pub backup_kind: String,
    pub interval_seconds: i64,
    pub retention_count: i64,
    pub verify_restore: bool,
    pub nextcloud: Option<Nextcloud>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Nextcloud {
    pub kind: String,
    pub base_url: String,
    pub username: String,
    pub backup_path: String,
    /// `sealed-<revision>` names the stored app password; `unset` when none.
    pub credential_secret_ref: String,
    pub enabled: bool,
    /// Write-only: sealed on save, never stored in clear or returned.
    #[serde(default, skip_serializing)]
    pub app_password: Option<String>,
}
impl Default for Configuration {
    fn default() -> Self {
        Self {
            enabled: false,
            backup_kind: "database".into(),
            interval_seconds: 86_400,
            retention_count: 14,
            verify_restore: true,
            nextcloud: None,
        }
    }
}

struct Stored {
    revision: i64,
    configuration: Configuration,
    credential: Option<(Uuid, i64, Vec<u8>)>,
    connection_check: Option<Value>,
}

/// A history row as the screen reads it.
const RUN: &str = "jsonb_build_object('id',r.id,'backup_kind',r.backup_kind,'status',r.status,'trigger',r.trigger,\
 'started_at',to_char(coalesce(r.started_at,r.created_at) AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),\
 'finished_at',to_char(r.finished_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),\
 'byte_count',r.byte_count,'archive_digest',r.archive_digest,'failure_code',r.failure_code,'offsite',r.offsite,\
 'restore_status',r.restore_status,'restore_failure_code',r.restore_failure_code,\
 'restore_verified_at',to_char(r.restore_verified_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),\
 'verified_archive_digest',r.verified_archive_digest,'restore_checks',r.restore_checks,\
 'retained_until',to_char(r.expired_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),\
 'archive_retained',r.archive_name IS NOT NULL AND r.expired_at IS NULL,'stages',r.stages)";

#[derive(Clone)]
pub struct Backups {
    pool: PgPool,
    settings: Arc<Settings>,
}
impl Backups {
    pub fn new(pool: PgPool, settings: Arc<Settings>) -> Self {
        Self { pool, settings }
    }

    async fn stored(&self, tenant: Uuid) -> Result<Stored> {
        let row = sqlx::query("SELECT revision,enabled,interval_seconds,retention_count,verify_restore,nextcloud,credential_id,credential_revision,credential_sealed,connection_check FROM memory_backup_settings WHERE tenant_id=$1")
            .bind(tenant).fetch_optional(&self.pool).await?;
        let Some(row) = row else {
            return Ok(Stored {
                revision: 0,
                configuration: Configuration::default(),
                credential: None,
                connection_check: None,
            });
        };
        let credential_revision: Option<i64> = row.try_get("credential_revision")?;
        let nextcloud = row
            .try_get::<Option<Value>, _>("nextcloud")?
            .map(|n| Nextcloud {
                kind: "nextcloud_webdav".into(),
                base_url: n["base_url"].as_str().unwrap_or_default().into(),
                username: n["username"].as_str().unwrap_or_default().into(),
                backup_path: n["backup_path"].as_str().unwrap_or_default().into(),
                credential_secret_ref: reference(credential_revision),
                enabled: n["enabled"].as_bool().unwrap_or(false),
                app_password: None,
            });
        let credential = match (
            row.try_get::<Option<Uuid>, _>("credential_id")?,
            credential_revision,
            row.try_get::<Option<Vec<u8>>, _>("credential_sealed")?,
        ) {
            (Some(id), Some(revision), Some(sealed)) => Some((id, revision, sealed)),
            _ => None,
        };
        Ok(Stored {
            revision: row.try_get("revision")?,
            configuration: Configuration {
                enabled: row.try_get("enabled")?,
                backup_kind: "database".into(),
                interval_seconds: row.try_get::<i32, _>("interval_seconds")?.into(),
                retention_count: row.try_get::<i32, _>("retention_count")?.into(),
                verify_restore: row.try_get("verify_restore")?,
                nextcloud,
            },
            credential,
            connection_check: row.try_get("connection_check")?,
        })
    }

    /// Whether every account on this install belongs to one person: the
    /// archive is the whole database, so only then may it leave the server.
    async fn sole_owner(&self, tenant: Uuid) -> Result<bool> {
        Ok(sqlx::query_scalar("SELECT count(DISTINCT user_id)=1 AND bool_or(id=$1) FROM memory_facade_accounts WHERE revoked_at IS NULL")
            .bind(tenant).fetch_one(&self.pool).await?)
    }

    /// `GET /operations/backups/config`.
    pub async fn view(&self, tenant: Uuid) -> Result<Value> {
        let stored = self.stored(tenant).await?;
        let latest: Option<Value> = sqlx::query_scalar(&format!(
            "SELECT {RUN} FROM memory_backup_runs r WHERE r.tenant_id=$1 ORDER BY r.created_at DESC LIMIT 1"
        ))
        .bind(tenant)
        .fetch_optional(&self.pool)
        .await?;
        let proven: Option<Value> = sqlx::query_scalar(&format!(
            "SELECT {RUN} FROM memory_backup_runs r WHERE r.tenant_id=$1 AND r.restore_status='verified' ORDER BY r.restore_verified_at DESC LIMIT 1"
        ))
        .bind(tenant)
        .fetch_optional(&self.pool)
        .await?;
        let offsite = stored
            .configuration
            .nextcloud
            .as_ref()
            .is_some_and(|n| n.enabled);
        let mut body = json!({
            "revision": stored.revision,
            "allowed_actions": ["save", "run", "test_connection"],
            "configuration": stored.configuration,
            "recovery_scope": "memory_only",
            "destination": {
                "kind": if offsite { "nextcloud_webdav" } else { "local" },
                "local": "the service's private backup directory",
                "offsite_allowed": self.sole_owner(tenant).await?,
                "credential_set": stored.credential.is_some(),
            },
            "latest_backup": latest,
            "latest_proven_restore": proven,
        });
        if let Some(check) = stored.connection_check {
            body["latest_connection_check"] = check;
        }
        Ok(body)
    }

    /// `PUT /operations/backups/config`, at the revision the owner reviewed.
    pub async fn save(&self, tenant: Uuid, expected: i64, input: Configuration) -> Result<Value> {
        if input.backup_kind != "database" {
            return Err(Error::Invalid("backup_kind_unsupported"));
        }
        if !(3600..=604_800).contains(&input.interval_seconds)
            || !(1..=365).contains(&input.retention_count)
        {
            return Err(Error::Invalid("invalid_request"));
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text,6301))")
            .bind(tenant)
            .execute(&mut *tx)
            .await?;
        let stored = self.stored(tenant).await?;
        if stored.revision != expected {
            return Err(Error::Conflict("stale_revision"));
        }
        let revision = stored.revision + 1;
        let mut credential = stored.credential.clone();
        let nextcloud = match &input.nextcloud {
            None => {
                // Removing the target removes its sealed password too.
                credential = None;
                None
            }
            Some(n) => {
                if n.kind != "nextcloud_webdav"
                    || n.username.trim().is_empty()
                    || n.username.len() > 256
                {
                    return Err(Error::Invalid("invalid_request"));
                }
                webdav::validate(&n.base_url, &n.backup_path, self.settings.loopback_http)
                    .map_err(Error::Invalid)?;
                match &n.app_password {
                    Some(password) => {
                        let custody = self
                            .settings
                            .custody
                            .as_ref()
                            .ok_or(Error::Unconfigured("credential_custody"))?;
                        let id = credential.as_ref().map_or_else(Uuid::new_v4, |c| c.0);
                        let next = credential.as_ref().map_or(1, |c| c.1 + 1);
                        let sealed = custody
                            .seal_account(tenant, CREDENTIAL, id, next, password.as_bytes())
                            .map_err(|_| Error::Invalid("credential_invalid"))?;
                        credential = Some((id, next, sealed));
                    }
                    None if n.credential_secret_ref
                        != reference(credential.as_ref().map(|c| c.1)) =>
                    {
                        return Err(Error::Invalid("credential_unknown"))
                    }
                    None => {}
                }
                if n.enabled && credential.is_none() {
                    return Err(Error::Invalid("credential_required"));
                }
                if n.enabled && !self.sole_owner(tenant).await? {
                    return Err(Error::Denied);
                }
                Some(
                    json!({"base_url":n.base_url,"username":n.username,"backup_path":n.backup_path,"enabled":n.enabled}),
                )
            }
        };
        let (id, credential_revision, sealed) = match credential {
            Some((id, r, s)) => (Some(id), Some(r), Some(s)),
            None => (None, None, None),
        };
        let changed = sqlx::query("INSERT INTO memory_backup_settings(tenant_id,revision,enabled,interval_seconds,retention_count,verify_restore,nextcloud,credential_id,credential_revision,credential_sealed) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) \
            ON CONFLICT(tenant_id) DO UPDATE SET revision=EXCLUDED.revision,enabled=EXCLUDED.enabled,interval_seconds=EXCLUDED.interval_seconds,retention_count=EXCLUDED.retention_count,verify_restore=EXCLUDED.verify_restore,nextcloud=EXCLUDED.nextcloud,credential_id=EXCLUDED.credential_id,credential_revision=EXCLUDED.credential_revision,credential_sealed=EXCLUDED.credential_sealed,updated_at=clock_timestamp() \
            WHERE memory_backup_settings.revision=$2-1")
            .bind(tenant).bind(revision).bind(input.enabled).bind(input.interval_seconds as i32).bind(input.retention_count as i32).bind(input.verify_restore).bind(nextcloud).bind(id).bind(credential_revision).bind(sealed)
            .execute(&mut *tx).await?;
        if changed.rows_affected() != 1 {
            return Err(Error::Conflict("stale_revision"));
        }
        tx.commit().await?;
        self.view(tenant).await
    }

    /// The draft the owner acted on must still be the saved configuration.
    async fn current(&self, tenant: Uuid, expected: Option<i64>) -> Result<Stored> {
        let stored = self.stored(tenant).await?;
        if expected.is_some_and(|e| e != stored.revision) {
            return Err(Error::Conflict("stale_revision"));
        }
        Ok(stored)
    }

    /// `GET /operations/backups`: newest first.
    pub async fn history(&self, tenant: Uuid, limit: i64) -> Result<Value> {
        let items: Vec<Value> = sqlx::query_scalar(&format!(
            "SELECT {RUN} FROM memory_backup_runs r WHERE r.tenant_id=$1 ORDER BY r.created_at DESC LIMIT $2"
        ))
        .bind(tenant)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(json!({ "items": items }))
    }

    /// `POST /operations/backups/run` and `POST /operations/backups`: one run
    /// at a time per account; asking again returns the one already waiting.
    pub async fn queue(
        &self,
        tenant: Uuid,
        expected: Option<i64>,
        manifest: Option<String>,
    ) -> Result<Value> {
        self.current(tenant, expected).await?;
        if let Some(name) = &manifest {
            let archive = name.trim_end_matches(".json").to_owned() + ".dump";
            if !name.ends_with(".json") || !dump::valid_archive_name(&archive) {
                return Err(Error::Invalid("manifest_invalid"));
            }
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text,6302))")
            .bind(tenant)
            .execute(&mut *tx)
            .await?;
        let waiting: Option<Uuid> = sqlx::query_scalar("SELECT id FROM memory_backup_runs WHERE tenant_id=$1 AND status IN ('queued','running') ORDER BY created_at LIMIT 1")
            .bind(tenant).fetch_optional(&mut *tx).await?;
        let (id, status) = match waiting {
            Some(id) => (id, "queued"),
            None => {
                let id = Uuid::new_v4();
                sqlx::query("INSERT INTO memory_backup_runs(id,tenant_id,trigger,status,manifest_name) VALUES($1,$2,$3,'queued',$4)")
                    .bind(id).bind(tenant).bind(if manifest.is_some() { "recorded" } else { "manual" }).bind(&manifest)
                    .execute(&mut *tx).await?;
                (id, "queued")
            }
        };
        tx.commit().await?;
        Ok(json!({"job_id": id, "status": status}))
    }

    /// `POST /operations/backups/{id}/restore-verified`: prove this archive.
    pub async fn queue_proof(&self, tenant: Uuid, id: Uuid) -> Result<Value> {
        let row: Option<(String, bool, Option<String>)> = sqlx::query_as("SELECT status,archive_name IS NOT NULL AND expired_at IS NULL,restore_status FROM memory_backup_runs WHERE id=$1 AND tenant_id=$2")
            .bind(id).bind(tenant).fetch_optional(&self.pool).await?;
        let (status, retained, restore) = row.ok_or(Error::NotFound)?;
        if status != "succeeded" {
            return Err(Error::Conflict("backup_not_succeeded"));
        }
        if !retained {
            return Err(Error::Gone("archive_expired"));
        }
        if !matches!(restore.as_deref(), Some("queued" | "running")) {
            sqlx::query("UPDATE memory_backup_runs SET restore_status='queued',restore_failure_code=NULL WHERE id=$1 AND tenant_id=$2")
                .bind(id).bind(tenant).execute(&self.pool).await?;
        }
        Ok(json!({"job_id": id, "status": "queued"}))
    }

    /// The offsite target with its opened app password, when enabled.
    fn target(&self, tenant: Uuid, stored: &Stored) -> Option<dump::Step<webdav::Target>> {
        let n = stored
            .configuration
            .nextcloud
            .as_ref()
            .filter(|n| n.enabled)?;
        Some((|| {
            let custody = self
                .settings
                .custody
                .as_ref()
                .ok_or("credential_unavailable")?;
            let (id, revision, sealed) = stored.credential.as_ref().ok_or("credential_missing")?;
            let material = custody
                .open_account(tenant, CREDENTIAL, *id, *revision, sealed)
                .map_err(|_| "credential_unavailable")?;
            let password =
                String::from_utf8(material.0.clone()).map_err(|_| "credential_unavailable")?;
            webdav::Target::new(
                &n.base_url,
                &n.backup_path,
                &n.username,
                password,
                self.settings.loopback_http,
            )
        })())
    }

    /// `POST /operations/backups/test-connection`: checks the destination now
    /// and keeps the result for the screen.
    pub async fn test_connection(&self, tenant: Uuid, expected: Option<i64>) -> Result<Value> {
        let stored = self.current(tenant, expected).await?;
        let (destination, outcome) = match self.target(tenant, &stored) {
            Some(target) => {
                let outcome = match target {
                    Ok(target) => target.check().await,
                    Err(code) => Err(code),
                };
                ("nextcloud_webdav", outcome)
            }
            None => {
                let directory = self.settings.directory.clone();
                let outcome = tokio::task::spawn_blocking(move || {
                    dump::private_directory(&directory)?;
                    let probe = directory.join(format!(".write-check-{}", Uuid::new_v4().simple()));
                    std::fs::write(&probe, b"").map_err(|_| "backup_directory_unavailable")?;
                    std::fs::remove_file(&probe).map_err(|_| "backup_directory_unavailable")
                })
                .await
                .map_err(|_| Error::Unavailable)?;
                ("local", outcome)
            }
        };
        let check: Value = sqlx::query_scalar("SELECT jsonb_build_object('status',$1::text,'code',$2::text,'destination',$3::text,'checked_at',to_char(clock_timestamp() AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'))")
            .bind(if outcome.is_ok() { "succeeded" } else { "failed" })
            .bind(outcome.err())
            .bind(destination)
            .fetch_one(&self.pool).await?;
        if stored.revision > 0 {
            sqlx::query("UPDATE memory_backup_settings SET connection_check=$2 WHERE tenant_id=$1")
                .bind(tenant)
                .bind(&check)
                .execute(&self.pool)
                .await?;
        }
        Ok(check)
    }

    /// One worker pass: schedule what is due, run one backup, prove one.
    pub async fn tick(&self) -> Result<bool> {
        self.schedule().await?;
        let ran = self.run_one().await?;
        let proved = self.prove_one().await?;
        Ok(ran || proved)
    }

    async fn schedule(&self) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(6303)")
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO memory_backup_runs(id,tenant_id,trigger,status) SELECT gen_random_uuid(),s.tenant_id,'schedule','queued' FROM memory_backup_settings s WHERE s.enabled AND NOT EXISTS(SELECT 1 FROM memory_backup_runs r WHERE r.tenant_id=s.tenant_id AND (r.status IN ('queued','running') OR (r.trigger<>'recorded' AND r.created_at>clock_timestamp()-make_interval(secs=>s.interval_seconds))))")
            .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn stages(&self, id: Uuid, stage: &str, status: &str, attempt: i32) -> Result<()> {
        sqlx::query("UPDATE memory_backup_runs SET stages=coalesce((SELECT jsonb_agg(s) FROM jsonb_array_elements(stages) s WHERE s->>'stage'<>$2),'[]'::jsonb)||jsonb_build_array(jsonb_build_object('stage',$2::text,'status',$3::text,'attempt',$4::int)) WHERE id=$1")
            .bind(id).bind(stage).bind(status).bind(attempt).execute(&self.pool).await?;
        Ok(())
    }

    async fn fail(&self, id: Uuid, stage: &str, code: &str, attempt: i32) -> Result<bool> {
        self.stages(id, stage, "failed", attempt).await?;
        sqlx::query("UPDATE memory_backup_runs SET status='failed',failure_code=$2,finished_at=clock_timestamp(),lease_until=NULL WHERE id=$1")
            .bind(id).bind(code).execute(&self.pool).await?;
        Ok(true)
    }

    async fn run_one(&self) -> Result<bool> {
        let claimed: Option<(Uuid, Uuid, Option<String>, i32)> = sqlx::query_as("UPDATE memory_backup_runs SET status='running',attempt=attempt+1,started_at=coalesce(started_at,clock_timestamp()),lease_until=clock_timestamp()+interval '3 hours' \
            WHERE id=(SELECT id FROM memory_backup_runs WHERE (status='queued' AND not_before<=clock_timestamp()) OR (status='running' AND lease_until<clock_timestamp()) ORDER BY created_at FOR UPDATE SKIP LOCKED LIMIT 1) \
            RETURNING id,tenant_id,manifest_name,attempt")
            .fetch_optional(&self.pool).await?;
        let Some((id, tenant, manifest, attempt)) = claimed else {
            return Ok(false);
        };
        if attempt > MAX_ATTEMPTS {
            return self.fail(id, "local_archive", "interrupted", attempt).await;
        }
        let stored = self.stored(tenant).await?;
        let directory = self.settings.directory.clone();
        if let Err(code) = dump::private_directory(&directory) {
            return self.fail(id, "local_archive", code, attempt).await;
        }
        let lock = match dump::lock(&directory) {
            Ok(lock) => lock,
            Err(_) => {
                // The installed timer is writing: try again in a minute.
                sqlx::query("UPDATE memory_backup_runs SET status='queued',attempt=attempt-1,lease_until=NULL,not_before=clock_timestamp()+interval '1 minute' WHERE id=$1")
                    .bind(id).execute(&self.pool).await?;
                return Ok(false);
            }
        };
        self.stages(id, "local_archive", "running", attempt).await?;
        let archive = match &manifest {
            Some(name) => dump::recorded(&directory, name).await,
            None => dump::backup(&self.settings, &directory).await,
        };
        let archive = match archive {
            Ok(archive) => archive,
            Err(code) => return self.fail(id, "local_archive", code, attempt).await,
        };
        sqlx::query("UPDATE memory_backup_runs SET archive_name=$2,byte_count=$3,archive_digest=$4,table_counts=$5,migration_head=$6 WHERE id=$1")
            .bind(id).bind(&archive.name).bind(archive.bytes).bind(&archive.digest)
            .bind(archive.counts.as_ref().map(|c| json!(c))).bind(archive.migration_head)
            .execute(&self.pool).await?;
        self.stages(id, "local_archive", "succeeded", attempt)
            .await?;
        if let Some(target) = self.target(tenant, &stored) {
            self.stages(id, "offsite_copy", "running", attempt).await?;
            let copied = async {
                let target = target?;
                target
                    .upload(&directory.join(&archive.name), &archive.name)
                    .await?;
                let manifest = dump::manifest_path(&directory, &archive.name);
                let name = manifest
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default()
                    .to_owned();
                target.upload(&manifest, &name).await
            }
            .await;
            if let Err(code) = copied {
                return self.fail(id, "offsite_copy", code, attempt).await;
            }
            sqlx::query("UPDATE memory_backup_runs SET offsite=true WHERE id=$1")
                .bind(id)
                .execute(&self.pool)
                .await?;
            self.stages(id, "offsite_copy", "succeeded", attempt)
                .await?;
        }
        sqlx::query("UPDATE memory_backup_runs SET status='succeeded',finished_at=clock_timestamp(),lease_until=NULL,restore_status=CASE WHEN $2 THEN 'queued' END WHERE id=$1")
            .bind(id).bind(stored.configuration.verify_restore).execute(&self.pool).await?;
        if stored.configuration.verify_restore {
            self.stages(id, "restore_proof", "queued", 0).await?;
        }
        let kept = self.retain(tenant, &stored, &directory).await;
        self.stages(
            id,
            "retention",
            if kept.is_ok() { "succeeded" } else { "failed" },
            attempt,
        )
        .await?;
        drop(lock);
        Ok(true)
    }

    /// Keeps the newest `retention_count` archives this service made or
    /// recorded; older ones are removed locally and offsite. Archives the
    /// operator script made and nobody recorded are never touched.
    async fn retain(
        &self,
        tenant: Uuid,
        stored: &Stored,
        directory: &std::path::Path,
    ) -> dump::Step<()> {
        let old: Vec<(Uuid, String, bool)> = sqlx::query_as("SELECT id,archive_name,offsite FROM memory_backup_runs WHERE tenant_id=$1 AND status='succeeded' AND archive_name IS NOT NULL AND expired_at IS NULL ORDER BY created_at DESC OFFSET $2")
            .bind(tenant).bind(stored.configuration.retention_count).fetch_all(&self.pool).await.map_err(|_| "retention_failed")?;
        let target = match self.target(tenant, stored) {
            Some(Ok(target)) => Some(target),
            _ => None,
        };
        let mut result = Ok(());
        for (id, name, offsite) in old {
            if let (true, Some(target)) = (offsite, &target) {
                let manifest = name.trim_end_matches(".dump").to_owned() + ".json";
                if target.delete(&name).await.is_err() || target.delete(&manifest).await.is_err() {
                    result = Err("retention_failed");
                    continue;
                }
            }
            if let Err(code) = dump::remove(directory, &name) {
                result = Err(code);
                continue;
            }
            sqlx::query("UPDATE memory_backup_runs SET expired_at=clock_timestamp() WHERE id=$1")
                .bind(id)
                .execute(&self.pool)
                .await
                .map_err(|_| "retention_failed")?;
        }
        result
    }

    async fn prove_one(&self) -> Result<bool> {
        let claimed = sqlx::query("UPDATE memory_backup_runs SET restore_status='running',restore_attempt=restore_attempt+1,restore_lease_until=clock_timestamp()+interval '3 hours' \
            WHERE id=(SELECT id FROM memory_backup_runs WHERE status='succeeded' AND ((restore_status='queued') OR (restore_status='running' AND restore_lease_until<clock_timestamp())) ORDER BY created_at FOR UPDATE SKIP LOCKED LIMIT 1) \
            RETURNING id,archive_name,archive_digest,byte_count,table_counts,migration_head,expired_at IS NOT NULL AS expired,restore_attempt")
            .fetch_optional(&self.pool).await?;
        let Some(row) = claimed else {
            return Ok(false);
        };
        let id: Uuid = row.try_get("id")?;
        let attempt: i32 = row.try_get("restore_attempt")?;
        let finish = |status: &'static str, code: Option<&'static str>| async move {
            sqlx::query("UPDATE memory_backup_runs SET restore_status=$2,restore_failure_code=$3,restore_lease_until=NULL WHERE id=$1")
                .bind(id).bind(status).bind(code).execute(&self.pool).await?;
            self.stages(
                id,
                "restore_proof",
                if status == "verified" {
                    "succeeded"
                } else {
                    status
                },
                attempt,
            )
            .await?;
            Ok::<bool, Error>(true)
        };
        if attempt > MAX_ATTEMPTS {
            return finish("failed", Some("interrupted")).await;
        }
        let (Some(name), Some(digest)) = (
            row.try_get::<Option<String>, _>("archive_name")?,
            row.try_get::<Option<String>, _>("archive_digest")?,
        ) else {
            return finish("failed", Some("archive_unavailable")).await;
        };
        if row.try_get::<bool, _>("expired")? {
            return finish("failed", Some("archive_expired")).await;
        }
        let directory = self.settings.directory.clone();
        let lock = match dump::lock(&directory) {
            Ok(lock) => lock,
            Err(_) => {
                sqlx::query("UPDATE memory_backup_runs SET restore_status='queued',restore_attempt=restore_attempt-1,restore_lease_until=NULL WHERE id=$1")
                    .bind(id).execute(&self.pool).await?;
                return Ok(false);
            }
        };
        self.stages(id, "restore_proof", "running", attempt).await?;
        let counts: Option<BTreeMap<String, i64>> = row
            .try_get::<Option<Value>, _>("table_counts")?
            .and_then(|v| serde_json::from_value(v).ok());
        let archive = Archive {
            name,
            bytes: row.try_get::<Option<i64>, _>("byte_count")?.unwrap_or(0),
            digest,
            counts,
            migration_head: row.try_get("migration_head")?,
        };
        let proof = format!("memory_restore_proof_{}", id.simple());
        let outcome = dump::prove(&self.settings, &directory, &archive, &proof).await;
        drop(lock);
        match outcome {
            Ok((verified, checks)) => {
                sqlx::query("UPDATE memory_backup_runs SET restore_verified_at=clock_timestamp(),verified_archive_digest=$2,restore_checks=$3 WHERE id=$1 AND archive_digest=$2")
                    .bind(id).bind(&verified).bind(checks).execute(&self.pool).await?;
                finish("verified", None).await
            }
            Err(code) => {
                if code == "archive_changed" {
                    // The bytes on disk are no longer the ones proven.
                    sqlx::query("UPDATE memory_backup_runs SET restore_verified_at=NULL,verified_archive_digest=NULL,restore_checks=NULL WHERE id=$1")
                        .bind(id).execute(&self.pool).await?;
                }
                finish("failed", Some(code)).await
            }
        }
    }
}

fn reference(revision: Option<i64>) -> String {
    revision.map_or_else(|| "unset".into(), |r| format!("sealed-{r}"))
}
