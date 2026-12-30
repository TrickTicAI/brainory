use super::*;
use crate::memory::control_plane::cutover_roster::{
    self as roster,
    runtime::{PrincipalEvidence, RuntimeAdmission, RuntimePin},
    Principal, Role,
};
use crate::memory::retrieval::timing::{self, Change, Detail};
use memory_protocol::memory::{ActorKind, Mode};
use sqlx::Row;

pub(super) fn roster_error(error: roster::Error) -> Error {
    match error {
        roster::Error::Changed => Error::Conflict,
        roster::Error::Denied => Error::Denied,
        roster::Error::Invalid => Error::Invalid,
        roster::Error::Unavailable => Error::Unavailable,
    }
}

impl ItemStore {
    /// `scope` is an adapter-authenticated principal, never caller JSON authority.
    /// Re-resolve every field from server-held grants and lock through delivery/
    /// commit. The transport authenticating that adapter belongs to the facade.
    pub(in crate::memory) async fn access(
        &self,
        scope: &Scope,
        expected: &Fence,
        capability: &str,
        write: bool,
    ) -> Result<Access> {
        if !self.context().enabled() {
            return Err(Error::Unavailable);
        }
        let tx = timing::measure(Detail::Pool, self.pool.begin()).await?;
        self.access_in(tx, scope, expected, capability, write).await
    }
    /// `access` in a transaction its caller has just opened and not yet used, on
    /// a connection the caller had already (EX-295).
    pub(in crate::memory) async fn access_in(
        &self,
        tx: Transaction<'static, Postgres>,
        scope: &Scope,
        expected: &Fence,
        capability: &str,
        write: bool,
    ) -> Result<Access> {
        let mut a = self
            .access_base_in(tx, scope, expected, capability, write)
            .await?;
        if scope.scope_type == "business_context" {
            a.business = Some(
                super::super::business_context::integration::resolve(
                    &mut a.tx, scope, capability, write,
                )
                .await?,
            );
        }
        Ok(a)
    }
    pub(in crate::memory) async fn access_base(
        &self,
        scope: &Scope,
        expected: &Fence,
        capability: &str,
        write: bool,
    ) -> Result<Access> {
        if !self.context().enabled() {
            return Err(Error::Unavailable);
        }
        let tx = timing::measure(Detail::Pool, self.pool.begin()).await?;
        self.access_base_in(tx, scope, expected, capability, write)
            .await
    }
    async fn access_base_in(
        &self,
        tx: Transaction<'static, Postgres>,
        scope: &Scope,
        expected: &Fence,
        capability: &str,
        write: bool,
    ) -> Result<Access> {
        if !self.context().enabled() {
            return Err(Error::Unavailable);
        }
        admitted_access(
            tx,
            scope,
            expected,
            capability,
            write,
            AccessPurpose::Ordinary,
            self.context().fixture(),
        )
        .await
        .map(|(access, _)| access)
    }

    /// Job admission verifies the original write permission while holding only
    /// a shared source/policy fence. The handler's content commit is exclusive.
    pub(in crate::memory) async fn job_access(
        &self,
        scope: &Scope,
        expected: &Fence,
        capability: &str,
        write: bool,
        commit: bool,
    ) -> Result<Access> {
        if !self.context().enabled() {
            return Err(Error::Unavailable);
        }
        let purpose = if commit {
            AccessPurpose::JobCommit
        } else {
            AccessPurpose::JobAdmission
        };
        let (mut access, _) = admitted_access(
            timing::measure(Detail::Pool, self.pool.begin()).await?,
            scope,
            expected,
            capability,
            write,
            purpose,
            self.context().fixture(),
        )
        .await?;
        if scope.scope_type == "business_context" {
            access.business = Some(
                super::super::business_context::integration::resolve(
                    &mut access.tx,
                    scope,
                    capability,
                    write,
                )
                .await?,
            );
        }
        Ok(access)
    }

