//! Standalone legacy definitions and history, never host or execution authority.
use super::*;
use serde_json::json;
use std::collections::BTreeSet;

pub const VERSION: &str = "tricktic.memory.metrix_standalone_history.v1";
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub native_id: Uuid,
    pub source_id: String,
    pub sha256: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub contract_version: String,
    pub source_head: String,
    pub source_manifest_sha256: String,
    pub snapshot_id: Uuid,
    pub mapping: Mapping,
    pub rows: Vec<Receipt>,
    pub production_ready: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Row {
    pub native_id: Uuid,
    pub source_id: String,
    pub sha256: String,
    pub original: Value,
    pub history: Vec<Value>,
    pub relation: String,
    pub execution_authorized: bool,
}
impl Manifest {
    fn validate(&self, s: &Scope, f: &Fence) -> Result<()> {
        super::Manifest {
            contract_version: super::VERSION.into(),
            source_head: self.source_head.clone(),
            source_manifest_sha256: self.source_manifest_sha256.clone(),
            snapshot_id: self.snapshot_id,
            mapping: self.mapping.clone(),
            groups: vec![],
            deletions: vec![],
            production_ready: self.production_ready,
        }
        .validate(s, f)?;
        if !s.sensitivities.iter().any(|v| v == "sensitive") {
            return Err(Error::Denied);
        }
        if self.contract_version != VERSION || self.rows.len() > 100_000 {
            return Err(Error::Invalid);
        }
        let mut seen = BTreeSet::new();
        for r in &self.rows {
            if r.source_id.is_empty()
                || r.source_id.len() > 4096
                || !hash(&r.sha256)
                || r.native_id
                    != stable_id(
                        "standalone_history",
                        &self.mapping.source_owner,
                        &r.source_id,
                    )
                || !seen.insert(r.native_id)
            {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }
}
async fn prerequisites(a: &mut Access, p: &Manifest) -> Result<()> {
    let saved: Option<Value> = sqlx::query_scalar(
        "SELECT manifest FROM memory_metrix_imports WHERE binding_id=$1 AND completed",
    )
    .bind(a.scope.binding_id)
    .fetch_optional(&mut *a.tx)
    .await?;
    let saved = saved.ok_or(Error::Incomplete)?;
    if saved["snapshot_id"] != json!(p.snapshot_id)
        || saved["source_head"] != p.source_head
        || saved["source_manifest_sha256"] != p.source_manifest_sha256
        || saved["mapping"] != json!(p.mapping)
    {
        return Err(Error::Conflict);
    }
    Ok(())
}
async fn saved_plan(a: &mut Access, p: &Manifest) -> Result<()> {
    prerequisites(a, p).await?;
    let saved: Option<Value> = sqlx::query_scalar(
        "SELECT manifest FROM memory_metrix_standalone_history_imports WHERE binding_id=$1",
    )
    .bind(a.scope.binding_id)
    .fetch_optional(&mut *a.tx)
    .await?;
    if saved.as_ref() != Some(&json!(p)) {
        return Err(Error::Conflict);
    }
    Ok(())
}
async fn validate_row(a: &mut Access, row: &Row) -> Result<()> {
    if row.execution_authorized
        || !hash(&row.sha256)
        || row.relation != "memory_pointers"
        || row.original["owner_id"] != a.scope.upstream_owner_id
        || row.source_id
            != serde_json::to_string(&[
                row.relation.as_str(),
                row.original["id"].as_str().ok_or(Error::Invalid)?,
            ])?
        || row.native_id
            != stable_id(
                "standalone_history",
                &a.scope.upstream_owner_id,
                &row.source_id,
            )
    {
        return Err(Error::Invalid);
    }
    let kind = "pointer";
    super::operational::validate_standalone(
        &json!({"kind":kind,
        "source":{"original":row.original,"sha256":row.sha256},
        "history":row.history,"execution_authorized":row.execution_authorized}),
        &a.scope,
    )?;
    let erased: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1)",
    )
    .bind(a.scope.tenant_id)
    .fetch_one(&mut *a.tx)
    .await?;
    if erased {
        return Err(Error::Conflict);
    }
    Ok(())
}

