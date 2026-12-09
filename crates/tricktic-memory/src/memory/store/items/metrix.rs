//! Current-source migration into an explicitly inactive, independently scoped
//! target. A closed lineage is atomic; receipts make interrupted batches replayable.
//! This is an operator library seam, not a browser/agent import endpoint.
use super::*;
use memory_protocol::memory::{ActorKind, Mode};
use sha2::{Digest, Sha256};
pub mod candidates;
mod episodic;
pub mod feedback;
pub mod graph;
mod operational;
pub mod operator;
pub mod quality;
pub mod references;
pub mod standalone;

pub const VERSION: &str = "tricktic.memory.metrix_items.v2";
pub const SOURCE_HEAD: &str = "86a059afe8d184b43c5a9c34a0bfd26d67788a89";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Mapping {
    pub source_owner: String,
    pub source_scope_type: String,
    pub source_scope_id: String,
    pub target_tenant: Uuid,
    pub target_binding: Uuid,
    pub target_repository: Option<Uuid>,
    pub policy_epochs: Vec<i64>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GroupReceipt {
    pub lineage_id: Uuid,
    pub sha256: String,
    pub versions: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub contract_version: String,
    pub source_head: String,
    pub source_manifest_sha256: String,
    pub snapshot_id: Uuid,
    pub mapping: Mapping,
    pub groups: Vec<GroupReceipt>,
    pub deletions: Vec<Deletion>,
    pub production_ready: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Deletion {
    pub object_type: String,
    pub object_id: String,
    pub audit_id: String,
    pub deleted_at: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub lineage_id: Uuid,
    pub items: Vec<Version>,
}
fn sha256(raw: &[u8]) -> String {
    hex::encode(Sha256::digest(raw))
}
pub(in crate::memory) fn stable_id(kind: &str, owner: &str, source: &str) -> Uuid {
    let namespace = Uuid::parse_str("51392876-eed1-5420-80a5-ce65e71b2a7d").unwrap();
    let mut digest = sha1::Sha1::new();
    digest.update(namespace.as_bytes());
    digest.update(serde_json::to_vec(&[kind, owner, source]).unwrap());
    let mut bytes: [u8; 16] = digest.finalize()[..16].try_into().unwrap();
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}
fn hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
impl Manifest {
    fn validate(&self, scope: &Scope, fence: &Fence) -> Result<()> {
        let m = &self.mapping;
        if self.contract_version != VERSION
            || self.source_head != SOURCE_HEAD
            || self.production_ready
            || !hash(&self.source_manifest_sha256)
            || m.target_tenant != scope.tenant_id
            || m.target_binding != scope.binding_id
            || m.target_repository != scope.repository_id
            || m.source_owner != scope.upstream_owner_id
            || m.source_scope_type != scope.scope_type
            || m.source_scope_id != scope.upstream_project_id
            || m.policy_epochs != fence.policy_epochs
            || !matches!(m.source_scope_type.as_str(), "project" | "global_user")
            || m.source_owner.is_empty()
            || m.source_owner.chars().count() > 256
            || m.source_scope_id.is_empty()
            || m.source_scope_id.chars().count() > 256
            || m.policy_epochs.is_empty()
            || m.policy_epochs.iter().any(|epoch| *epoch < 0)
            || (m.source_scope_type == "global_user"
                && (m.target_repository.is_some() || m.source_scope_id != m.source_owner))
            || (m.source_scope_type == "project" && m.target_repository.is_none())
            || self.groups.len() > 100_000
            || self.deletions.len() > 100_000
        {
            return Err(Error::Invalid);
        }
        let mut ids = std::collections::BTreeSet::new();
        for group in &self.groups {
            if !ids.insert(group.lineage_id)
                || !hash(&group.sha256)
                || !(1..=1000).contains(&group.versions)
            {
                return Err(Error::Invalid);
            }
        }
        let mut audits = std::collections::BTreeSet::new();
        for deletion in &self.deletions {
            if !matches!(
                deletion.object_type.as_str(),
                "memory_item" | "memory_candidate"
            ) || !audits.insert(&deletion.audit_id)
                || [&deletion.object_id, &deletion.audit_id]
                    .iter()
                    .any(|id| id.is_empty() || id.len() > 256 || id.contains('\0'))
            {
                return Err(Error::Invalid);
            }
            timestamp(&deletion.deleted_at)?;
        }
        Ok(())
    }
}
/// A memory Metrix never classified is served by its own scope, exactly as
/// Metrix serves it: global history as owner preference, a project as that
/// project. Any other unverified applicability must stay quarantined.
pub(super) fn scope_served(record: &Record) -> bool {
    record.extensions.get("metrix_scope_applicability") == Some(&Value::Bool(true))
        && match &record.applicability {
            Applicability::OwnerPreference => record.scope_type == "global_user",
            Applicability::Project { .. } => record.scope_type == "project",
            _ => false,
        }
}
impl ItemStore {
    pub(super) async fn migration_access<T: Serialize>(
        &self,
        scope: &Scope,
        fence: &Fence,
        plan: &T,
    ) -> Result<Access> {
        if scope.actor_kind != ActorKind::Owner || fence.mode != Mode::Off || !fence.paused {
            return Err(Error::Denied);
        }
        if let Some(config) = self.context().import() {
            return config.access(self.pool.clone(), scope, fence, plan).await;
        }
        self.access(scope, fence, "memory.manage_content", true)
            .await
    }
    /// Persist a plan only into an empty target binding. Admission re-resolves
    /// scope/fence on every call, including retries. A receipt is never authority.
    pub async fn begin_metrix_import(
        &self,
        scope: &Scope,
        fence: &Fence,
        plan: &Manifest,
    ) -> Result<()> {
        plan.validate(scope, fence)?;
        let mut a = self.migration_access(scope, fence, plan).await?;
        // Tombstones are admitted before any content and never weakened by a
        // later snapshot. A populated target needs explicit erasure first.
        if !plan.deletions.is_empty() {
            sqlx::query(
                "SELECT pg_advisory_xact_lock(hashtextextended('metrix-deletion:'||$1,3403))",
            )
            .bind(&scope.upstream_owner_id)
            .execute(&mut *a.tx)
            .await?;
        }
        for deletion in &plan.deletions {
            let occupied:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_versions v JOIN memory_facade_accounts a ON a.id=v.tenant_id WHERE a.upstream_owner_id=$1 AND $2='memory_item' AND v.id=$3 AND v.payload IS NOT NULL) OR EXISTS(SELECT 1 FROM memory_write_candidates c JOIN memory_facade_accounts a ON a.id=c.tenant_id WHERE a.upstream_owner_id=$1 AND $2='memory_candidate' AND c.id=$3 AND c.payload IS NOT NULL)")
                .bind(&scope.upstream_owner_id).bind(&deletion.object_type).bind(&deletion.object_id).fetch_one(&mut *a.tx).await?;
            if occupied {
                return Err(Error::Conflict);
            }
            let saved:Option<(String,String,String,String,OffsetDateTime)>=sqlx::query_as("SELECT scope_type,scope_id,object_type,object_id,deleted_at FROM memory_metrix_tombstones WHERE source_owner=$1 AND audit_id=$2")
                .bind(&scope.upstream_owner_id).bind(&deletion.audit_id).fetch_optional(&mut *a.tx).await?;
            let expected = (
                scope.scope_type.clone(),
                scope.upstream_project_id.clone(),
                deletion.object_type.clone(),
                deletion.object_id.clone(),
                timestamp(&deletion.deleted_at)?,
            );
            if let Some(saved) = saved {
                if saved != expected {
                    return Err(Error::Conflict);
                }
            } else {
                sqlx::query("INSERT INTO memory_metrix_tombstones(source_owner,audit_id,scope_type,scope_id,object_type,object_id,deleted_at) VALUES($1,$2,$3,$4,$5,$6,$7)")
                    .bind(&scope.upstream_owner_id).bind(&deletion.audit_id).bind(&scope.scope_type).bind(&scope.upstream_project_id)
                    .bind(&deletion.object_type).bind(&deletion.object_id).bind(expected.4).execute(&mut *a.tx).await?;
            }
        }
        let value = serde_json::to_value(plan)?;
        let existing: Option<Value> =
            sqlx::query_scalar("SELECT manifest FROM memory_metrix_imports WHERE binding_id=$1")
                .bind(scope.binding_id)
                .fetch_optional(&mut *a.tx)
                .await?;
        if let Some(existing) = existing {
            if existing != value {
                return Err(Error::Conflict);
            }
        } else {
            let occupied: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM memory_item_versions WHERE binding_id=$1)",
            )
            .bind(scope.binding_id)
            .fetch_one(&mut *a.tx)
            .await?;
            if occupied {
                return Err(Error::Conflict);
            }
            sqlx::query("INSERT INTO memory_metrix_imports(binding_id,snapshot_id,manifest) VALUES($1,$2,$3)")
                .bind(scope.binding_id).bind(plan.snapshot_id).bind(value).execute(&mut *a.tx).await?;
        }
        a.commit().await
    }
    /// The digest covers the exact UTF-8 group bytes, avoiding serializer escape
    /// assumptions. Size, lineage, IDs and intervals are independently checked.
    pub async fn import_metrix_group(
        &self,
        scope: &Scope,
        fence: &Fence,
        plan: &Manifest,
        raw: &str,
    ) -> Result<()> {
        plan.validate(scope, fence)?;
        if raw.len() > 16 * 1024 * 1024 {
            return Err(Error::Invalid);
        }
        let group: Group = serde_json::from_str(raw)?;
        let position = plan
            .groups
            .iter()
            .position(|g| g.lineage_id == group.lineage_id)
            .ok_or(Error::Invalid)?;
        let expected = &plan.groups[position];
        if expected.sha256 != sha256(raw.as_bytes())
            || expected.versions != group.items.len() as i64
        {
            return Err(Error::Invalid);
        }
        if group.lineage_id
            != stable_id(
                "lineage",
                &plan.mapping.source_owner,
                &group.items[0].record.id,
            )
        {
            return Err(Error::Invalid);
        }
        for (index, v) in group.items.iter().enumerate() {
            let previous = index.checked_sub(1).map(|i| &group.items[i]);
            let next = group.items.get(index + 1);
            if v.record.lineage_id != group.lineage_id
                || v.record.revision != index as i64 + 1
                || v.record.predecessor_id.as_deref() != previous.map(|v| v.record.id.as_str())
                || v.successor_id.as_deref() != next.map(|v| v.record.id.as_str())
                || v.record.policy_epochs != plan.mapping.policy_epochs
                || v.record.lineage_parents.iter().any(|parent| {
                    !plan.groups[..position]
                        .iter()
                        .any(|g| &g.lineage_id == parent)
                })
                || v.record.scope_type != plan.mapping.source_scope_type
                || v.record.scope_id != plan.mapping.source_scope_id
                || (v.record.provenance_completeness != Completeness::Verified
                    && v.record.applicability != Applicability::Quarantine
                    && !scope_served(&v.record))
                || v.record
                    .extensions
                    .get("metrix_source_sha256")
                    .and_then(Value::as_str)
                    .is_none_or(|v| !hash(v))
            {
                return Err(Error::Invalid);
            }
            operational::validate(&v.record, &v.record.id, false, &plan.mapping.source_owner)?;
            episodic::validate(&v.record, &plan.mapping.source_owner)?;
            for source in &v.sources {
                if source.incarnation_id
                    != stable_id("source", &plan.mapping.source_owner, &source.id)
                {
                    return Err(Error::Invalid);
                }
            }
            if let Some(next) = next {
                if v.recorded_until.as_deref().map(timestamp).transpose()?
                    != Some(timestamp(&next.record.recorded_from)?)
                {
                    return Err(Error::Invalid);
                }
            }
        }
        let mut a = self.migration_access(scope, fence, plan).await?;
        let saved: Option<(Value, bool)> = sqlx::query_as(
            "SELECT manifest,completed FROM memory_metrix_imports WHERE binding_id=$1",
        )
        .bind(scope.binding_id)
        .fetch_optional(&mut *a.tx)
        .await?;
        let (saved, completed) = saved.ok_or(Error::NotFound)?;
        if saved != serde_json::to_value(plan)? {
            return Err(Error::Conflict);
        }
        let prior: Option<String> = sqlx::query_scalar(
            "SELECT sha256 FROM memory_metrix_import_groups WHERE binding_id=$1 AND lineage_id=$2",
        )
        .bind(scope.binding_id)
        .bind(group.lineage_id)
        .fetch_optional(&mut *a.tx)
        .await?;
        if let Some(prior) = prior {
            if prior != expected.sha256 {
                return Err(Error::Conflict);
            }
            // Reauthorize even a successful lost-response retry; never revive an
            // erased group or overwrite post-import changes.
            verify_group(&mut a, &group).await?;
        } else {
            if completed {
                return Err(Error::Conflict);
            }
            // Topological plan order is also enforced against durable receipts;
            // submitting a child first must not create incomplete deletion closure.
            for parent in group.items.iter().flat_map(|v| &v.record.lineage_parents) {
                let present: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_metrix_import_groups WHERE binding_id=$1 AND lineage_id=$2)")
                    .bind(scope.binding_id).bind(parent).fetch_one(&mut *a.tx).await?;
                if !present {
                    return Err(Error::Incomplete);
                }
            }
            for v in &group.items {
                let deleted:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_metrix_tombstones WHERE source_owner=$1 AND object_type='memory_item' AND object_id=$2)")
                    .bind(&scope.upstream_owner_id).bind(&v.record.id).fetch_one(&mut *a.tx).await?;
                if deleted {
                    return Err(Error::Conflict);
                }
                a.insert_history(v).await?;
            }
            sqlx::query("INSERT INTO memory_metrix_import_groups(binding_id,lineage_id,sha256,versions) VALUES($1,$2,$3,$4)")
                .bind(scope.binding_id).bind(group.lineage_id).bind(&expected.sha256).bind(expected.versions).execute(&mut *a.tx).await?;
            a.advance().await?;
        }
        a.commit().await
    }
    /// Completion means this item projection is complete. It never changes Off,
    /// pause, restore readiness, credentials, family coverage or writer authority.
    pub async fn finish_metrix_import(
        &self,
        scope: &Scope,
        fence: &Fence,
        plan: &Manifest,
    ) -> Result<()> {
        plan.validate(scope, fence)?;
        let mut a = self.migration_access(scope, fence, plan).await?;
        verify_complete(&mut a, plan).await?;
        sqlx::query("UPDATE memory_metrix_imports SET completed=true WHERE binding_id=$1")
            .bind(scope.binding_id)
            .execute(&mut *a.tx)
            .await?;
        a.commit().await
    }
}