    /// Candidate selection has no externally visible effect. Its caller must
    /// roll this transaction back and re-admit the original fence and snapshot
    /// before provider dispatch, receipt publication or delivery.
    pub(in crate::memory) async fn selection_access(
        &self,
        scope: &Scope,
        expected: &Fence,
    ) -> Result<Access> {
        if !self.context().enabled() {
            return Err(Error::Unavailable);
        }
        let (mut access, _) = admitted_access(
            timing::measure(Detail::Pool, self.pool.begin()).await?,
            scope,
            expected,
            "recall",
            false,
            AccessPurpose::SelectionRead,
            self.context().fixture(),
        )
        .await?;
        if scope.scope_type == "business_context" {
            access.business = Some(
                super::super::business_context::integration::resolve(
                    &mut access.tx,
                    scope,
                    "recall",
                    false,
                )
                .await?,
            );
        }
        Ok(access)
    }

    /// Reauthorize a content-free receipt against the current deletion watermark.
    /// Keep the row locked from refresh through all ordinary grant/scope checks;
    /// no Access or content is returned to the caller.
    pub(in crate::memory) async fn receipt_fence(
        &self,
        scope: &Scope,
        original: &Fence,
    ) -> Result<Fence> {
        if !self.context().enabled() {
            return Err(Error::Unavailable);
        }
        let mut tx = timing::measure(Detail::Pool, self.pool.begin()).await?;
        let watermark: i64 = sqlx::query_scalar(
            "SELECT deletion_watermark FROM memory_item_store_state WHERE binding_id=$1 FOR UPDATE",
        )
        .bind(scope.binding_id)
        .fetch_one(&mut *tx)
        .await?;
        let mut current = original.clone();
        current.deletion_watermark = watermark;
        let capability = scope.capabilities.first().ok_or(Error::Denied)?;
        let (mut a, _) = admitted_access(
            tx,
            scope,
            &current,
            capability,
            false,
            AccessPurpose::Ordinary,
            self.context().fixture(),
        )
        .await?;
        if scope.scope_type == "business_context" {
            a.business = Some(
                super::super::business_context::integration::resolve(
                    &mut a.tx, scope, capability, false,
                )
                .await?,
            );
        }
        a.commit().await?;
        Ok(current)
    }

    /// Closed metadata only, without an invented home or any home attestation.
    pub(in crate::memory) async fn prepare_service_metadata(
        &self,
        scope: &Scope,
        expected: &Fence,
        service: ServiceIdentity,
    ) -> Result<Access> {
        let admitted = self
            .prepare_service_runtime(scope, expected, service)
            .await?;
        closed_access(admitted, scope, expected, service, false).await
    }

    /// No capture, recall, provider, policy or restore operation uses this entry.
    pub(in crate::memory) async fn prepare_fleet(
        &self,
        scope: &Scope,
        expected: &Fence,
        service: ServiceIdentity,
        home_component_id: Uuid,
    ) -> Result<PreparedFleet> {
        let admitted = self
            .prepare_service_runtime(scope, expected, service)
            .await?;
        let desired = admitted
            .desired(home_component_id)
            .map_err(roster_error)?
            .clone();
        if desired.role != Role::NativeHome
            || !matches!(desired.principal, Principal::Client { .. })
        {
            return Err(Error::Denied);
        }
        let origin = self
            .context()
            .preparation(scope.binding_id)
            .ok_or(Error::Unavailable)?
            .identity
            .origin
            .clone();
        let access = closed_access(admitted, scope, expected, service, true).await?;
        Ok(PreparedFleet {
            access,
            desired,
            origin,
        })
    }

