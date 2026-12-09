//! Transaction-bound roster verification, not activation or coverage proof.
//!
//! Acquire the independent pin BEFORE beginning/locking a caller transaction.
//! The guard owns that transaction through commit, retaining the filesystem lock.
//! Authentication, ordinary Scope/Fence admission, restore and one-writer checks
//! remain the caller's responsibility. No observation here is a client ACK.
use super::{filesystem::Lock, *};
use memory_protocol::{memory::Fence, Uuid};
use sqlx::{Postgres, Row, Transaction};
use std::collections::BTreeSet;

pub struct RuntimePin {
    lock: Lock,
    manifest: Manifest,
    head: Head,
}

/// Construct only from the server's authenticated principal/configuration. This
/// is deliberately not a deserializable request DTO or a substitute for auth.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrincipalEvidence {
    DatabaseRole {
        role: Role,
        implementation_sha256: String,
        configuration_sha256: String,
    },
    ServiceCredential {
        id: Uuid,
        grant_id: Uuid,
    },
    AgentGrant {
        id: Uuid,
    },
    ClientCredential {
        client_id: Uuid,
        grant_id: Uuid,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberPin {
    pub component_id: Uuid,
    pub roster: Head,
    pub grant_id: Option<Uuid>,
    pub grant_revision: Option<i64>,
    pub client_generation: Option<i64>,
}

/// Revocation/expiry evidence for one declared offline home, not a healthy ACK,
/// a complete inventory, successful cleanup or a permission to serve memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfflineEvidence {
    pub component_id: Uuid,
    pub client_id: Uuid,
    pub client_generation: i64,
    pub credential_history_count: usize,
    pub pending_revoke_commands: usize,
}

/// Private custody transferred with its exact transaction into ItemStore Access.
/// The receiver must retain this value through SQL commit and call recheck first.
/// No verified bit, clone, deserialization or public detached proof is exposed.
pub(in crate::memory) struct RuntimeChecks {
    pin: RuntimePin,
    fence: Fence,
    members: Vec<(Uuid, PrincipalEvidence, MemberPin)>,
    offline: Vec<OfflineEvidence>,
    transaction_identity: (i32, String),
}

pub struct RuntimeAdmission<'db> {
    // Drop a failed/uncommitted SQL transaction before releasing the root pin.
    tx: Transaction<'db, Postgres>,
    checks: RuntimeChecks,
}

impl RuntimePin {
    pub fn acquire(root: &Root, identity: &Identity, expected: &Head) -> Result<Self> {
        let lock = root.lock(false)?;
        lock.recheck_path()?;
        let head = lock.head()?.ok_or(Error::Unavailable)?;
        if &head != expected || head.root_id != root.id {
            return Err(Error::Changed);
        }
        let manifest = lock.manifest(&head)?;
        if &manifest.identity != identity {
            return Err(Error::Changed);
        }
        Ok(Self {
            lock,
            manifest,
            head,
        })
    }

    /// Desired selector hint, never an enrollment or current authority proof.
    /// Exactly one server-resolved selector must identify a unique home.
    pub(in crate::memory) fn home_component(
        &self,
        host: Option<Uuid>,
        client: Option<Uuid>,
    ) -> Result<Uuid> {
        if host.is_some() == client.is_some() {
            return Err(Error::Invalid);
        }
        self.lock.recheck_path()?;
        let mut matches = self.manifest.components.iter().filter(|component| {
            if let Principal::Client { id, host_id, .. } = &component.principal {
                component.role == Role::NativeHome
                    && (host == Some(*host_id) || client == Some(*id))
            } else {
                false
            }
        });
        let first = matches.next().ok_or(Error::Denied)?.id;
        if matches.next().is_some() {
            return Err(Error::Denied);
        }
        Ok(first)
    }

    pub async fn admit<'db>(
        self,
        mut tx: Transaction<'db, Postgres>,
        fence: &Fence,
    ) -> Result<RuntimeAdmission<'db>> {
        target(&mut tx, &self.manifest.identity, fence).await?;
        super::projection::verify_projection(&mut tx, &self.manifest).await?;
        let transaction_identity = transaction_identity(&mut tx).await?;
        Ok(RuntimeAdmission {
            tx,
            checks: RuntimeChecks {
                pin: self,
                fence: fence.clone(),
                members: Vec::new(),
                offline: Vec::new(),
                transaction_identity,
            },
        })
    }
}