pub(super) async fn verify_complete(a: &mut Access, plan: &Manifest) -> Result<()> {
    plan.validate(&a.scope, &a.fence)?;
    let scope = a.scope.clone();
    let saved: Option<Value> =
        sqlx::query_scalar("SELECT manifest FROM memory_metrix_imports WHERE binding_id=$1")
            .bind(scope.binding_id)
            .fetch_optional(&mut *a.tx)
            .await?;
    if saved != Some(serde_json::to_value(plan)?) {
        return Err(Error::Conflict);
    }
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_metrix_import_groups WHERE binding_id=$1")
            .bind(scope.binding_id)
            .fetch_one(&mut *a.tx)
            .await?;
    let versions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_item_versions WHERE binding_id=$1")
            .bind(scope.binding_id)
            .fetch_one(&mut *a.tx)
            .await?;
    if count != plan.groups.len() as i64
        || versions != plan.groups.iter().map(|g| g.versions).sum::<i64>()
    {
        return Err(Error::Incomplete);
    }
    for group in &plan.groups {
        let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_metrix_import_groups g WHERE g.binding_id=$1 AND g.lineage_id=$2 AND g.sha256=$3 AND g.versions=$4 AND (SELECT count(*) FROM memory_item_versions v WHERE v.binding_id=g.binding_id AND v.lineage_id=g.lineage_id AND v.payload IS NOT NULL)=$4 AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.binding_id=g.binding_id AND f.lineage_id=g.lineage_id))")
                .bind(scope.binding_id).bind(group.lineage_id).bind(&group.sha256).bind(group.versions).fetch_one(&mut *a.tx).await?;
        if !valid {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}