    async fn prepare_service_runtime(
        &self,
        scope: &Scope,
        expected: &Fence,
        service: ServiceIdentity,
    ) -> Result<RuntimeAdmission<'static>> {
        let config = self
            .context()
            .preparation(scope.binding_id)
            .ok_or(Error::Unavailable)?;
        if scope.scope_type == "business_context"
            || !scope
                .capabilities
                .iter()
                .any(|c| c == "memory.integrate_clients")
        {
            return Err(Error::Denied);
        }
        let mut admitted = self.prepare_api_runtime(scope.binding_id, expected).await?;
        if admitted
            .desired(config.service_component_id)
            .map_err(roster_error)?
            .role
            != Role::Ade
        {
            return Err(Error::Denied);
        }
        admitted
            .member(
                config.service_component_id,
                PrincipalEvidence::ServiceCredential {
                    id: service.credential_id,
                    grant_id: service.grant_id,
                },
            )
            .await
            .map_err(roster_error)?;
        Ok(admitted)
    }
    async fn prepare_api_runtime(
        &self,
        binding_id: Uuid,
        expected: &Fence,
    ) -> Result<RuntimeAdmission<'static>> {
        let config = self
            .context()
            .preparation(binding_id)
            .ok_or(Error::Unavailable)?;
        let pin = RuntimePin::acquire(&config.root, &config.identity, &config.head)
            .map_err(roster_error)?;
        let mut admitted = pin
            .admit(
                timing::measure(Detail::Pool, self.pool.begin()).await?,
                expected,
            )
            .await
            .map_err(roster_error)?;
        admitted
            .member(
                config.api_component_id,
                PrincipalEvidence::DatabaseRole {
                    role: Role::Api,
                    implementation_sha256: config.implementation_sha256.clone(),
                    configuration_sha256: config.configuration_sha256.clone(),
                },
            )
            .await
            .map_err(roster_error)?;
        Ok(admitted)
    }

    /// The installed agent can refresh binding/Fence metadata while closed.
    /// This entry never substitutes an owner/service grant or admits recall.
    pub(in crate::memory) async fn prepare_agent_metadata(
        &self,
        scope: &Scope,
        expected: &Fence,
        grant_id: Uuid,
        credential_id: Uuid,
    ) -> Result<Access> {
        if scope.actor_kind != ActorKind::Agent || scope.scope_type == "business_context" {
            return Err(Error::Denied);
        }
        let mut admitted = self.prepare_api_runtime(scope.binding_id, expected).await?;
        let clients: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM memory_clients WHERE binding_id=$1 AND credential_id=$2 AND NOT revoked AND NOT erased ORDER BY id LIMIT 2 FOR SHARE")
            .bind(scope.binding_id).bind(grant_id).fetch_all(admitted.connection()).await?;
        if clients.len() != 1 {
            return Err(Error::Denied);
        }
        let component = admitted
            .home_component(None, Some(clients[0]))
            .map_err(roster_error)?;
        admitted
            .member(
                component,
                PrincipalEvidence::ClientCredential {
                    client_id: clients[0],
                    grant_id,
                },
            )
            .await
            .map_err(roster_error)?;
        let current: Option<Uuid> = sqlx::query_scalar(
            "SELECT credential_id FROM memory_facade_grants WHERE id=$1 AND binding_id=$2",
        )
        .bind(grant_id)
        .bind(scope.binding_id)
        .fetch_optional(admitted.connection())
        .await?;
        if current != Some(credential_id) {
            return Err(Error::Denied);
        }
        let (tx, checks) = admitted.into_access_parts();
        let (mut access, actual_grant) = admitted_access(
            tx,
            scope,
            expected,
            "recall",
            false,
            AccessPurpose::ClosedAgentMetadata {
                grant_id,
                credential_id,
            },
            false,
        )
        .await?;
        access.runtime_checks = Some(checks);
        if actual_grant != grant_id {
            return Err(Error::Denied);
        }
        Ok(access)
    }
}

async fn closed_access(
    admitted: RuntimeAdmission<'static>,
    scope: &Scope,
    expected: &Fence,
    service: ServiceIdentity,
    write: bool,
) -> Result<Access> {
    let (tx, checks) = admitted.into_access_parts();
    let (mut access, grant) = admitted_access(
        tx,
        scope,
        expected,
        "memory.manage_clients",
        write,
        AccessPurpose::ClosedFleetPreparation,
        false,
    )
    .await?;
    access.runtime_checks = Some(checks);
    if grant != service.grant_id {
        return Err(Error::Denied);
    }
    Ok(access)
}