impl<'db> RuntimeAdmission<'db> {
    /// Existing access code must use this connection, not independently commit
    /// another transaction. Raw SQL consumers are trusted server code.
    pub fn connection(&mut self) -> &mut sqlx::PgConnection {
        &mut self.tx
    }

    pub fn head(&self) -> &Head {
        &self.checks.pin.head
    }

    /// Authoritative desired data only; this does not authenticate an enrollment
    /// or certify that a listed component has installed or acknowledged anything.
    pub fn desired(&self, component: Uuid) -> Result<&Component> {
        component_by_id(&self.checks.pin.manifest, component)
    }

    pub(in crate::memory) fn home_component(
        &self,
        host: Option<Uuid>,
        client: Option<Uuid>,
    ) -> Result<Uuid> {
        self.checks.pin.home_component(host, client)
    }

    pub async fn member(
        &mut self,
        component: Uuid,
        evidence: PrincipalEvidence,
    ) -> Result<MemberPin> {
        let pin = member(
            &mut self.tx,
            &self.checks.pin.manifest,
            component,
            &evidence,
        )
        .await?;
        self.checks.members.push((component, evidence, pin.clone()));
        Ok(pin)
    }

    pub async fn fenced_offline(&mut self, component: Uuid) -> Result<OfflineEvidence> {
        let observed = offline(&mut self.tx, &self.checks.pin.manifest, component).await?;
        self.checks.offline.push(observed.clone());
        Ok(observed)
    }

    /// Only the owned store's trusted Access constructor may transfer custody.
    /// Access retains these checks alongside its existing tx and MUST recheck
    /// immediately before commit, without dropping the checks before SQL commit.
    pub(in crate::memory) fn into_access_parts(
        self,
    ) -> (Transaction<'db, Postgres>, RuntimeChecks) {
        (self.tx, self.checks)
    }

    pub async fn commit(self) -> Result<()> {
        let (mut tx, checks) = self.into_access_parts();
        checks.recheck(&mut tx).await?;
        tx.commit().await?;
        // Explicit lifetime: the independent flock spans SQL commit completion.
        drop(checks);
        Ok(())
    }

    pub async fn rollback(self) -> Result<()> {
        self.tx.rollback().await?;
        Ok(())
    }
}

impl RuntimeChecks {
    pub(in crate::memory) fn require_operator(&self) -> Result<()> {
        self.pin.lock.require_operator()
    }

