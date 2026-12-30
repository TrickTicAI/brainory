//! The owner's export and erase (EX-63, ADR 0006).
//!
//! A preview resolves the selection to memory lineages, counts every family
//! and returns a digest that expires. Export or erase must quote that digest;
//! the selection is resolved again and must still match. The worker does the
//! work: an export is a JSON file the service holds for a day; an erase fences
//! the lineages through the item store's own preview/confirm/fence, then runs
//! every local family's erase and verify until all report absent. Opaque
//! deletion records (fences, version rows without content) are kept.
use super::{Error, Result};
use crate::memory::{
    recovery::local_families::{LocalFamilies, State},
    store::items::{
        family::Selector as ItemSelector, once_more_after_deadlock, Access, AuthoritySelection,
        Confirmation, ItemStore,
    },
};
use memory_protocol::{
    memory::{Fence, Scope},
    Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgPool, Row};

/// A preview is valid this long; the screen refuses one beyond ten minutes.
const PREVIEW_SECONDS: i64 = 540;
/// The service holds a finished export this long.
const EXPORT_HOURS: i64 = 24;
/// A download handle works once, within this time.
const HANDLE_SECONDS: i64 = 300;
/// The screen refuses a bundle larger than this.
const EXPORT_LIMIT: usize = 256 * 1024 * 1024;
const CHUNK: usize = 100;
/// A held export's requested bytes, its size, revoked, still within its time.
type Held = (Option<Vec<u8>>, Option<i64>, bool, bool);
const MAX_LINEAGES: usize = 100_000;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub kind: String,
    pub ids: Vec<String>,
}
impl Selection {
    fn validate(&self) -> Result<()> {
        let id = regex::Regex::new(r"^[a-zA-Z0-9_-]{1,128}$").unwrap();
        let ok = match self.kind.as_str() {
            "scope" => self.ids.is_empty(),
            "item" | "source" => !self.ids.is_empty() && self.ids.len() <= 100,
            _ => false,
        };
        if !ok || !self.ids.iter().all(|i| id.is_match(i)) {
            return Err(Error::Invalid("invalid_request"));
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Execute {
    pub preview_id: Uuid,
    pub expected_revision: i64,
    pub digest: String,
    pub confirmation: String,
}

/// User-facing families, in the order the screen shows them.
const FAMILIES: [&str; 6] = [
    "memories",
    "history_versions",
    "sources",
    "graph_entities",
    "graph_links",
    "review_decisions",
];
fn disposition(operation: &str, family: &str) -> &'static str {
    match (operation, family) {
        ("export", _) => "included in the export",
        ("erase", "memories") => "content erased; an opaque deletion record is kept",
        ("erase", "history_versions") => "every earlier version erased with its memory",
        ("erase", "sources") => "source text erased",
        ("erase", "graph_entities") => "evidence removed; entities nothing else supports go",
        ("erase", "graph_links") => "links from this evidence removed",
        ("erase", "review_decisions") => "decision text erased; the decision record stays",
        _ => "",
    }
}
/// What happens outside the selected rows, stated on every preview and job.
fn statements(operation: &str, state: Option<&str>) -> Value {
    if operation == "export" {
        return json!({
            "active_store": "Unchanged: an export only reads.",
            "shared_records": "Only this project's records are included. Memories derived from the selection are included too.",
            "backup_retention": "Backups are not changed by an export.",
            "managed_copies": "The service holds the export file for 24 hours, until you download it again or an erase in this project revokes it.",
            "external_copies": "A downloaded export is yours to keep safe; the service cannot reach or revoke it.",
            "model_artifacts": "Embeddings, rerank data and other model artifacts are not exported. Credentials and connected agents' private files are never exported.",
        });
    }
    json!({
        "active_store": match state {
            Some("completed") => "Erased from the active store and verified absent in every family. Opaque deletion records are kept.",
            Some("partial" | "failed") => "Fenced from recall, but removal is not finished in every family. Retry to finish.",
            Some(_) => "The selection is fenced from recall and is being removed.",
            None => "The selection is fenced from recall at once, then removed from every family and verified.",
        },
        "shared_records": "Only this project's records are selected. Memories derived from the selection are erased too.",
        "backup_retention": "Backups made before the erase still contain this data until they expire on their own schedule (the newest backups you chose to keep). A restore must re-apply deletion records before memory reopens.",
        "managed_copies": "Search indexes, embeddings, review copies, graph evidence, queued jobs and exports the service holds are removed with it.",
        "external_copies": "Copies outside the service, such as agent transcripts, downloaded exports and offsite backups, are not reached.",
        "model_artifacts": "Embeddings and rerank artifacts derived from this data are erased and verified absent.",
    })
}

#[derive(Clone)]
pub struct Data {
    store: ItemStore,
    pool: PgPool,
}
impl Data {
    pub(crate) fn new(store: ItemStore, pool: PgPool) -> Self {
        Self { store, pool }
    }

    /// Lineages the selection names, with the memories derived from them.
    /// `complete` is false when a derived memory lies outside this grant.
    async fn resolve(a: &mut Access, selection: &Selection) -> Result<(Vec<Uuid>, bool)> {
        let (tenant, binding) = (a.scope.tenant_id, a.scope.binding_id);
        let sensitivities = a.scope.sensitivities.clone();
        let initial: Vec<Uuid> = match selection.kind.as_str() {
            "scope" => sqlx::query_scalar("SELECT DISTINCT v.lineage_id FROM memory_item_versions v WHERE v.tenant_id=$1 AND v.binding_id=$2 AND v.payload IS NOT NULL AND NOT EXISTS(SELECT 1 FROM memory_item_versions w WHERE w.tenant_id=v.tenant_id AND w.lineage_id=v.lineage_id AND NOT w.sensitivity=ANY($3))")
                .bind(tenant).bind(binding).bind(&sensitivities).fetch_all(&mut *a.tx).await?,
            "item" => {
                let rows: Vec<(String, Uuid)> = sqlx::query_as("SELECT id,lineage_id FROM memory_item_versions WHERE tenant_id=$1 AND binding_id=$2 AND id=ANY($3) AND sensitivity=ANY($4) AND payload IS NOT NULL")
                    .bind(tenant).bind(binding).bind(&selection.ids).bind(&sensitivities).fetch_all(&mut *a.tx).await?;
                if !selection.ids.iter().all(|id| rows.iter().any(|(r, _)| r == id)) {
                    return Err(Error::NotFound);
                }
                rows.into_iter().map(|(_, l)| l).collect()
            }
            _ => {
                let rows: Vec<(String, String, Uuid)> = sqlx::query_as("SELECT s.id,s.incarnation_id::text,v.lineage_id FROM memory_item_sources s JOIN memory_item_versions v ON v.tenant_id=s.tenant_id AND v.id=s.item_id WHERE s.tenant_id=$1 AND v.binding_id=$2 AND v.sensitivity=ANY($4) AND s.payload IS NOT NULL AND (s.id=ANY($3) OR s.incarnation_id::text=ANY($3))")
                    .bind(tenant).bind(binding).bind(&selection.ids).bind(&sensitivities).fetch_all(&mut *a.tx).await?;
                if !selection
                    .ids
                    .iter()
                    .all(|id| rows.iter().any(|(s, i, _)| s == id || i == id))
                {
                    return Err(Error::NotFound);
                }
                rows.into_iter().map(|(_, _, l)| l).collect()
            }
        };
        let closure: Vec<Uuid> = sqlx::query_scalar("WITH RECURSIVE closure(id) AS (SELECT unnest($2::uuid[]) UNION SELECT d.child FROM memory_item_derivations d JOIN closure c ON c.id=d.parent WHERE d.tenant_id=$1) SELECT id FROM closure ORDER BY id LIMIT $3")
            .bind(tenant).bind(&initial).bind(MAX_LINEAGES as i64 + 1).fetch_all(&mut *a.tx).await?;
        if closure.len() > MAX_LINEAGES {
            return Ok((vec![], false));
        }
        let outside: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_versions WHERE tenant_id=$1 AND lineage_id=ANY($2) AND (binding_id<>$3 OR NOT sensitivity=ANY($4)))")
            .bind(tenant).bind(&closure).bind(binding).bind(&sensitivities).fetch_one(&mut *a.tx).await?;
        // Already erased lineages are deletion records, not data.
        let open: Vec<Uuid> = sqlx::query_scalar("SELECT l FROM unnest($2::uuid[]) l WHERE EXISTS(SELECT 1 FROM memory_item_versions v WHERE v.tenant_id=$1 AND v.binding_id=$3 AND v.lineage_id=l) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=$1 AND f.lineage_id=l) ORDER BY l")
            .bind(tenant).bind(&closure).bind(binding).fetch_all(&mut *a.tx).await?;
        Ok((open, !outside))
    }

    /// Rows with content in each family for these lineages.
    async fn counts(a: &mut Access, lineages: &[Uuid]) -> Result<Vec<(&'static str, i64)>> {
        let (tenant, binding) = (a.scope.tenant_id, a.scope.binding_id);
        let row = sqlx::query("SELECT \
            (SELECT count(DISTINCT lineage_id) FROM memory_item_versions WHERE tenant_id=$1 AND binding_id=$2 AND lineage_id=ANY($3) AND payload IS NOT NULL) AS memories, \
            (SELECT count(*) FROM memory_item_versions WHERE tenant_id=$1 AND binding_id=$2 AND lineage_id=ANY($3) AND NOT is_latest AND payload IS NOT NULL) AS history_versions, \
            (SELECT count(*) FROM memory_item_sources s JOIN memory_item_versions v ON v.tenant_id=s.tenant_id AND v.id=s.item_id WHERE v.tenant_id=$1 AND v.binding_id=$2 AND v.lineage_id=ANY($3) AND s.payload IS NOT NULL) AS sources, \
            (SELECT count(DISTINCT m.entity_id) FROM memory_graph_evidence e JOIN memory_graph_memberships m ON m.evidence_id=e.id WHERE e.binding_id=$2 AND e.tenant_id=$1 AND (e.lineage=ANY($3) OR e.lineages && $3)) AS graph_entities, \
            (SELECT count(*) FROM memory_graph_relations r JOIN memory_graph_evidence e ON e.id=r.evidence_id WHERE e.binding_id=$2 AND e.tenant_id=$1 AND (e.lineage=ANY($3) OR e.lineages && $3)) AS graph_links, \
            (SELECT count(*) FROM memory_write_reviews r JOIN memory_write_candidates c ON c.id=r.candidate_id WHERE c.tenant_id=$1 AND c.binding_id=$2 AND c.lineages && $3 AND r.payload IS NOT NULL) AS review_decisions")
            .bind(tenant).bind(binding).bind(lineages).fetch_one(&mut *a.tx).await?;
        FAMILIES
            .iter()
            .map(|f| Ok((*f, row.try_get::<i64, _>(*f)?)))
            .collect()
    }

    fn digest(
        scope: &Scope,
        operation: &str,
        selection: &Selection,
        lineages: &[Uuid],
        counts: &[(&str, i64)],
    ) -> String {
        super::sha256_hex(
            json!({
                "operation": operation,
                "binding_id": scope.binding_id,
                "selector": selection,
                "lineages": lineages,
                "families": counts,
            })
            .to_string()
            .as_bytes(),
        )
    }
    fn capability(operation: &str) -> Result<&'static str> {
        match operation {
            "export" => Ok("memory.export"),
            "erase" => Ok("memory.erase"),
            _ => Err(Error::Invalid("invalid_request")),
        }
    }