/// Shared ordinary Scope/Fence/grant/capability validation. The caller chooses
/// one of two private entrypoints; there is no caller-provided restore bypass.
pub(super) async fn admitted_access(
    mut tx: Transaction<'static, Postgres>,
    scope: &Scope,
    expected: &Fence,
    capability: &str,
    write: bool,
    purpose: AccessPurpose,
    fixture: bool,
) -> Result<(Access, Uuid)> {
    let row = timing::measure(
        Detail::BindingAdmission,
        validate_scope(
            &mut tx, scope, expected, capability, write, purpose, fixture,
        ),
    )
    .await?;
    let actual = scope.clone();
    let fence = expected.clone();
    let grant_id = row.try_get("grant_id")?;
    Ok((
        Access {
            business: None,
            tx,
            runtime_checks: None,
            purpose,
            scope: actual,
            fence,
            snapshot: row.try_get("snapshot_revision")?,
            secret: row.try_get("idempotency_secret")?,
            deadline: None,
        },
        grant_id,
    ))
}
/// Reuse ordinary admission for a second, already authenticated receipt scope.
/// Callers must restrict which scopes may be joined; this grants no new scope.
async fn validate_scope(
    tx: &mut Transaction<'static, Postgres>,
    scope: &Scope,
    expected: &Fence,
    capability: &str,
    write: bool,
    purpose: AccessPurpose,
    fixture: bool,
) -> Result<sqlx::postgres::PgRow> {
    #[cfg(test)]
    if std::env::var("TRICKTIC_HOSTING_LOCK_DIAGNOSTICS").as_deref() == Ok("1") {
        // Fixture-only, content-free attribution for PostgreSQL wait sampling.
        let purpose = format!(
            "mem96:{}:{}",
            capability,
            match purpose {
                AccessPurpose::JobAdmission => "job_gate",
                AccessPurpose::SelectionRead => "selection_read",
                AccessPurpose::JobCommit => "job_commit",
                _ if write => "write",
                _ => "read",
            }
        );
        sqlx::query("SELECT set_config('application_name',$1,true)")
            .bind(purpose)
            .execute(&mut **tx)
            .await?;
    }
    // Readers retain a shared policy fence through delivery. Only content
    // writers need exclusive admission; readers and job scheduling may overlap.
    let shared = purpose == AccessPurpose::JobAdmission
        || (purpose == AccessPurpose::Ordinary
            && !write
            && matches!(capability, "recall" | "memory.inspect" | "memory.export"));
    // A queued job writer blocks later shared readers too. Job commits retry
    // bounded admission outside the transaction instead of joining that queue.
    // Policy, erasure and ordinary writes keep their normal blocking priority.
    let immediate_commit = purpose == AccessPurpose::JobCommit;
    let selection = purpose == AccessPurpose::SelectionRead;
    #[cfg(test)]
    let (shared, immediate_commit, selection) =
        if std::env::var("TRICKTIC_HOSTING_LEGACY_STORE_LOCK").as_deref() == Ok("1") {
            (false, false, false)
        } else {
            (shared, immediate_commit, selection)
        };
    let locking = if selection {
        ""
    } else if shared {
        "FOR SHARE OF s"
    } else if immediate_commit {
        "FOR UPDATE OF s NOWAIT"
    } else {
        "FOR UPDATE OF s"
    };
    let sql = format!("SELECT s.*,g.id AS grant_id,g.capabilities,g.sensitivities,g.read_only,g.actor_kind,g.legacy_memory_v1,g.revision AS grant_revision,b.revision AS binding_revision,b.repository_id,b.scope_type,b.upstream_project_id,a.upstream_owner_id,v.installation_id,v.epoch,v.id AS authority_id FROM memory_item_store_state s JOIN memory_facade_bindings b ON b.id=s.binding_id JOIN memory_facade_accounts a ON a.id=b.account_id JOIN memory_facade_authorities v ON v.id=a.authority_id JOIN memory_facade_grants g ON g.binding_id=b.id WHERE b.id=$1 AND a.id=$2 AND g.actor_id=$3 AND s.fixture_only=$4 AND a.revoked_at IS NULL AND b.revoked_at IS NULL AND v.revoked_at IS NULL AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() AND security_authority_current(g.security_generation) {locking} FOR SHARE OF a,b,v,g");
    let row = sqlx::query(&sql)
        .bind(scope.binding_id)
        .bind(scope.tenant_id)
        .bind(scope.actor_id)
        .bind(purpose.ordinary() && fixture)
        .fetch_optional(&mut **tx)
        .await?;
    let row = match row {
        Some(row) => row,
        None => {
            if !timing::active() {
                return Err(Error::NotFound);
            }
            // Failure-only, content-free classification. This grants nothing
            // and preserves the original NotFound response and lock ordering.
            let grant: Option<(bool, bool)> = sqlx::query_as("SELECT g.revoked_at IS NOT NULL,g.expires_at<=clock_timestamp() FROM memory_facade_grants g JOIN memory_facade_bindings b ON b.id=g.binding_id WHERE g.binding_id=$1 AND g.actor_id=$2 AND b.account_id=$3")
                .bind(scope.binding_id).bind(scope.actor_id).bind(scope.tenant_id)
                .fetch_optional(&mut **tx).await?;
            timing::transition(
                match grant {
                    Some((true, _)) => Change::Grant,
                    Some((_, true)) => Change::Expiry,
                    _ => Change::Authority,
                },
                timing::snapshot_started(),
            );
            return Err(Error::NotFound);
        }
    };
    let actual = Scope {
        tenant_id: scope.tenant_id,
        actor_id: scope.actor_id,
        installation_id: row.try_get("installation_id")?,
        authority_id: row.try_get("authority_id")?,
        authority_epoch: row.try_get("epoch")?,
        binding_id: scope.binding_id,
        binding_revision: row.try_get("binding_revision")?,
        repository_id: row.try_get("repository_id")?,
        scope_type: row.try_get("scope_type")?,
        upstream_owner_id: row.try_get("upstream_owner_id")?,
        upstream_project_id: row.try_get("upstream_project_id")?,
        actor_kind: if row.try_get::<String, _>("actor_kind")? == "owner" {
            ActorKind::Owner
        } else {
            ActorKind::Agent
        },
        grant_revision: row.try_get("grant_revision")?,
        capabilities: row.try_get("capabilities")?,
        sensitivities: row.try_get("sensitivities")?,
        read_only: row.try_get("read_only")?,
    };
    if &actual != scope {
        timing::transition(
            if actual.grant_revision != scope.grant_revision {
                Change::Grant
            } else {
                Change::Authority
            },
            timing::snapshot_started(),
        );
        return Err(Error::Conflict);
    }
    if (capability.starts_with("memory.manage_")
        || matches!(
            capability,
            "memory.inspect" | "memory.export" | "memory.erase"
        ))
        && actual.actor_kind != ActorKind::Owner
        || !(actual.capabilities.iter().any(|c| c == capability)
            || (capability == "correct"
                && row.try_get::<bool, _>("legacy_memory_v1")?
                && actual.capabilities.iter().any(|c| c == "remember")))
        || (write && actual.read_only)
    {
        return Err(Error::Denied);
    }
    let fence = Fence {
        policy_epochs: row.try_get("policy_epochs")?,
        permission_revision: row.try_get("permission_revision")?,
        deletion_watermark: row.try_get("deletion_watermark")?,
        paused: row.try_get("paused")?,
        mode: match row.try_get::<String, _>("mode")?.as_str() {
            "learn" => Mode::Learn,
            "off" => Mode::Off,
            _ => Mode::ReadOnly,
        },
    };
    if &fence != expected {
        let at = timing::snapshot_started();
        if fence.policy_epochs != expected.policy_epochs
            || fence.mode != expected.mode
            || fence.paused != expected.paused
        {
            timing::transition(Change::Policy, at);
        }
        if fence.permission_revision != expected.permission_revision {
            timing::transition(Change::Permission, at);
        }
        if fence.deletion_watermark != expected.deletion_watermark {
            timing::transition(Change::Erasure, at);
        }
        return Err(Error::Conflict);
    }
    match purpose {
        p if p.ordinary()
            && !row.try_get::<bool, _>("restore_ready")?
            && capability != "memory.erase" =>
        {
            return Err(Error::Unavailable)
        }
        AccessPurpose::ClosedFleetPreparation
        | AccessPurpose::ClosedImport
        | AccessPurpose::ClosedAgentMetadata { .. }
            if fence.mode != Mode::Off
                || !fence.paused
                || row.try_get::<bool, _>("restore_ready")? =>
        {
            return Err(Error::Denied)
        }
        _ => {}
    }
    Ok(row)
}

