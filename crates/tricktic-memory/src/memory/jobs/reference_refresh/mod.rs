//! Reference-only worker. A missing scoped repository port stays unavailable.
use crate::memory::{
    jobs::{
        self,
        registry::{Descriptor, Failure, Handler, PurposeClass, Registry, Step},
        Context,
    },
    ports::Repository,
    reference::{self, Commits, Identity},
};
use memory_protocol::{memory::jobs::Reference, Uuid};
use serde_json::{json, Value};
use sqlx::{Postgres, Row, Transaction};
use std::sync::Arc;
pub fn register(registry: &mut Registry, repository: Arc<dyn Repository>) -> jobs::Result<()> {
    registry.source("references", Arc::new(reference::ReferenceSources))?;
    registry.register(
        Descriptor {
            kind: "memory.reference_refresh",
            capability: "memory.manage_content",
            purpose: PurposeClass::Learning,
        },
        Arc::new(Refresh { repository }),
    )
}
struct Refresh {
    repository: Arc<dyn Repository>,
}
#[async_trait::async_trait]
impl Handler for Refresh {
    async fn execute(&self, ctx: &Context, payload: &Value) -> std::result::Result<Step, Failure> {
        let identity: Identity =
            serde_json::from_value(payload["identity"].clone()).map_err(|_| Failure::Permanent)?;
        let commits: Commits =
            serde_json::from_value(payload["commits"].clone()).map_err(|_| Failure::Permanent)?;
        let excluded: Vec<String> = serde_json::from_value(payload["excluded_paths"].clone())
            .map_err(|_| Failure::Permanent)?;
        let mut result = ctx
            .repository(self.repository.as_ref(), &identity, &commits, &excluded)
            .await?;
        // Treat a host adapter as untrusted data; it cannot invent a different snapshot.
        if result["identity"] != payload["identity"]
            || result["commits"] != payload["commits"]
            || result["page"] != json!(ctx.checkpoint())
        {
            return Err(Failure::InvalidOutput);
        }
        let entries = result["entries"].as_array().ok_or(Failure::InvalidOutput)?;
        if entries.len() > 100 {
            return Err(Failure::InvalidOutput);
        }
        for e in entries {
            let path = e["source_path"].as_str().ok_or(Failure::InvalidOutput)?;
            if !reference::valid_path(path)
                || excluded
                    .iter()
                    .any(|p| path == p || path.starts_with(&format!("{p}/")))
                || crate::memory::domain::raw_secret_signal(
                    &serde_json::to_string(e).map_err(|_| Failure::InvalidOutput)?,
                )
                .is_some()
            {
                return Err(Failure::Refused);
            }
            let anchor = e["payload"]["anchor"]["path"]
                .as_str()
                .ok_or(Failure::InvalidOutput)?;
            if anchor != path
                || e["payload"]["derived_from_commit"] != json!(commits.main)
                || e["key"] != e["payload"]["id"]
            {
                return Err(Failure::InvalidOutput);
            }
            match e["kind"].as_str() {
                Some("row") => {
                    let r: reference::parser::ReferenceRow =
                        serde_json::from_value(e["payload"].clone())
                            .map_err(|_| Failure::InvalidOutput)?;
                    if r.summary_provenance != "deterministic_source"
                        || r.anchor.line_start == 0
                        || r.anchor.line_end < r.anchor.line_start
                        || r.index_kind == reference::parser::ReferenceIndexKind::Board
                            && commits.board.as_ref() != Some(&r.source_revision)
                    {
                        return Err(Failure::InvalidOutput);
                    }
                }
                Some("edge") => {
                    let _: reference::parser::ReferenceEdge =
                        serde_json::from_value(e["payload"].clone())
                            .map_err(|_| Failure::InvalidOutput)?;
                }
                _ => return Err(Failure::InvalidOutput),
            }
        }
        let done = result["done"].as_bool().ok_or(Failure::InvalidOutput)?;
        if result["sections"].as_array().is_none_or(|v| v.len() != 7)
            || !result["coverage"].is_array()
        {
            return Err(Failure::InvalidOutput);
        }
        let mut kinds = std::collections::BTreeSet::new();
        for section in result["sections"].as_array().unwrap() {
            let kind: reference::parser::ReferenceIndexKind =
                serde_json::from_value(section["kind"].clone())
                    .map_err(|_| Failure::InvalidOutput)?;
            if !kinds.insert(kind)
                || !matches!(
                    section["status"].as_str(),
                    Some("complete" | "partial" | "unavailable")
                )
                || section["row_count"].as_u64().is_none_or(|c| c > 100_000)
                || section["edge_count"].as_u64().is_none_or(|c| c > 100_000)
                || (!section["error"].is_null()
                    && !matches!(
                        section["error"].as_str(),
                        Some("source_unavailable" | "partial_source_coverage")
                    ))
            {
                return Err(Failure::InvalidOutput);
            }
        }
        if result["coverage"].as_array().unwrap().len() > 32
            || result["coverage"].as_array().unwrap().iter().any(|c| {
                !matches!(
                    c.as_str(),
                    Some(
                        "run_history_unavailable"
                            | "bounded_git_history"
                            | "excluded_sources"
                            | "unsupported_git_entry"
                            | "source_size_limit"
                            | "non_utf8_source"
                            | "static_route_coverage"
                    )
                )
            })
        {
            return Err(Failure::InvalidOutput);
        }
        result["job_id"] = json!(ctx.job_id());
        Ok(Step { done, result })
    }
    async fn commit(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        v: &Value,
    ) -> jobs::Result<()> {
        if r.sources.len() != 1 {
            return Err(jobs::Error::Invalid);
        }
        let source = &r.sources[0];
        let source_row = reference::admit(tx, r, source).await?;
        if source_row.try_get::<Value, _>("identity")? != v["identity"] {
            return Err(jobs::Error::Conflict);
        }
        if source_row.try_get::<Option<Value>, _>("observed")? != Some(v["commits"].clone())
            || !source_row.try_get::<bool, _>("observed_available")?
        {
            return Err(jobs::Error::Conflict);
        }
        let job: Uuid = serde_json::from_value(v["job_id"].clone())?;
        let page = v["page"].as_i64().ok_or(jobs::Error::Invalid)?;
        if page == 0 {
            // Retain prior published snapshot throughout interrupted refresh.
            sqlx::query("INSERT INTO memory_reference_snapshots(id,source_id,source_revision,incarnation,lineage,commits,sections,coverage,deletion_watermark) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
                .bind(job).bind(source.id.parse::<Uuid>().map_err(|_|jobs::Error::Invalid)?).bind(source.revision).bind(source.incarnation).bind(source.lineage).bind(&v["commits"]).bind(&v["sections"]).bind(&v["coverage"]).bind(r.fence.deletion_watermark).execute(&mut **tx).await?;
            sqlx::query("INSERT INTO memory_reference_staging(job_id,snapshot_id) VALUES($1,$1)")
                .bind(job)
                .execute(&mut **tx)
                .await?;
        }
        let next: i64 = sqlx::query_scalar(
            "SELECT next_page FROM memory_reference_staging WHERE job_id=$1 FOR UPDATE",
        )
        .bind(job)
        .fetch_one(&mut **tx)
        .await?;
        if next != page {
            return Err(jobs::Error::Conflict);
        }
        let (sections, commits): (Value, Value) =
            sqlx::query_as("SELECT sections,commits FROM memory_reference_snapshots WHERE id=$1")
                .bind(job)
                .fetch_one(&mut **tx)
                .await?;
        if sections != v["sections"] || commits != v["commits"] {
            return Err(jobs::Error::Conflict);
        }
        for e in v["entries"].as_array().ok_or(jobs::Error::Invalid)? {
            sqlx::query("INSERT INTO memory_reference_entries(snapshot_id,key,kind,source_path,payload) VALUES($1,$2,$3,$4,$5)")
                .bind(job).bind(e["key"].as_str()).bind(e["kind"].as_str()).bind(e["source_path"].as_str()).bind(&e["payload"]).execute(&mut **tx).await?;
        }
        sqlx::query("UPDATE memory_reference_staging SET next_page=next_page+1 WHERE job_id=$1")
            .bind(job)
            .execute(&mut **tx)
            .await?;
        if v["done"] == true {
            for section in sections.as_array().ok_or(jobs::Error::Invalid)? {
                for (kind, field) in [("row", "row_count"), ("edge", "edge_count")] {
                    let count:i64=sqlx::query_scalar("SELECT count(*) FROM memory_reference_entries WHERE snapshot_id=$1 AND kind=$2 AND payload->>'index_kind'=$3")
                        .bind(job).bind(kind).bind(section["kind"].as_str()).fetch_one(&mut **tx).await?;
                    if Some(count) != section[field].as_i64() {
                        return Err(jobs::Error::Invalid);
                    }
                }
            }
            sqlx::query("UPDATE memory_reference_snapshots SET published=false WHERE source_id=$1 AND published").bind(source.id.parse::<Uuid>().map_err(|_|jobs::Error::Invalid)?).execute(&mut **tx).await?;
            sqlx::query("UPDATE memory_reference_snapshots SET published=true,indexed_at=clock_timestamp() WHERE id=$1").bind(job).execute(&mut **tx).await?;
            sqlx::query("DELETE FROM memory_reference_staging WHERE job_id=$1")
                .bind(job)
                .execute(&mut **tx)
                .await?;
            sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1").bind(r.scope.binding_id).execute(&mut **tx).await?;
        }
        Ok(())
    }
}
