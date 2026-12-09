use super::*;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(in crate::memory::jobs::processing) struct Evidence {
    pub reference: SourceRef,
    pub title: String,
    pub content: String,
    pub document: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(in crate::memory::jobs::processing) struct Snapshot {
    pub applicability: Applicability,
    pub sensitivity: String,
    pub evidence: Vec<Evidence>,
    pub target_lineage: Option<Uuid>,
}
impl Snapshot {
    pub fn document(&self) -> bool {
        self.evidence.iter().any(|e| e.document)
    }
    pub fn sources(&self) -> Vec<SourceRef> {
        self.evidence.iter().map(|e| e.reference.clone()).collect()
    }
}
/// EX-202: a session handoff carries one Writer part of the conversation
/// (up to `capture::SUMMARY_BYTES`), JSON-encoded with its file and command
/// lists; every other source keeps the old 16 KiB.
const CAPTURE_CONTENT_BYTES: usize = 65_536;
const CONTENT_BYTES: usize = 16_384;
/// A snapshot of session handoffs only, encoded once more: it leaves room
/// under the session input limit for the Judge's candidates.
const SESSION_SNAPSHOT_BYTES: usize = 98_304;
const SNAPSHOT_BYTES: usize = 24_000;
pub(in crate::memory::jobs::processing) async fn load(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    options: &Options,
    reflection: bool,
) -> jobs::Result<Snapshot> {
    if r.sources.is_empty() || r.sources.len() > 30 || r.fence.mode != Mode::Learn || r.fence.paused
    {
        return Err(jobs::Error::Denied);
    }
    let mut applicability = None;
    let mut sensitivity = "normal".to_owned();
    let mut evidence = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for src in &r.sources {
        // Repeating one accepted item or excerpt is not corroboration.
        if !seen.insert((src.family.as_str(), src.id.as_str())) {
            return Err(jobs::Error::Denied);
        }
        let erased:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=$2 OR source_incarnation=$3))")
            .bind(r.scope.tenant_id).bind(src.lineage).bind(src.incarnation).fetch_one(&mut **tx).await?;
        if erased {
            return Err(jobs::Error::Denied);
        }
        let (app, title, content, sensitive, document) = match src.family.as_str() {
            "capture" if !reflection => {
                crate::memory::capture::worker::CaptureSources
                    .validate(tx, r, src)
                    .await?;
                let (payload,observation):(Value,Value)=sqlx::query_as("SELECT h.payload,h.observation FROM memory_capture_handoffs h JOIN memory_capture_admissions a ON a.id=h.admission_id JOIN memory_capture_sources s ON s.id=h.source_id WHERE h.id=$1 AND h.payload IS NOT NULL AND NOT a.revoked AND a.fence=$2 AND s.client_version=1 FOR SHARE OF a,h,s")
                    .bind(src.id.parse::<Uuid>().map_err(|_|jobs::Error::Invalid)?).bind(serde_json::to_value(&r.fence)?).fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Denied)?;
                let app = crate::memory::capture::applicability(observation)?;
                let app = if options.binding_applicability {
                    binding_wide(tx, r, src).await?
                } else {
                    app
                };
                (
                    app,
                    "Working-set handoff".into(),
                    serde_json::to_string(&payload["handoff"])?,
                    "normal".into(),
                    false,
                )
            }
            "documents" if !reflection => {
                crate::memory::documents::family::DocumentSources
                    .validate(tx, r, src)
                    .await?;
                let (title,content):(String,String)=sqlx::query_as("SELECT s.title,h.excerpt FROM memory_document_sources s JOIN memory_document_handoffs h ON h.source_id=s.id WHERE s.id=$1 AND h.id=$2 AND h.excerpt IS NOT NULL FOR SHARE OF h")
                    .bind(src.id.parse::<Uuid>().map_err(|_|jobs::Error::Invalid)?).bind(options.document_handoff.ok_or(jobs::Error::Invalid)?).fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Denied)?;
                let app = if let Some(repository_id) = r.scope.repository_id {
                    Applicability::Project { repository_id }
                } else if r.scope.scope_type == "global_user" {
                    Applicability::OwnerPreference
                } else {
                    return Err(jobs::Error::Denied);
                };
                (app, title, content, "normal".into(), true)
            }
            "items" => {
                let record = item(tx, r, src).await?;
                if reflection
                    && (record.trust_tier == "derived_untrusted"
                        || record.review_status != "approved"
                        || record.kind == "episodic")
                {
                    return Err(jobs::Error::Denied);
                }
                (
                    record.applicability,
                    record.title,
                    record.content,
                    record.sensitivity,
                    false,
                )
            }
            _ => return Err(jobs::Error::Unavailable),
        };
        // Mixed worktrees/project-wide facts require an explicit reviewed
        // promotion before processing; intersection is never guessed from paths.
        if applicability.as_ref().is_some_and(|a| a != &app) {
            return Err(jobs::Error::Denied);
        }
        applicability = Some(app);
        if rank(&sensitive) > rank(&sensitivity) {
            sensitivity = sensitive;
        }
        let limit = if src.family == "capture" {
            CAPTURE_CONTENT_BYTES
        } else {
            CONTENT_BYTES
        };
        let secret = if src.family == "capture" {
            domain::embedded_handoff(&content).map_or_else(
                || domain::raw_secret_signal(&content),
                |v| domain::handoff_secret_signal(&v),
            )
        } else {
            domain::raw_secret_signal(&content)
        };
        if content.len() > limit || secret.is_some() || domain::raw_secret_signal(&title).is_some()
        {
            return Err(jobs::Error::Invalid);
        }
        evidence.push(Evidence {
            reference: src.clone(),
            title,
            content,
            document,
        });
    }
    let applicability = applicability.ok_or(jobs::Error::Invalid)?;
    let target_lineage = if let Some(target) = &options.supersedes {
        if target.id.is_empty() || target.id.len() > 256 || target.revision < 1 {
            return Err(jobs::Error::Invalid);
        }
        let value:Value=sqlx::query_scalar("SELECT payload FROM memory_item_versions v WHERE tenant_id=$1 AND binding_id=$2 AND id=$3 AND payload IS NOT NULL AND sensitivity=ANY($4) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=v.tenant_id AND e.lineage_id=v.lineage_id) FOR SHARE OF v")
            .bind(r.scope.tenant_id).bind(r.scope.binding_id).bind(&target.id).bind(&r.scope.sensitivities).fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Denied)?;
        let record: Record = serde_json::from_value(value)?;
        if record.applicability != applicability
            || record.sensitivity != sensitivity
            || record.status == "deleted"
            || record.deleted_at.is_some()
        {
            return Err(jobs::Error::Denied);
        }
        Some(record.lineage_id)
    } else {
        None
    };
    let snapshot = Snapshot {
        applicability,
        sensitivity,
        evidence,
        target_lineage,
    };
    let limit = if snapshot
        .evidence
        .iter()
        .all(|e| e.reference.family == "capture")
    {
        SESSION_SNAPSHOT_BYTES
    } else {
        SNAPSHOT_BYTES
    };
    if serde_json::to_vec(&snapshot)?.len() > limit {
        return Err(jobs::Error::Invalid);
    }
    Ok(snapshot)
}
fn rank(s: &str) -> u8 {
    match s {
        "sensitive" => 2,
        "internal" => 1,
        _ => 0,
    }
}
/// Only a session registered as binding-wide widens; the binding itself then
/// decides between project and global applicability.
async fn binding_wide(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    src: &SourceRef,
) -> jobs::Result<Applicability> {
    let wide:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_capture_handoffs h JOIN memory_capture_sources s ON s.id=h.source_id WHERE h.id=$1 AND s.binding_id=$2 AND s.binding_wide)")
        .bind(src.id.parse::<Uuid>().map_err(|_| jobs::Error::Invalid)?).bind(r.scope.binding_id).fetch_one(&mut **tx).await?;
    match (wide, r.scope.repository_id, r.scope.scope_type.as_str()) {
        (true, Some(repository_id), "project") => Ok(Applicability::Project { repository_id }),
        (true, None, "global_user") => Ok(Applicability::OwnerPreference),
        _ => Err(jobs::Error::Denied),
    }
}
async fn item(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    src: &SourceRef,
) -> jobs::Result<Record> {
    let value:Value=sqlx::query_scalar("SELECT v.payload FROM memory_item_versions v JOIN memory_item_sources s ON s.tenant_id=v.tenant_id AND s.item_id=v.id WHERE v.tenant_id=$1 AND v.binding_id=$2 AND v.id=$3 AND v.revision=$4 AND v.lineage_id=$5 AND s.incarnation_id=$6 AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL AND v.sensitivity=ANY($7) AND s.payload IS NOT NULL AND coalesce(s.payload->>'revoked','false')<>'true' AND coalesce(s.payload->'metadata'->>'revoked','false')<>'true' AND s.payload->>'deleted_at' IS NULL FOR SHARE OF v,s")
        .bind(r.scope.tenant_id).bind(r.scope.binding_id).bind(&src.id).bind(src.revision).bind(src.lineage).bind(src.incarnation).bind(&r.scope.sensitivities).fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Denied)?;
    let rec: Record = serde_json::from_value(value)?;
    if rec.scope_type != r.scope.scope_type
        || rec.scope_id != r.scope.upstream_project_id
        || rec.deleted_at.is_some()
        || match &rec.applicability {
            Applicability::Project { repository_id } => {
                Some(*repository_id) != r.scope.repository_id
            }
            Applicability::Workspace { observation } => {
                Some(observation.repository_id) != r.scope.repository_id
            }
            _ => false,
        }
        || !domain::policy::applicable(
            &rec,
            &domain::policy::Selection {
                business_context_id: crate::memory::domain::policy::business_context(&r.scope),
                workspace_id: r.workspace_id,
                observation_id: r.observation_id,
                include_historical_workspaces: false,
            },
        )
        || matches!(rec.applicability, Applicability::Quarantine)
        || domain::timestamp(&rec.valid_from).map_or(true, |t| t > OffsetDateTime::now_utc())
        || rec
            .valid_until
            .as_deref()
            .is_some_and(|s| domain::timestamp(s).is_ok_and(|t| t <= OffsetDateTime::now_utc()))
        || rec
            .expires_at
            .as_deref()
            .is_some_and(|s| domain::timestamp(s).is_ok_and(|t| t <= OffsetDateTime::now_utc()))
    {
        return Err(jobs::Error::Denied);
    }
    Ok(rec)
}