pub(in crate::memory) async fn validate_secondary_learning(
    tx: &mut Transaction<'static, Postgres>,
    scope: &Scope,
    fence: &Fence,
    fixture: bool,
) -> Result<()> {
    validate_scope(
        tx,
        scope,
        fence,
        "remember",
        true,
        AccessPurpose::Ordinary,
        fixture,
    )
    .await?;
    if fence.mode != Mode::Learn || fence.paused || scope.read_only {
        return Err(Error::Denied);
    }
    Ok(())
}

/// EX-65: the owner's second, already authenticated scope for one management
/// write that spans two of their own bindings (a scope promotion).
pub(in crate::memory) async fn validate_secondary_management(
    tx: &mut Transaction<'static, Postgres>,
    scope: &Scope,
    fence: &Fence,
    fixture: bool,
) -> Result<()> {
    validate_scope(
        tx,
        scope,
        fence,
        "memory.manage_content",
        true,
        AccessPurpose::Ordinary,
        fixture,
    )
    .await?;
    if scope.actor_kind != ActorKind::Owner {
        return Err(Error::Denied);
    }
    Ok(())
}

impl Access {
    pub(in crate::memory) fn constrain_deadline(&mut self, deadline: OffsetDateTime) {
        self.deadline = Some(self.deadline.map_or(deadline, |d| d.min(deadline)));
    }
    pub(in crate::memory) async fn recheck(&mut self) -> Result<()> {
        if self.purpose == AccessPurpose::SelectionRead {
            return Err(Error::Denied);
        }
        // Row locks serialize revocation/binding changes, but time can advance
        // while a page is hydrated. Expiry must also hold at delivery/commit.
        recheck_grant(&mut self.tx, &self.scope).await?;
        if let Some(deadline) = self.deadline {
            let live: bool = sqlx::query_scalar("SELECT clock_timestamp() < $1")
                .bind(deadline)
                .fetch_one(&mut *self.tx)
                .await?;
            if !live {
                timing::transition(Change::Expiry, timing::snapshot_started());
                return Err(Error::Expired);
            }
        }
        if let AccessPurpose::ClosedAgentMetadata {
            grant_id,
            credential_id,
        } = self.purpose
        {
            let same: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_facade_grants WHERE id=$1 AND credential_id=$2 AND binding_id=$3 AND actor_id=$4)")
                .bind(grant_id).bind(credential_id).bind(self.scope.binding_id).bind(self.scope.actor_id).fetch_one(&mut *self.tx).await?;
            if !same {
                return Err(Error::Denied);
            }
        }
        if self.purpose == AccessPurpose::ClosedImport {
            self.runtime_checks
                .as_ref()
                .ok_or(Error::Denied)?
                .require_operator()
                .map_err(roster_error)?;
            crate::memory::store::items::metrix::operator::recheck_operator(&mut self.tx).await?;
        }
        if !self.purpose.ordinary() {
            // restore_ready is not a Fence field. Recheck the actual closed
            // phase under the same state lock, including caller-owned changes.
            let closed: bool = sqlx::query_scalar("SELECT NOT fixture_only AND mode='off' AND paused AND NOT restore_ready FROM memory_item_store_state WHERE binding_id=$1")
                .bind(self.scope.binding_id).fetch_one(&mut *self.tx).await?;
            if !closed || self.runtime_checks.is_none() {
                return Err(Error::Denied);
            }
        }
        if let Some(checks) = &self.runtime_checks {
            checks.recheck(&mut self.tx).await.map_err(roster_error)?;
        }
        Ok(())
    }
    pub(in crate::memory) async fn commit(mut self) -> Result<()> {
        self.recheck().await?;
        self.tx.commit().await?;
        // Retain the owned independent filesystem pin through SQL commit.
        drop(self.runtime_checks);
        Ok(())
    }
    /// End an admission that only read. The authority is checked as in `commit`,
    /// but a transaction that wrote nothing needs no durable commit: with row
    /// locks held, COMMIT waits for a disk flush and ROLLBACK does not (EX-298).
    pub(in crate::memory) async fn release(mut self) -> Result<()> {
        self.recheck().await?;
        self.tx.rollback().await?;
        drop(self.runtime_checks);
        Ok(())
    }
    pub(in crate::memory) fn authorize_record(&self, r: &Record) -> Result<()> {
        if ((r.scope_type != self.scope.scope_type || r.scope_id != self.scope.upstream_project_id)
            && r.applicability != Applicability::Quarantine)
            || !self.scope.sensitivities.contains(&r.sensitivity)
        {
            return Err(Error::NotFound);
        }
        match &r.applicability {
            // C negotiates a business boundary; coding access cannot infer it.
            Applicability::BusinessContext { scope } => {
                let b = self.business.as_ref().ok_or(Error::NotFound)?;
                if scope.owner_id != b.owner
                    || scope.customer_id != b.customer
                    || scope.context_revision != b.context_revision
                    || scope.grant_revision != b.grant_revision
                    || scope.context_id.0.to_string() != self.scope.upstream_project_id
                    || !scope.revision_known()
                {
                    return Err(Error::NotFound);
                }
                Ok(())
            }
            Applicability::Project { repository_id }
                if Some(*repository_id) != self.scope.repository_id =>
            {
                Err(Error::NotFound)
            }
            Applicability::Workspace { observation }
                if Some(observation.repository_id) != self.scope.repository_id =>
            {
                Err(Error::NotFound)
            }
            Applicability::OwnerPreference if self.scope.scope_type != "global_user" => {
                Err(Error::NotFound)
            }
            _ => Ok(()),
        }
    }
    pub(in crate::memory) async fn stored(&mut self, id: &str) -> Result<Stored> {
        sqlx::query_as(&format!("{VISIBLE} AND v.id=$4"))
            .bind(self.scope.tenant_id)
            .bind(self.scope.binding_id)
            .bind(&self.scope.sensitivities)
            .bind(id)
            .fetch_optional(&mut *self.tx)
            .await?
            .ok_or(Error::NotFound)
    }
    pub(in crate::memory) async fn hydrate(&mut self, row: Stored) -> Result<Version> {
        let record: Record = serde_json::from_value(row.payload)?;
        self.authorize_record(&record)?;
        if let Applicability::BusinessContext { scope } = &record.applicability {
            self.business_source(scope).await?;
        }
        let sources:Vec<Value>=sqlx::query_scalar("SELECT payload FROM memory_item_sources WHERE tenant_id=$1 AND item_id=$2 AND payload IS NOT NULL ORDER BY id")
            .bind(self.scope.tenant_id).bind(&row.id).fetch_all(&mut *self.tx).await?;
        Ok(Version {
            record,
            sources: sources
                .into_iter()
                .map(serde_json::from_value)
                .collect::<std::result::Result<_, _>>()?,
            recorded_until: row.recorded_until.map(formatted),
            successor_id: row.successor_id,
        })
    }
    pub(in crate::memory) async fn advance(&mut self) -> Result<()> {
        self.snapshot=sqlx::query_scalar("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1 RETURNING snapshot_revision")
            .bind(self.scope.binding_id).fetch_one(&mut *self.tx).await?;
        Ok(())
    }
}

