//! Operator-only nonfixture import. This cannot admit ordinary memory access.
//! Configured digests authenticate exact inputs, not archive completeness or
//! independent deletion latestness; those remain separate cutover obligations.
use super::*;
use crate::memory::control_plane::cutover_roster::{self as roster, runtime::RuntimePin};
use sqlx::{PgPool, Row};
use std::{collections::BTreeMap, sync::Arc};

/// Trusted process/operator configuration, never a deserialized HTTP principal.
pub struct ImportAuthority {
    pub root: Arc<roster::Root>,
    pub identity: roster::Identity,
    pub head: roster::Head,
    pub database_role: String,
    pub grant_id: Uuid,
}
/// Retain these exact pins independently before accepting transfer inputs.
/// Plan digests cover serde_json::Value canonical UTF-8 serialization, not
/// Python ensure_ascii serialization or the textual manifest file as received.
pub struct ImportPins {
    pub archive_manifest_sha256: String,
    pub inventory_sha256: String,
    /// Independent observed source descriptor pin; absent only for legacy v1 fixtures.
    pub source_snapshot_sha256: Option<String>,
    pub snapshot_id: Uuid,
    pub plans: BTreeMap<String, String>,
}
pub struct ClosedImport {
    authority: ImportAuthority,
    pins: ImportPins,
    plans: BTreeMap<String, Value>,
}
const TABLES: [(&str, &str); 7] = [
    (VERSION, "memory_metrix_imports"),
    (candidates::VERSION, "memory_metrix_candidate_imports"),
    (graph::VERSION, "memory_metrix_graph_imports"),
    (feedback::VERSION, "memory_metrix_feedback_imports"),
    (quality::VERSION, "memory_metrix_quality_history_imports"),
    (
        references::VERSION,
        "memory_metrix_reference_history_imports",
    ),
    (
        standalone::VERSION,
        "memory_metrix_standalone_history_imports",
    ),
];
// Keep this pin aligned with inventory.json and SOURCE_HEAD when the source
// contract is deliberately refreshed; an operator cannot override its schema.
const SOURCE_SCHEMA_SHA256: &str =
    "6993d55e76c74636af2ba7178047b47f177a5a7a2d175d2d75aab73d834fba26";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProtectedArchive {
    contract_version: String,
    source_head: String,
    snapshot_id: Uuid,
    inventory_sha256: String,
    mode: String,
    production_ready: bool,
    relations: BTreeMap<String, Value>,
    transfer: ProtectedTransfer,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProtectedTransfer {
    source_repository: String,
    source_schema_sha256: String,
    source_snapshot_sha256: String,
}
fn validate_archive_format(raw: &[u8], archive: &Value, pins: &ImportPins) -> Result<()> {
    match archive["contract_version"].as_str() {
        Some("tricktic.memory.metrix_archive.v1") if pins.source_snapshot_sha256.is_none() => {
            // Preserve existing v1 admission; never promote fixture bytes into
            // a protected source descriptor just by supplying a new pin.
            Ok(())
        }
        Some("tricktic.memory.metrix_archive.v2") => {
            // Struct decoding rejects unknown and duplicate members as well as
            // wrong field types. Native preservation is separate from census.
            let observed: ProtectedArchive = serde_json::from_slice(raw)?;
            let snapshot_pin = pins.source_snapshot_sha256.as_ref().ok_or(Error::Invalid)?;
            if !hash(snapshot_pin)
                || observed.contract_version != "tricktic.memory.metrix_archive.v2"
                || observed.source_head != SOURCE_HEAD
                || observed.snapshot_id != pins.snapshot_id
                || observed.inventory_sha256 != pins.inventory_sha256
                || observed.mode != "protected_snapshot"
                || observed.production_ready
                || observed.transfer.source_repository != "github.com/trickticai/metrix"
                || observed.transfer.source_schema_sha256 != SOURCE_SCHEMA_SHA256
                || observed.transfer.source_snapshot_sha256 != *snapshot_pin
            {
                return Err(Error::Conflict);
            }
            // Merely being an object does not establish relation completeness.
            // Full raw archive census remains independently required.
            let _relations = observed.relations;
            Ok(())
        }
        _ => Err(Error::Invalid),
    }
}

pub fn plan_digest(plan: &Value) -> Result<String> {
    let bytes = serde_json::to_vec(plan)?;
    if bytes.len() > 16 * 1024 * 1024 {
        return Err(Error::Invalid);
    }
    Ok(sha256(&bytes))
}
impl ClosedImport {
    pub fn new(
        authority: ImportAuthority,
        pins: ImportPins,
        archive_manifest: &[u8],
        native_plans: Vec<Value>,
    ) -> Result<Self> {
        let item_plan = native_plans
            .iter()
            .find(|p| p["contract_version"] == VERSION)
            .ok_or(Error::Invalid)?;
        let mapping = item_plan["mapping"].clone();
        let required = match mapping["source_scope_type"].as_str() {
            Some("global_user") => TABLES.as_slice(),
            Some("project") => &TABLES[..4],
            _ => return Err(Error::Invalid),
        };
        if archive_manifest.len() > 16 * 1024 * 1024
            || authority.grant_id.is_nil()
            || authority.database_role.is_empty()
            || authority.database_role.len() > 63
            || !hash(&pins.archive_manifest_sha256)
            || !hash(&pins.inventory_sha256)
            || pins.snapshot_id.is_nil()
            || sha256(archive_manifest) != pins.archive_manifest_sha256
            || pins.plans.len() != required.len()
            || native_plans.len() != required.len()
            || required
                .iter()
                .any(|(version, _)| !pins.plans.get(*version).is_some_and(|v| hash(v)))
        {
            return Err(Error::Invalid);
        }
        let archive: Value = serde_json::from_slice(archive_manifest)?;
        validate_archive_format(archive_manifest, &archive, &pins)?;
        if archive["source_head"] != SOURCE_HEAD
            || archive["snapshot_id"] != pins.snapshot_id.to_string()
            || archive["inventory_sha256"] != pins.inventory_sha256
        {
            return Err(Error::Conflict);
        }
        let mut plans = BTreeMap::new();
        for plan in native_plans {
            let version = plan["contract_version"]
                .as_str()
                .ok_or(Error::Invalid)?
                .to_owned();
            if !pins
                .plans
                .get(&version)
                .is_some_and(|h| plan_digest(&plan).as_ref() == Ok(h))
                || plan["mapping"] != mapping
                || plan["source_head"] != SOURCE_HEAD
                || plan["source_manifest_sha256"] != pins.archive_manifest_sha256
                || plan["snapshot_id"] != pins.snapshot_id.to_string()
                || plans.insert(version, plan).is_some()
            {
                return Err(Error::Conflict);
            }
        }
        Ok(Self {
            authority,
            pins,
            plans,
        })
    }
    pub(super) async fn access<T: Serialize>(
        &self,
        pool: PgPool,
        scope: &Scope,
        fence: &Fence,
        plan: &T,
    ) -> Result<Access> {
        let plan = serde_json::to_value(plan)?;
        let version = plan["contract_version"].as_str().ok_or(Error::Invalid)?;
        if self.plans.get(version) != Some(&plan)
            || scope.binding_id != self.authority.identity.binding_id
            || scope.actor_kind != ActorKind::Owner
        {
            return Err(Error::Denied);
        }
        self.authority
            .root
            .require_operator()
            .map_err(super::super::access::roster_error)?;
        let pin = RuntimePin::acquire(
            &self.authority.root,
            &self.authority.identity,
            &self.authority.head,
        )
        .map_err(super::super::access::roster_error)?;
        let admitted = pin
            .admit(pool.begin().await?, fence)
            .await
            .map_err(super::super::access::roster_error)?;
        self.access_admitted(admitted, scope, fence).await
    }
    async fn access_admitted(
        &self,
        mut admitted: roster::runtime::RuntimeAdmission<'static>,
        scope: &Scope,
        fence: &Fence,
    ) -> Result<Access> {
        self.authority
            .root
            .require_operator()
            .map_err(super::super::access::roster_error)?;
        if admitted.head() != &self.authority.head
            || scope.binding_id != self.authority.identity.binding_id
        {
            return Err(Error::Conflict);
        }
        let role: String = sqlx::query_scalar("SELECT current_user::text")
            .fetch_one(admitted.connection())
            .await?;
        if role != self.authority.database_role {
            return Err(Error::Denied);
        }
        let (mut tx, checks) = admitted.into_access_parts();
        recheck_operator(&mut tx).await?;
        let (mut access, grant_id) = super::super::access::admitted_access(
            tx,
            scope,
            fence,
            "memory.manage_content",
            true,
            AccessPurpose::ClosedImport,
            false,
        )
        .await?;
        if grant_id != self.authority.grant_id {
            return Err(Error::Denied);
        }
        access.runtime_checks = Some(checks);
        Ok(access)
    }
}

pub(in crate::memory) async fn recheck_operator(
    tx: &mut Transaction<'static, Postgres>,
) -> Result<()> {
    // Holding a runtime service grant or using an arbitrary role name is not
    // operator authority. This separate migration role must own these tables.
    let operator: bool = sqlx::query_scalar("SELECT count(*)=4 AND bool_and(pg_get_userbyid(relowner)=current_user) FROM pg_class WHERE oid IN ('public.memory_cutover_rosters'::regclass,'public.memory_cutover_publications'::regclass,'public.memory_item_store_state'::regclass,'public.memory_metrix_imports'::regclass)")
        .fetch_one(&mut **tx).await?;
    if !operator {
        return Err(Error::Denied);
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct LocalImportReceipt {
    pub identity: roster::Identity,
    pub admission_fence: Fence,
    pub source_head: &'static str,
    pub inventory_sha256: String,
    /// Independent observed source descriptor pin; absent only for legacy v1 fixtures.
    pub source_snapshot_sha256: Option<String>,
    pub binding_id: Uuid,
    pub snapshot_id: Uuid,
    pub archive_manifest_sha256: String,
    pub native_plan_sha256: BTreeMap<String, String>,
    pub roster: roster::Head,
    pub target_snapshot_revision: i64,
    pub native_families_verified: usize,
    pub preserved_tombstones: usize,
    pub barrier_remains_closed: bool,
    pub archive_census_verified: bool,
    pub independent_latest_deletion_verified: bool,
    pub restore_authorized: bool,
    pub production_ready: bool,
}
impl ItemStore {
    /// Explicit operator composition for inactive imports only.
    pub fn closed_import(pool: PgPool, import: ClosedImport) -> Self {
        crate::memory::runtime_authority::RuntimeAuthority::closed_import(pool, import).store()
    }
    /// Revalidate all completed native families in ONE locked transaction.
    /// This read-only evidence pass does not set completed or restore_ready.
    pub async fn reconcile_closed_import(
        &self,
        scope: &Scope,
        fence: &Fence,
        raw_groups: impl IntoIterator<Item = String>,
    ) -> Result<LocalImportReceipt> {
        let config = self.context().import().ok_or(Error::Unavailable)?;
        let value = config.plans.get(VERSION).ok_or(Error::Incomplete)?;
        let mut a = config
            .access(self.pool.clone(), scope, fence, value)
            .await?;
        let receipt = config.verify_in(&mut a, raw_groups).await?;
        a.commit().await?;
        Ok(receipt)
    }
    /// Internal transaction-custody composition, never a caller receipt token.
    pub(in crate::memory) async fn reconcile_closed_import_admitted(
        &self,
        admitted: roster::runtime::RuntimeAdmission<'static>,
        scope: &Scope,
        fence: &Fence,
        raw_groups: impl IntoIterator<Item = String>,
    ) -> Result<(Access, LocalImportReceipt)> {
        let config = self.context().import().ok_or(Error::Unavailable)?;
        let mut a = config.access_admitted(admitted, scope, fence).await?;
        let receipt = config.verify_in(&mut a, raw_groups).await?;
        Ok((a, receipt))
    }
}
impl ClosedImport {
    async fn verify_in(
        &self,
        a: &mut Access,
        raw_groups: impl IntoIterator<Item = String>,
    ) -> Result<LocalImportReceipt> {
        let config = self;
        let scope = &a.scope.clone();
        let fence = &a.fence.clone();
        let value = config.plans.get(VERSION).ok_or(Error::Incomplete)?;
        for (version, table) in TABLES {
            if !config.plans.contains_key(version) {
                continue;
            }
            // Table names are the fixed allowlist above, never request input.
            let row = sqlx::query(&format!(
                "SELECT manifest,completed FROM {table} WHERE binding_id=$1"
            ))
            .bind(scope.binding_id)
            .fetch_optional(&mut *a.tx)
            .await?
            .ok_or(Error::Incomplete)?;
            let plan = config.plans.get(version).ok_or(Error::Incomplete)?;
            if !row.try_get::<bool, _>("completed")?
                || row.try_get::<Value, _>("manifest")? != *plan
            {
                return Err(Error::Incomplete);
            }
        }
        let plan: Manifest = serde_json::from_value(value.clone())?;
        plan.validate(scope, fence)?;
        super::verify_complete(a, &plan).await?;
        let mut seen = std::collections::BTreeSet::new();
        for raw in raw_groups {
            if raw.len() > 16 * 1024 * 1024 || seen.len() >= plan.groups.len() {
                return Err(Error::Invalid);
            }
            let group: Group = serde_json::from_str(&raw)?;
            let expected = plan
                .groups
                .iter()
                .find(|g| g.lineage_id == group.lineage_id)
                .ok_or(Error::Invalid)?;
            if !seen.insert(group.lineage_id)
                || sha256(raw.as_bytes()) != expected.sha256
                || group.items.len() as i64 != expected.versions
            {
                return Err(Error::Conflict);
            }
            super::verify_group(a, &group).await?;
        }
        if seen.len() != plan.groups.len() {
            return Err(Error::Incomplete);
        }

        macro_rules! family {
            ($module:ident) => {
                $module::verify_complete(
                    a,
                    &serde_json::from_value(
                        config
                            .plans
                            .get($module::VERSION)
                            .ok_or(Error::Incomplete)?
                            .clone(),
                    )?,
                )
                .await?;
            };
        }
        family!(candidates);
        family!(graph);
        family!(feedback);
        if scope.scope_type == "global_user" {
            family!(quality);
            family!(references);
            family!(standalone);
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_metrix_tombstones WHERE source_owner=$1 AND scope_type=$2 AND scope_id=$3")
            .bind(&scope.upstream_owner_id).bind(&scope.scope_type).bind(&scope.upstream_project_id).fetch_one(&mut *a.tx).await?;
        if count != plan.deletions.len() as i64 {
            return Err(Error::Incomplete);
        }
        for deletion in &plan.deletions {
            let exact: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_metrix_tombstones WHERE source_owner=$1 AND audit_id=$2 AND scope_type=$3 AND scope_id=$4 AND object_type=$5 AND object_id=$6 AND deleted_at=$7) AND NOT EXISTS(SELECT 1 FROM memory_item_versions WHERE tenant_id=$8 AND id=$6 AND $5='memory_item' AND payload IS NOT NULL) AND NOT EXISTS(SELECT 1 FROM memory_write_candidates WHERE tenant_id=$8 AND id=$6 AND $5='memory_candidate' AND payload IS NOT NULL)")
                .bind(&scope.upstream_owner_id).bind(&deletion.audit_id).bind(&scope.scope_type).bind(&scope.upstream_project_id)
                .bind(&deletion.object_type).bind(&deletion.object_id).bind(timestamp(&deletion.deleted_at)?).bind(scope.tenant_id)
                .fetch_one(&mut *a.tx).await?;
            if !exact {
                return Err(Error::Conflict);
            }
        }
        let receipt = LocalImportReceipt {
            identity: config.authority.identity.clone(),
            admission_fence: a.fence.clone(),
            source_head: SOURCE_HEAD,
            inventory_sha256: config.pins.inventory_sha256.clone(),
            source_snapshot_sha256: config.pins.source_snapshot_sha256.clone(),
            binding_id: scope.binding_id,
            snapshot_id: config.pins.snapshot_id,
            archive_manifest_sha256: config.pins.archive_manifest_sha256.clone(),
            native_plan_sha256: config.pins.plans.clone(),
            roster: config.authority.head.clone(),
            target_snapshot_revision: a.snapshot,
            native_families_verified: config.plans.len(),
            preserved_tombstones: plan.deletions.len(),
            barrier_remains_closed: true,
            archive_census_verified: false,
            independent_latest_deletion_verified: false,
            restore_authorized: false,
            production_ready: false,
        };
        Ok(receipt)
    }
}

#[cfg(test)]
mod protected_archive_tests {
    use super::*;

    fn pins() -> ImportPins {
        ImportPins {
            archive_manifest_sha256: "a".repeat(64),
            inventory_sha256: "b".repeat(64),
            source_snapshot_sha256: Some("c".repeat(64)),
            snapshot_id: Uuid::new_v4(),
            plans: BTreeMap::new(),
        }
    }
    fn archive(pins: &ImportPins) -> Value {
        serde_json::json!({
            "contract_version":"tricktic.memory.metrix_archive.v2",
            "source_head":SOURCE_HEAD,"snapshot_id":pins.snapshot_id,
            "inventory_sha256":pins.inventory_sha256,
            "mode":"protected_snapshot","production_ready":false,"relations":{},
            "transfer":{
                "source_repository":"github.com/trickticai/metrix",
                "source_schema_sha256":SOURCE_SCHEMA_SHA256,
                "source_snapshot_sha256":pins.source_snapshot_sha256
            }
        })
    }
    fn check(value: &Value, pins: &ImportPins) -> Result<()> {
        validate_archive_format(&serde_json::to_vec(value).unwrap(), value, pins)
    }
    #[test]
    fn protected_archive_requires_independent_exact_pin_and_inactive_format() {
        let mut pins = pins();
        let value = archive(&pins);
        assert!(check(&value, &pins).is_ok());
        pins.source_snapshot_sha256 = None;
        assert!(check(&value, &pins).is_err());
        pins.source_snapshot_sha256 = Some("d".repeat(64));
        assert!(check(&value, &pins).is_err());
        pins.source_snapshot_sha256 = Some("c".repeat(64));
        for (field, replacement) in [
            ("mode", serde_json::json!("owned_fixture")),
            ("production_ready", serde_json::json!(true)),
            ("unknown_authority", serde_json::json!(true)),
        ] {
            let mut changed = value.clone();
            changed[field] = replacement;
            assert!(check(&changed, &pins).is_err());
        }
        for field in [
            "source_repository",
            "source_schema_sha256",
            "source_snapshot_sha256",
        ] {
            let mut changed = value.clone();
            changed["transfer"][field] = "wrong".into();
            assert!(check(&changed, &pins).is_err());
        }
        let raw = serde_json::to_string(&value).unwrap().replacen(
            "\"mode\":\"protected_snapshot\"",
            "\"mode\":\"protected_snapshot\",\"mode\":\"protected_snapshot\"",
            1,
        );
        assert!(validate_archive_format(raw.as_bytes(), &value, &pins).is_err());
    }
    #[test]
    fn legacy_archive_cannot_acquire_a_source_descriptor_pin() {
        let mut pins = pins();
        let value = serde_json::json!({"contract_version":"tricktic.memory.metrix_archive.v1"});
        assert!(check(&value, &pins).is_err());
        pins.source_snapshot_sha256 = None;
        assert!(check(&value, &pins).is_ok());
    }
}