    pub(in crate::memory) async fn recheck(
        &self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> Result<()> {
        // This is an accidental custody/cross-pool reuse tripwire, not a source
        // of authority. Runtime composition still owns the actual pool identity.
        if transaction_identity(tx).await? != self.transaction_identity {
            return Err(Error::Changed);
        }
        // Cooperative publishers are excluded by flock. Re-read also rejects
        // unexpected changes by an operator that ignored the publication API.
        self.pin.lock.recheck_path()?;
        if self.pin.lock.head()?.as_ref() != Some(&self.pin.head)
            || self.pin.lock.manifest(&self.pin.head)?.canonical()?
                != self.pin.manifest.canonical()?
        {
            return Err(Error::Changed);
        }
        target(tx, &self.pin.manifest.identity, &self.fence).await?;
        super::projection::verify_projection(tx, &self.pin.manifest).await?;
        for (id, evidence, expected) in &self.members {
            if member(tx, &self.pin.manifest, *id, evidence).await? != *expected {
                return Err(Error::Changed);
            }
        }
        for expected in &self.offline {
            if offline(tx, &self.pin.manifest, expected.component_id).await? != *expected {
                return Err(Error::Changed);
            }
        }
        self.pin.lock.recheck_path()?;
        Ok(())
    }
}

async fn transaction_identity(tx: &mut Transaction<'_, Postgres>) -> Result<(i32, String)> {
    sqlx::query_as("SELECT pg_backend_pid(),pg_current_xact_id()::text")
        .fetch_one(&mut **tx)
        .await
        .map_err(Error::from)
}

fn component_by_id(manifest: &Manifest, id: Uuid) -> Result<&Component> {
    manifest
        .components
        .iter()
        .find(|c| c.id == id)
        .ok_or(Error::Denied)
}

pub(in crate::memory::control_plane) async fn target(
    tx: &mut Transaction<'_, Postgres>,
    i: &Identity,
    expected: &Fence,
) -> Result<()> {
    let row = super::projection::target_identity(tx, i, true).await?;
    if row.try_get::<bool, _>("fixture_only")? {
        return Err(Error::Changed);
    }
    let fence = Fence {
        policy_epochs: row.try_get("policy_epochs")?,
        permission_revision: row.try_get("permission_revision")?,
        deletion_watermark: row.try_get("deletion_watermark")?,
        mode: serde_json::from_value(serde_json::Value::String(row.try_get("mode")?))
            .map_err(|_| Error::Changed)?,
        paused: row.try_get("paused")?,
    };
    if &fence != expected {
        return Err(Error::Changed);
    }
    // No Off/restore-closed restriction here: neither the phase nor its absence
    // authorizes serving. Ordinary runtime/restore admission must still succeed.
    Ok(())
}

async fn live_grant(
    tx: &mut Transaction<'_, Postgres>,
    binding: Uuid,
    grant: Uuid,
    actor: &str,
) -> Result<i64> {
    sqlx::query_scalar("SELECT revision FROM memory_facade_grants WHERE id=$1 AND binding_id=$2 AND actor_kind=$3 AND revoked_at IS NULL AND expires_at>clock_timestamp() AND security_authority_current(security_generation) FOR SHARE")
        .bind(grant).bind(binding).bind(actor).fetch_optional(&mut **tx).await?.ok_or(Error::Denied)
}

async fn client_row(
    tx: &mut Transaction<'_, Postgres>,
    manifest: &Manifest,
    component: &Component,
) -> Result<sqlx::postgres::PgRow> {
    let Principal::Client {
        id,
        host_id,
        daemon_id,
        account,
        home,
    } = &component.principal
    else {
        return Err(Error::Denied);
    };
    let row = sqlx::query("SELECT host_id,daemon_id,home,origin,generation,credential_id,revoked,erased FROM memory_clients WHERE id=$1 AND binding_id=$2 FOR SHARE")
        .bind(id).bind(manifest.identity.binding_id).fetch_optional(&mut **tx).await?.ok_or(Error::Denied)?;
    let actual: memory_protocol::memory_client::Home =
        serde_json::from_value(row.try_get("home")?).map_err(|_| Error::Changed)?;
    if row.try_get::<Uuid, _>("host_id")? != *host_id
        || row.try_get::<Uuid, _>("daemon_id")? != *daemon_id
        || actual.account != *account
        || actual.path != *home
        || row.try_get::<String, _>("origin")? != manifest.identity.origin
    {
        return Err(Error::Changed);
    }
    Ok(row)
}

async fn member(
    tx: &mut Transaction<'_, Postgres>,
    manifest: &Manifest,
    id: Uuid,
    evidence: &PrincipalEvidence,
) -> Result<MemberPin> {
    let c = component_by_id(manifest, id)?;
    if c.desired != Disposition::Active {
        return Err(Error::Denied);
    }
    let mut result = MemberPin {
        component_id: id,
        roster: manifest.head()?,
        grant_id: None,
        grant_revision: None,
        client_generation: None,
    };
    match (&c.principal, evidence) {
        (
            Principal::DatabaseRole { name },
            PrincipalEvidence::DatabaseRole {
                role,
                implementation_sha256,
                configuration_sha256,
            },
        ) => {
            let actual: String = sqlx::query_scalar("SELECT current_user::text")
                .fetch_one(&mut **tx)
                .await?;
            if actual != *name
                || c.role != *role
                || c.implementation_sha256 != *implementation_sha256
                || c.configuration_sha256 != *configuration_sha256
            {
                return Err(Error::Denied);
            }
        }
        (
            Principal::ServiceCredential { id: expected },
            PrincipalEvidence::ServiceCredential { id, grant_id },
        ) if expected == id => {
            let actual: Option<Uuid> = sqlx::query_scalar("SELECT grant_id FROM memory_service_credentials WHERE id=$1 AND revoked_at IS NULL AND expires_at>clock_timestamp() AND security_authority_current(security_generation) FOR SHARE")
                .bind(id).fetch_optional(&mut **tx).await?;
            if actual != Some(*grant_id) {
                return Err(Error::Denied);
            }
            result.grant_revision =
                Some(live_grant(tx, manifest.identity.binding_id, *grant_id, "owner").await?);
            result.grant_id = Some(*grant_id);
        }
        (Principal::AgentGrant { id: expected }, PrincipalEvidence::AgentGrant { id })
            if expected == id =>
        {
            result.grant_revision =
                Some(live_grant(tx, manifest.identity.binding_id, *id, "agent").await?);
            result.grant_id = Some(*id);
        }
        (
            Principal::Client { id: expected, .. },
            PrincipalEvidence::ClientCredential {
                client_id,
                grant_id,
            },
        ) if expected == client_id => {
            let row = client_row(tx, manifest, c).await?;
            if row.try_get::<bool, _>("revoked")?
                || row.try_get::<bool, _>("erased")?
                || row.try_get::<Option<Uuid>, _>("credential_id")? != Some(*grant_id)
            {
                return Err(Error::Denied);
            }
            let recorded: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_client_credentials WHERE client_id=$1 AND grant_id=$2)")
                .bind(client_id).bind(grant_id).fetch_one(&mut **tx).await?;
            if !recorded {
                return Err(Error::Changed);
            }
            result.grant_revision =
                Some(live_grant(tx, manifest.identity.binding_id, *grant_id, "agent").await?);
            result.grant_id = Some(*grant_id);
            result.client_generation = Some(row.try_get("generation")?);
        }
        _ => return Err(Error::Denied),
    }
    Ok(result)
}