    /// `POST /data/previews`.
    pub async fn preview(
        &self,
        scope: &Scope,
        fence: &Fence,
        operation: &str,
        selection: Selection,
    ) -> Result<Value> {
        selection.validate()?;
        let mut a = self
            .store
            .access(scope, fence, Self::capability(operation)?, false)
            .await?;
        let (lineages, complete) = Self::resolve(&mut a, &selection).await?;
        let counts = Self::counts(&mut a, &lineages).await?;
        a.commit().await?;
        let digest = Self::digest(scope, operation, &selection, &lineages, &counts);
        let id = Uuid::new_v4();
        let families: Vec<Value> = counts
            .iter()
            .map(
                |(f, c)| json!({"family": f, "count": c, "disposition": disposition(operation, f)}),
            )
            .collect();
        sqlx::query("DELETE FROM memory_data_previews WHERE expires_at<clock_timestamp()")
            .execute(&self.pool)
            .await?;
        let expires_at: i64 = sqlx::query_scalar("INSERT INTO memory_data_previews(id,binding_id,actor_id,operation,selector,lineages,families,complete,digest,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,clock_timestamp()+make_interval(secs=>$10)) RETURNING extract(epoch FROM expires_at)::bigint")
            .bind(id).bind(scope.binding_id).bind(scope.actor_id).bind(operation).bind(json!(selection)).bind(&lineages).bind(json!(families)).bind(complete).bind(&digest).bind(PREVIEW_SECONDS as f64)
            .fetch_one(&self.pool).await?;
        let mut body = json!({
            "id": id,
            "revision": 1,
            "allowed_actions": if complete { vec![operation] } else { vec![] },
            "operation": operation,
            "digest": digest,
            "expires_at": expires_at,
            "selector": selection,
            "complete": complete,
            "families": families,
        });
        merge(&mut body, statements(operation, None));
        Ok(body)
    }