impl ItemStore {
    /// One retrieval replay per tenant across server processes. This independent
    /// advisory lease never holds policy/source rows while providers are pending.
    pub(in crate::memory) async fn retrieval_replay_lease(
        &self,
        scope: &Scope,
    ) -> Result<Transaction<'static, Postgres>> {
        if !self.context().enabled() {
            return Err(Error::Unavailable);
        }
        let mut tx = timing::measure(Detail::Pool, self.pool.begin()).await?;
        let granted: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1,731119))")
                .bind(scope.tenant_id.to_string())
                .fetch_one(&mut *tx)
                .await?;
        if !granted {
            return Err(Error::Unavailable);
        }
        Ok(tx)
    }
}

/// Shared commit-time expiry/revocation check, including multi-binding operator
/// publication. It supplies no authority absent the existing locked admission.
pub(in crate::memory) async fn recheck_grant(
    tx: &mut Transaction<'_, Postgres>,
    scope: &Scope,
) -> Result<()> {
    let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_facade_grants WHERE binding_id=$1 AND actor_id=$2 AND revision=$3 AND expires_at>clock_timestamp() AND revoked_at IS NULL AND security_authority_current(security_generation))")
            .bind(scope.binding_id).bind(scope.actor_id).bind(scope.grant_revision).fetch_one(&mut **tx).await?;
    if !live {
        return Err(Error::Denied);
    }
    Ok(())
}