pub(super) async fn verify_group(a: &mut Access, group: &Group) -> Result<()> {
    let scope = a.scope.clone();
    for v in &group.items {
        a.authorize_record(&v.record)?;
        let erased: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND lineage_id=$2)")
                    .bind(scope.tenant_id).bind(v.record.lineage_id).fetch_one(&mut *a.tx).await?;
        let saved: Option<(Option<Value>,Option<OffsetDateTime>,Option<String>)> = sqlx::query_as("SELECT payload,recorded_until,successor_id FROM memory_item_versions WHERE tenant_id=$1 AND binding_id=$2 AND id=$3")
                    .bind(scope.tenant_id).bind(scope.binding_id).bind(&v.record.id).fetch_optional(&mut *a.tx).await?;
        let expected = (
            Some(serde_json::to_value(&v.record)?),
            v.recorded_until.as_deref().map(timestamp).transpose()?,
            v.successor_id.clone(),
        );
        if erased || saved != Some(expected) {
            return Err(Error::Conflict);
        }
        let mut actual: Vec<Value> = sqlx::query_scalar(
            "SELECT payload FROM memory_item_sources WHERE tenant_id=$1 AND item_id=$2 ORDER BY id",
        )
        .bind(scope.tenant_id)
        .bind(&v.record.id)
        .fetch_all(&mut *a.tx)
        .await?;
        let mut expected = v
            .sources
            .iter()
            .map(serde_json::to_value)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        actual.sort_by_key(|v| v["id"].as_str().unwrap_or_default().to_owned());
        expected.sort_by_key(|v| v["id"].as_str().unwrap_or_default().to_owned());
        if actual != expected {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}