    /// `POST /data/exports` and `POST /data/erasures`: start a reviewed job.
    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        &self,
        scope: &Scope,
        fence: &Fence,
        operation: &str,
        input: Execute,
        expected: Option<i64>,
        key: Option<&str>,
    ) -> Result<(bool, Value)> {
        if key.is_some_and(|k| k.is_empty() || k.len() > 128) {
            return Err(Error::Invalid("invalid_request"));
        }
        if let Some(key) = key {
            let existing: Option<Uuid> = sqlx::query_scalar("SELECT id FROM memory_data_jobs WHERE binding_id=$1 AND actor_id=$2 AND idempotency_key=$3 AND operation=$4")
                .bind(scope.binding_id).bind(scope.actor_id).bind(key).bind(operation).fetch_optional(&self.pool).await?;
            if let Some(id) = existing {
                return Ok((false, self.job(scope, id).await?));
            }
        }
        let wanted = if operation == "erase" {
            "ERASE"
        } else {
            "export"
        };
        if input.confirmation != wanted {
            return Err(Error::Invalid("confirmation_required"));
        }
        if input.expected_revision != 1 || expected.is_some_and(|e| e != 1) {
            return Err(Error::Conflict("preview_stale"));
        }
        let row = sqlx::query("SELECT selector,complete,digest FROM memory_data_previews WHERE id=$1 AND binding_id=$2 AND actor_id=$3 AND operation=$4 AND expires_at>clock_timestamp()")
            .bind(input.preview_id).bind(scope.binding_id).bind(scope.actor_id).bind(operation)
            .fetch_optional(&self.pool).await?.ok_or(Error::Conflict("preview_stale"))?;
        let digest: String = row.try_get("digest")?;
        if digest != input.digest {
            return Err(Error::Conflict("preview_stale"));
        }
        if !row.try_get::<bool, _>("complete")? {
            return Err(Error::Conflict("family_incomplete"));
        }
        let selection: Selection = serde_json::from_value(row.try_get("selector")?)?;
        let mut a = self
            .store
            .access(scope, fence, Self::capability(operation)?, false)
            .await?;
        let (lineages, complete) = Self::resolve(&mut a, &selection).await?;
        let counts = Self::counts(&mut a, &lineages).await?;
        a.commit().await?;
        if !complete || Self::digest(scope, operation, &selection, &lineages, &counts) != digest {
            return Err(Error::Conflict("preview_stale"));
        }
        let grant: Uuid = sqlx::query_scalar("SELECT id FROM memory_facade_grants WHERE binding_id=$1 AND actor_id=$2 AND actor_kind='owner' AND revoked_at IS NULL AND expires_at>clock_timestamp() AND NOT read_only ORDER BY expires_at DESC,id LIMIT 1")
            .bind(scope.binding_id).bind(scope.actor_id).fetch_optional(&self.pool).await?.ok_or(Error::Denied)?;
        let mut progress: Vec<Value> = counts
            .iter()
            .map(|(f, c)| json!({"family": f, "state": "pending", "completed": 0, "total": c}))
            .collect();
        if operation == "erase" {
            progress.push(json!({"family": "managed_copies", "state": "pending", "completed": 0, "total": LocalFamilies::FAMILY_COUNT}));
        }
        let id = Uuid::new_v4();
        let mut tx = self.pool.begin().await?;
        let deleted = sqlx::query("DELETE FROM memory_data_previews WHERE id=$1 AND digest=$2")
            .bind(input.preview_id)
            .bind(&digest)
            .execute(&mut *tx)
            .await?;
        if deleted.rows_affected() != 1 {
            return Err(Error::Conflict("preview_stale"));
        }
        sqlx::query("INSERT INTO memory_data_jobs(id,binding_id,tenant_id,actor_id,grant_id,idempotency_key,operation,state,digest,lineages,progress) VALUES($1,$2,$3,$4,$5,$6,$7,'queued',$8,$9,$10)")
            .bind(id).bind(scope.binding_id).bind(scope.tenant_id).bind(scope.actor_id).bind(grant).bind(key).bind(operation).bind(&digest).bind(&lineages).bind(json!(progress))
            .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok((true, self.job(scope, id).await?))
    }

    fn view(row: &sqlx::postgres::PgRow) -> Result<Value> {
        let operation: String = row.try_get("operation")?;
        let state: String = row.try_get("state")?;
        let mut actions = vec![];
        if matches!(state.as_str(), "failed" | "partial") {
            actions.push("retry");
        }
        let expires: Option<i64> = row.try_get("download_expires_at")?;
        let revoked: Option<bool> = row.try_get("download_revoked")?;
        let held: bool = row.try_get("held")?;
        if operation == "export" && state == "completed" && held && revoked == Some(false) {
            actions.push("download");
        }
        let mut body = json!({
            "id": row.try_get::<Uuid, _>("id")?,
            "revision": row.try_get::<i64, _>("revision")?,
            "allowed_actions": actions,
            "operation": operation,
            "state": state,
            "created_at": row.try_get::<String, _>("created")?,
            "updated_at": row.try_get::<String, _>("updated")?,
            "progress": row.try_get::<Value, _>("progress")?,
            "failure_code": row.try_get::<Option<String>, _>("failure_code")?,
        });
        merge(&mut body, statements(&operation, Some(&state)));
        if let Some(expires) = expires {
            body["download_expires_at"] = json!(expires);
            body["download_revoked"] = json!(revoked.unwrap_or(false));
        }
        Ok(body)
    }
    const JOB: &'static str = "SELECT j.id,j.revision,j.operation,j.state,j.progress,j.failure_code,\
        to_char(j.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS created,\
        to_char(j.updated_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS updated,\
        extract(epoch FROM e.expires_at)::bigint AS download_expires_at,\
        (e.revoked_at IS NOT NULL) AS download_revoked,\
        coalesce(e.content IS NOT NULL AND e.revoked_at IS NULL AND e.expires_at>clock_timestamp(),false) AS held \
        FROM memory_data_jobs j LEFT JOIN memory_data_exports e ON e.job_id=j.id";

    /// The operations this grant may see jobs of.
    fn operations(scope: &Scope) -> Vec<&'static str> {
        let has = |c: &str| scope.capabilities.iter().any(|x| x == c);
        let mut ops = vec![];
        if has("memory.export") {
            ops.push("export");
        }
        if has("memory.erase") {
            ops.push("erase");
        }
        ops
    }

    /// `GET /data/jobs`: this project's jobs, newest first.
    pub async fn jobs(&self, scope: &Scope, limit: i64) -> Result<Value> {
        let rows = sqlx::query(&format!(
            "{} WHERE j.binding_id=$1 AND j.operation=ANY($2) ORDER BY j.created_at DESC LIMIT $3",
            Self::JOB
        ))
        .bind(scope.binding_id)
        .bind(Self::operations(scope))
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let items = rows.iter().map(Self::view).collect::<Result<Vec<_>>>()?;
        Ok(json!({ "items": items }))
    }
    /// `GET /data/jobs/{id}`.
    pub async fn job(&self, scope: &Scope, id: Uuid) -> Result<Value> {
        let row = sqlx::query(&format!(
            "{} WHERE j.binding_id=$1 AND j.operation=ANY($2) AND j.id=$3",
            Self::JOB
        ))
        .bind(scope.binding_id)
        .bind(Self::operations(scope))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(Error::NotFound)?;
        Self::view(&row)
    }
    /// `POST /data/jobs/{id}/retry`: a failed or partial job runs again.
    pub async fn retry(&self, scope: &Scope, id: Uuid, expected: i64) -> Result<Value> {
        self.job(scope, id).await?;
        let changed = sqlx::query("UPDATE memory_data_jobs SET state='queued',failure_code=NULL,attempt=0,lease_until=NULL,revision=revision+1,updated_at=clock_timestamp() WHERE id=$1 AND binding_id=$2 AND revision=$3 AND state IN ('failed','partial')")
            .bind(id).bind(scope.binding_id).bind(expected).execute(&self.pool).await?;
        if changed.rows_affected() != 1 {
            return Err(Error::Conflict("stale_revision"));
        }
        self.job(scope, id).await
    }

    /// `POST /data/exports/{id}/download`: a one-time handle for the bytes.
    pub async fn download_handle(
        &self,
        scope: &Scope,
        id: Uuid,
        expected: Option<i64>,
    ) -> Result<Value> {
        let job = self.job(scope, id).await?;
        if expected.is_some_and(|e| Some(e) != job["revision"].as_i64()) {
            return Err(Error::Conflict("stale_revision"));
        }
        if job["operation"] != "export" || job["state"] != "completed" {
            return Err(Error::Conflict("download_unavailable"));
        }
        if job["download_revoked"] == true {
            return Err(Error::Forbidden("download_revoked"));
        }
        if !job["allowed_actions"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x == "download"))
        {
            return Err(Error::Gone("download_expired"));
        }
        use base64::Engine;
        let mut raw = [0u8; 32];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut raw);
        let handle = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
        sqlx::query("DELETE FROM memory_data_downloads WHERE expires_at<clock_timestamp()")
            .execute(&self.pool)
            .await?;
        let expires_at: i64 = sqlx::query_scalar("INSERT INTO memory_data_downloads(handle_hash,job_id,binding_id,actor_id,expires_at) VALUES($1,$2,$3,$4,clock_timestamp()+make_interval(secs=>$5)) RETURNING extract(epoch FROM expires_at)::bigint")
            .bind(super::sha256_hex(handle.as_bytes())).bind(id).bind(scope.binding_id).bind(scope.actor_id).bind(HANDLE_SECONDS as f64)
            .fetch_one(&self.pool).await?;
        Ok(json!({"handle": handle, "expires_at": expires_at}))
    }
    /// `GET /data/downloads/{handle}`: the export's bytes from `offset`, at
    /// most `max` of them, and where the rest starts. The handle is used up
    /// with the last byte.
    pub async fn download(
        &self,
        scope: &Scope,
        handle: &str,
        offset: i64,
        max: i64,
    ) -> Result<(Vec<u8>, Option<i64>)> {
        if !regex::Regex::new(r"^[a-zA-Z0-9_-]{1,128}$")
            .unwrap()
            .is_match(handle)
            || !(0..=i32::MAX as i64).contains(&offset)
            || max < 1
        {
            return Err(Error::Gone("download_expired"));
        }
        let hash = super::sha256_hex(handle.as_bytes());
        let mut tx = self.pool.begin().await?;
        let job: Option<Uuid> = sqlx::query_scalar("SELECT job_id FROM memory_data_downloads WHERE handle_hash=$1 AND binding_id=$2 AND actor_id=$3 AND expires_at>clock_timestamp() FOR UPDATE")
            .bind(&hash).bind(scope.binding_id).bind(scope.actor_id)
            .fetch_optional(&mut *tx).await?;
        let Some(job) = job else {
            return Err(Error::Gone("download_expired"));
        };
        let row: Option<Held> = sqlx::query_as("SELECT substring(content FROM $3::int+1 FOR $4::int),octet_length(content)::bigint,revoked_at IS NOT NULL,expires_at>clock_timestamp() FROM memory_data_exports WHERE job_id=$1 AND binding_id=$2")
            .bind(job).bind(scope.binding_id).bind(offset as i32).bind(max.min(i32::MAX as i64) as i32).fetch_optional(&mut *tx).await?;
        let (bytes, next) = match row {
            Some((_, _, true, _)) => return Err(Error::Forbidden("download_revoked")),
            Some((Some(bytes), Some(total), false, true)) if offset <= total => {
                let end = offset + bytes.len() as i64;
                (bytes, (end < total).then_some(end))
            }
            _ => return Err(Error::Gone("download_expired")),
        };
        if next.is_none() {
            sqlx::query("DELETE FROM memory_data_downloads WHERE handle_hash=$1")
                .bind(&hash)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok((bytes, next))
    }

    /// Expired previews, handles and held exports go.
    pub async fn sweep(&self) -> Result<()> {
        sqlx::query("DELETE FROM memory_data_previews WHERE expires_at<clock_timestamp()")
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM memory_data_downloads WHERE expires_at<clock_timestamp()")
            .execute(&self.pool)
            .await?;
        sqlx::query("UPDATE memory_data_exports SET content=NULL WHERE content IS NOT NULL AND expires_at<clock_timestamp()")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Claims one queued job for the worker: (job, grant, operation).
    pub async fn claim(&self) -> Result<Option<(Uuid, Uuid, String, i32)>> {
        Ok(sqlx::query_as("UPDATE memory_data_jobs SET state='running',attempt=attempt+1,lease_until=clock_timestamp()+interval '1 hour',updated_at=clock_timestamp() \
            WHERE id=(SELECT id FROM memory_data_jobs WHERE state='queued' OR (state='running' AND lease_until<clock_timestamp()) ORDER BY created_at FOR UPDATE SKIP LOCKED LIMIT 1) \
            RETURNING id,grant_id,operation,attempt")
            .fetch_optional(&self.pool).await?)
    }
    pub async fn finish(&self, job: Uuid, state: &str, code: Option<&str>) -> Result<()> {
        sqlx::query("UPDATE memory_data_jobs SET state=$2,failure_code=$3,lease_until=NULL,revision=revision+1,updated_at=clock_timestamp() WHERE id=$1")
            .bind(job).bind(state).bind(code).execute(&self.pool).await?;
        Ok(())
    }
    async fn progress(&self, job: Uuid, progress: &[Value]) -> Result<()> {
        sqlx::query(
            "UPDATE memory_data_jobs SET progress=$2,updated_at=clock_timestamp() WHERE id=$1",
        )
        .bind(job)
        .bind(json!(progress))
        .execute(&self.pool)
        .await?;
        Ok(())
    }
    async fn lineages(&self, job: Uuid) -> Result<Vec<Uuid>> {
        Ok(
            sqlx::query_scalar("SELECT lineages FROM memory_data_jobs WHERE id=$1")
                .bind(job)
                .fetch_one(&self.pool)
                .await?,
        )
    }
    /// Progress against each family's total at start.
    async fn measure(
        &self,
        scope: &Scope,
        fence: &Fence,
        job: Uuid,
        lineages: &[Uuid],
        capability: &str,
        done: &str,
    ) -> Result<Vec<Value>> {
        let mut a = self.store.access(scope, fence, capability, false).await?;
        let remaining = Self::counts(&mut a, lineages).await?;
        a.commit().await?;
        let before: Value = sqlx::query_scalar("SELECT progress FROM memory_data_jobs WHERE id=$1")
            .bind(job)
            .fetch_one(&self.pool)
            .await?;
        let total = |family: &str| {
            before
                .as_array()
                .and_then(|p| p.iter().find(|e| e["family"] == family))
                .and_then(|e| e["total"].as_i64())
                .unwrap_or(0)
        };
        Ok(remaining
            .iter()
            .map(|(family, left)| {
                let all = total(family).max(*left);
                let completed = if capability == "memory.erase" {
                    all - left
                } else {
                    *left
                };
                let state = if capability == "memory.erase" && *left > 0 {
                    "running"
                } else {
                    done
                };
                json!({"family": family, "state": state, "completed": completed, "total": all})
            })
            .collect())
    }

    /// Builds and stores the export file.
    pub async fn export(&self, scope: &Scope, fence: &Fence, job: Uuid) -> Result<()> {
        let selected = self.lineages(job).await?;
        let mut a = self
            .store
            .access(scope, fence, "memory.export", false)
            .await?;
        sqlx::query("SET LOCAL statement_timeout='10min'")
            .execute(&mut *a.tx)
            .await?;
        let (tenant, binding) = (a.scope.tenant_id, a.scope.binding_id);
        // EX-95: a lineage fenced since the preview is left out even while its
        // erase is still cleaning its rows (a partial erase keeps the fence).
        let lineages: Vec<Uuid> = sqlx::query_scalar("SELECT l FROM unnest($2::uuid[]) l WHERE NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=$1 AND f.lineage_id=l) ORDER BY l")
            .bind(tenant).bind(&selected).fetch_all(&mut *a.tx).await?;
        let sensitivities = a.scope.sensitivities.clone();
        let versions: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('id',v.id,'lineage_id',v.lineage_id,'revision',v.revision,'status',v.status,'sensitivity',v.sensitivity,'is_latest',v.is_latest,'predecessor_id',v.predecessor_id,'successor_id',v.successor_id,'created_at',v.created_at,'recorded_from',v.recorded_from,'recorded_until',v.recorded_until,'record',v.payload,\
            'sources',coalesce((SELECT jsonb_agg(jsonb_build_object('id',s.id,'incarnation_id',s.incarnation_id,'source',s.payload) ORDER BY s.id) FROM memory_item_sources s WHERE s.tenant_id=v.tenant_id AND s.item_id=v.id AND s.payload IS NOT NULL),'[]'::jsonb)) \
            FROM memory_item_versions v WHERE v.tenant_id=$1 AND v.binding_id=$2 AND v.lineage_id=ANY($3) AND v.payload IS NOT NULL AND v.sensitivity=ANY($4) ORDER BY v.lineage_id,v.revision")
            .bind(tenant).bind(binding).bind(&lineages).bind(&sensitivities).fetch_all(&mut *a.tx).await?;
        let entities: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('id',n.id,'kind',n.kind,'name',n.canonical_name) FROM memory_graph_entities n WHERE n.binding_id=$2 AND n.id IN (SELECT m.entity_id FROM memory_graph_memberships m JOIN memory_graph_evidence e ON e.id=m.evidence_id WHERE e.binding_id=$2 AND e.tenant_id=$1 AND (e.lineage=ANY($3) OR e.lineages && $3)) ORDER BY n.id")
            .bind(tenant).bind(binding).bind(&lineages).fetch_all(&mut *a.tx).await?;
        let links: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('id',r.id,'source_entity_id',r.source_entity_id,'target_entity_id',r.target_entity_id,'relation_kind',r.relation_kind,'confidence',r.confidence,'valid_from',r.valid_from,'valid_until',r.valid_until,'evidence_lineage',e.lineage) FROM memory_graph_relations r JOIN memory_graph_evidence e ON e.id=r.evidence_id WHERE e.binding_id=$2 AND e.tenant_id=$1 AND (e.lineage=ANY($3) OR e.lineages && $3) ORDER BY r.id")
            .bind(tenant).bind(binding).bind(&lineages).fetch_all(&mut *a.tx).await?;
        let reviews: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('candidate_id',r.candidate_id,'action',r.action,'created_at',r.created_at,'decision',r.payload) FROM memory_write_reviews r JOIN memory_write_candidates c ON c.id=r.candidate_id WHERE c.tenant_id=$1 AND c.binding_id=$2 AND c.lineages && $3 AND r.payload IS NOT NULL ORDER BY r.created_at,r.id")
            .bind(tenant).bind(binding).bind(&lineages).fetch_all(&mut *a.tx).await?;
        let file = json!({
            "format": "tricktic-memory-export",
            "version": 1,
            "exported_at": time::OffsetDateTime::now_utc().unix_timestamp(),
            "project": {"binding_id": scope.binding_id, "scope_type": scope.scope_type, "project": scope.upstream_project_id},
            "excluded": ["credentials", "connected agents' private files", "embeddings and model artifacts"],
            "memory_versions": versions,
            "graph": {"entities": entities, "links": links},
            "review_decisions": reviews,
        });
        let bytes = serde_json::to_vec_pretty(&file)?;
        if bytes.len() > EXPORT_LIMIT {
            return Err(Error::Invalid("export_too_large"));
        }
        // EX-95: the file is stored in the same transaction that read it, under
        // the binding's lock. An erasure fenced after the read waits for this
        // row and its trigger revokes it; one fenced before fails this access.
        sqlx::query("INSERT INTO memory_data_exports(job_id,binding_id,content,byte_count,digest,expires_at) VALUES($1,$2,$3,$4,$5,clock_timestamp()+make_interval(hours=>$6)) ON CONFLICT(job_id) DO UPDATE SET content=EXCLUDED.content,byte_count=EXCLUDED.byte_count,digest=EXCLUDED.digest,expires_at=EXCLUDED.expires_at,revoked_at=NULL,created_at=clock_timestamp()")
            .bind(job).bind(scope.binding_id).bind(&bytes).bind(bytes.len() as i64).bind(super::sha256_hex(&bytes)).bind(EXPORT_HOURS as i32)
            .execute(&mut *a.tx).await?;
        a.commit().await?;
        let progress = self
            .measure(scope, fence, job, &lineages, "memory.export", "completed")
            .await?;
        self.progress(job, &progress).await?;
        Ok(())
    }

    /// Fences one chunk of lineages through the item store's own erasure
    /// preview and confirmation. `principal` is current; the fence advances.
    pub async fn fence_chunk(&self, scope: &Scope, fence: &Fence, job: Uuid) -> Result<bool> {
        let lineages = self.lineages(job).await?;
        let open: Vec<Uuid> = sqlx::query_scalar("SELECT l FROM unnest($2::uuid[]) l WHERE NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=$1 AND f.lineage_id=l) ORDER BY l LIMIT $3")
            .bind(scope.tenant_id).bind(&lineages).bind(CHUNK as i64).fetch_all(&self.pool).await?;
        if open.is_empty() {
            return Ok(false);
        }
        let selector = ItemSelector::Lineages { lineage_ids: open };
        once_more_after_deadlock(|| self.fence_open(scope, fence, job, selector.clone())).await?;
        Ok(true)
    }
    async fn fence_open(
        &self,
        scope: &Scope,
        fence: &Fence,
        job: Uuid,
        selector: ItemSelector,
    ) -> crate::memory::store::items::Result<()> {
        let mut a = self
            .store
            .access(scope, fence, "memory.erase", true)
            .await?;
        let closure = a.closure(&selector).await?;
        let preview = a
            .preview(
                "erasure",
                json!({"selector": selector, "lineages": closure}),
            )
            .await?;
        let fence_job = Uuid::new_v4();
        a.fence_erasure(
            selector,
            Confirmation {
                preview_id: preview.id,
                digest: preview.digest,
            },
            fence_job,
            fence.deletion_watermark + 1,
        )
        .await?;
        sqlx::query("UPDATE memory_data_jobs SET fence_jobs=fence_jobs||$2,updated_at=clock_timestamp() WHERE id=$1")
            .bind(job)
            .bind(fence_job)
            .execute(&mut *a.tx)
            .await?;
        a.commit().await?;
        Ok(())
    }

    /// Erases and verifies every family for every fence this job made.
    /// Returns the stage that failed, if any.
    pub async fn clean(
        &self,
        scope: &Scope,
        fence: &Fence,
        job: Uuid,
        selection: AuthoritySelection,
    ) -> Result<Option<&'static str>> {
        let fences: Vec<Uuid> =
            sqlx::query_scalar("SELECT fence_jobs FROM memory_data_jobs WHERE id=$1")
                .bind(job)
                .fetch_one(&self.pool)
                .await?;
        let families = LocalFamilies::open(self.pool.clone(), selection);
        let mut failed = None;
        let mut verified = LocalFamilies::FAMILY_COUNT;
        for fence_job in &fences {
            match families.reconcile_job(scope, fence, *fence_job).await {
                Ok(observations) => {
                    verified = verified.min(
                        observations
                            .iter()
                            .filter(|o| o.state != State::Pending)
                            .count() as i64,
                    );
                }
                Err(failure) => {
                    failed.get_or_insert(failure.stage());
                    verified = 0;
                }
            }
        }
        let lineages = self.lineages(job).await?;
        let mut progress = self
            .measure(scope, fence, job, &lineages, "memory.erase", "completed")
            .await?;
        if progress.iter().any(|p| p["state"] == "running") {
            failed.get_or_insert("family_items");
        }
        progress.push(json!({"family": "managed_copies", "state": if failed.is_none() { "completed" } else { "failed" }, "completed": verified, "total": LocalFamilies::FAMILY_COUNT}));
        self.progress(job, &progress).await?;
        Ok(failed)
    }
}

fn merge(body: &mut Value, extra: Value) {
    if let (Some(body), Value::Object(extra)) = (body.as_object_mut(), extra) {
        body.extend(extra);
    }
}