async fn offline(
    tx: &mut Transaction<'_, Postgres>,
    manifest: &Manifest,
    id: Uuid,
) -> Result<OfflineEvidence> {
    let c = component_by_id(manifest, id)?;
    let Principal::Client { id: client, .. } = c.principal else {
        return Err(Error::Denied);
    };
    if c.desired != Disposition::FencedOffline {
        return Err(Error::Denied);
    }
    let row = client_row(tx, manifest, c).await?;
    if !row.try_get::<bool, _>("revoked")? {
        return Err(Error::Denied);
    }
    // Online is not authority: an online-but-revoked home is still fenced; an
    // offline home with any surviving historical grant is NOT fenced.
    let history: Vec<Uuid> = sqlx::query_scalar(
        "SELECT grant_id FROM memory_client_credentials WHERE client_id=$1 FOR SHARE",
    )
    .bind(client)
    .fetch_all(&mut **tx)
    .await?;
    let mut ids: BTreeSet<Uuid> = history.into_iter().collect();
    if let Some(current) = row.try_get::<Option<Uuid>, _>("credential_id")? {
        ids.insert(current);
    }
    let ids: Vec<Uuid> = ids.into_iter().collect();
    let grants = sqlx::query("SELECT id,binding_id,actor_kind,revoked_at IS NOT NULL OR expires_at<=clock_timestamp() OR NOT security_authority_current(security_generation) AS fenced FROM memory_facade_grants WHERE id=ANY($1) FOR SHARE")
        .bind(&ids).fetch_all(&mut **tx).await?;
    if grants.len() != ids.len() {
        return Err(Error::Changed);
    }
    for grant in grants {
        if grant.try_get::<Uuid, _>("binding_id")? != manifest.identity.binding_id
            || grant.try_get::<String, _>("actor_kind")? != "agent"
            || !grant.try_get::<bool, _>("fenced")?
        {
            return Err(Error::Denied);
        }
    }
    // Cleanup revokes stay retryable. Any queued action that could reinstall or
    // refresh a client prevents an offline proof, even at an older generation.
    let commands = sqlx::query("SELECT action,binding_id FROM memory_client_commands WHERE client_id=$1 AND state='pending' FOR SHARE")
        .bind(client).fetch_all(&mut **tx).await?;
    for command in &commands {
        if command.try_get::<String, _>("action")? != "revoke"
            || command.try_get::<Uuid, _>("binding_id")? != manifest.identity.binding_id
        {
            return Err(Error::Denied);
        }
    }
    Ok(OfflineEvidence {
        component_id: id,
        client_id: client,
        client_generation: row.try_get("generation")?,
        credential_history_count: ids.len(),
        pending_revoke_commands: commands.len(),
    })
}

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;