impl ItemStore {
    pub async fn begin_metrix_standalone_history(
        &self,
        s: &Scope,
        f: &Fence,
        p: &Manifest,
    ) -> Result<()> {
        p.validate(s, f)?;
        let mut a = self.migration_access(s, f, p).await?;
        prerequisites(&mut a, p).await?;
        sqlx::query("INSERT INTO memory_metrix_standalone_history_imports(binding_id,manifest) VALUES($1,$2) ON CONFLICT DO NOTHING")
            .bind(s.binding_id).bind(json!(p)).execute(&mut *a.tx).await?;
        saved_plan(&mut a, p).await?;
        a.commit().await
    }
    pub async fn import_metrix_standalone_history_row(
        &self,
        s: &Scope,
        f: &Fence,
        p: &Manifest,
        raw: &str,
    ) -> Result<()> {
        p.validate(s, f)?;
        if raw.len() > 16 * 1024 * 1024 {
            return Err(Error::Invalid);
        }
        let row: Row = serde_json::from_str(raw)?;
        let receipt = p
            .rows
            .iter()
            .find(|r| r.native_id == row.native_id)
            .ok_or(Error::Invalid)?;
        if receipt.source_id != row.source_id || receipt.sha256 != sha256(raw.as_bytes()) {
            return Err(Error::Conflict);
        }
        let mut a = self.migration_access(s, f, p).await?;
        saved_plan(&mut a, p).await?;
        validate_row(&mut a, &row).await?;
        let payload = json!(row);
        let saved:Option<(Option<Value>,Option<String>,Option<String>)>=sqlx::query_as("SELECT payload,sha256,projection_sha256 FROM memory_metrix_standalone_history WHERE binding_id=$1 AND native_id=$2")
            .bind(s.binding_id).bind(row.native_id).fetch_optional(&mut *a.tx).await?;
        let projection = sha256(&serde_json::to_vec(&row)?);
        if let Some((saved, digest, stored_projection)) = saved {
            if saved.as_ref() != Some(&payload)
                || digest.as_deref() != Some(&receipt.sha256)
                || stored_projection.as_deref() != Some(&projection)
            {
                return Err(Error::Conflict);
            }
        } else {
            sqlx::query("INSERT INTO memory_metrix_standalone_history(binding_id,tenant_id,native_id,source_id,relation,payload,sha256,projection_sha256) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
                .bind(s.binding_id).bind(s.tenant_id).bind(row.native_id).bind(&row.source_id).bind(&row.relation).bind(payload)
                .bind(&receipt.sha256).bind(projection).execute(&mut *a.tx).await?;
            a.advance().await?;
        }
        a.commit().await
    }
    pub async fn finish_metrix_standalone_history(
        &self,
        s: &Scope,
        f: &Fence,
        p: &Manifest,
    ) -> Result<()> {
        p.validate(s, f)?;
        let mut a = self.migration_access(s, f, p).await?;
        verify_complete(&mut a, p).await?;
        sqlx::query(
            "UPDATE memory_metrix_standalone_history_imports SET completed=true WHERE binding_id=$1",
        )
        .bind(s.binding_id)
        .execute(&mut *a.tx)
        .await?;
        a.commit().await
    }
}

pub(super) async fn verify_complete(a: &mut Access, p: &Manifest) -> Result<()> {
    p.validate(&a.scope, &a.fence)?;
    let s = a.scope.clone();
    saved_plan(a, p).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_metrix_standalone_history WHERE binding_id=$1",
    )
    .bind(s.binding_id)
    .fetch_one(&mut *a.tx)
    .await?;
    if count != p.rows.len() as i64 {
        return Err(Error::Incomplete);
    }
    for receipt in &p.rows {
        let (payload,digest,projection):(Option<Value>,Option<String>,Option<String>)=sqlx::query_as("SELECT payload,sha256,projection_sha256 FROM memory_metrix_standalone_history WHERE binding_id=$1 AND native_id=$2")
                .bind(s.binding_id).bind(receipt.native_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::Incomplete)?;
        let row: Row = serde_json::from_value(payload.ok_or(Error::Conflict)?)?;
        if digest.as_deref() != Some(&receipt.sha256)
            || projection.as_deref() != Some(&sha256(&serde_json::to_vec(&row)?))
            || row.source_id != receipt.source_id
            || row.native_id != receipt.native_id
        {
            return Err(Error::Conflict);
        }
        validate_row(a, &row).await?;
    }
    Ok(())
}
