use super::{
    types::{missing, MAX_REVISIONS},
    *,
};
use crate::memory::{
    control_plane::{
        cutover_roster::{self as roster, runtime::RuntimePin},
        protected_root::{Lock, Root},
    },
    store::items::ItemStore,
};
use memory_protocol::{
    memory::{Fence, Scope},
    Uuid,
};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::collections::{BTreeMap, BTreeSet};

/// Trusted operator composition. No serialized LocalImportReceipt is accepted.
/// Every publication invokes the real nonfixture verifier from these stores.
pub struct ClosedInput<'a> {
    pub store: &'a ItemStore,
    pub scope: &'a Scope,
    pub fence: &'a Fence,
    pub raw_groups: &'a [String],
    pub roster_root: &'a roster::Root,
    pub identity: &'a roster::Identity,
    pub roster_head: &'a roster::Head,
}

pub struct Pin {
    lock: Lock,
    manifest: Manifest,
    head: Head,
}
impl Pin {
    pub fn acquire(root: &Root, expected: &Head) -> Result<Self> {
        let lock = root.lock(false)?;
        let head = current(&lock)?.ok_or(Error::Changed)?;
        if &head != expected {
            return Err(Error::Changed);
        }
        let manifest = read_manifest(&lock, &head)?;
        Ok(Self {
            lock,
            manifest,
            head,
        })
    }
    pub(super) fn recheck(&self) -> Result<()> {
        self.lock.recheck_path()?;
        if current(&self.lock)?.as_ref() != Some(&self.head)
            || read_manifest(&self.lock, &self.head)?.canonical()? != self.manifest.canonical()?
        {
            return Err(Error::Changed);
        }
        Ok(())
    }
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    /// Inactive-state inspection only. A future serving constructor must retain
    /// generation AND per-binding roster guards through the actual SQL commit.
    pub async fn verify_closed(&self, tx: &mut Transaction<'_, Postgres>) -> Result<()> {
        self.recheck()?;
        for (binding, pin) in &self.manifest.imports {
            closed_snapshot(tx, *binding, pin).await?;
            let row=sqlx::query("SELECT g.restore_generation,g.publication_id,g.manifest_sha256,g.import_pin FROM memory_cutover_current_generation c JOIN memory_cutover_generations g USING(binding_id,root_id,revision) WHERE c.binding_id=$1 AND c.root_id=$2 AND c.revision=$3 FOR SHARE OF c,g")
                .bind(binding).bind(self.head.root_id).bind(self.head.revision).fetch_optional(&mut **tx).await?.ok_or(Error::Changed)?;
            if row.try_get::<Uuid, _>("restore_generation")? != self.manifest.restore_generation
                || row.try_get::<Uuid, _>("publication_id")? != self.head.publication_id
                || row.try_get::<String, _>("manifest_sha256")? != self.head.manifest_sha256
                || row.try_get::<serde_json::Value, _>("import_pin")?
                    != serde_json::to_value(pin).map_err(|_| Error::Invalid)?
            {
                return Err(Error::Changed);
            }
        }
        self.recheck()?;
        Ok(())
    }
}

/// Every call remains inactive. Same publication/inputs retries exactly; any
/// changed predecessor or reused restore generation fails. The private input
/// facts are produced here, not supplied as caller report flags.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::memory) enum Fault {
    None,
    #[cfg(test)]
    AfterArtifact,
    #[cfg(test)]
    AfterSqlCommit,
    #[cfg(test)]
    SourceAfterObservation,
    #[cfg(test)]
    SourceInTransaction,
    #[cfg(test)]
    PhaseInTransaction,
    #[cfg(test)]
    HeadBeforeCommit,
    #[cfg(test)]
    HeadAfterSqlCommit,
    #[cfg(test)]
    GrantExpiredBeforeCommit,
}
pub async fn publish(
    root: &Root,
    pool: &PgPool,
    expected: Option<&Head>,
    publication: Uuid,
    restore_generation: Uuid,
    inputs: &[ClosedInput<'_>],
) -> Result<Head> {
    publish_inner(
        root,
        pool,
        expected,
        publication,
        restore_generation,
        inputs,
        Fault::None,
    )
    .await
}
pub(in crate::memory) async fn publish_inner(
    root: &Root,
    pool: &PgPool,
    expected: Option<&Head>,
    publication: Uuid,
    restore_generation: Uuid,
    inputs: &[ClosedInput<'_>],
    fault: Fault,
) -> Result<Head> {
    root.require_operator()?;
    let lock = root.lock(true)?;
    if lock.root.exists("head.json")? || lock.root.exists("revision-00000000000000000001.json")? {
        return Err(Error::Invalid); // dedicated generation root, never a roster root
    }
    let old = current(&lock)?;
    let retry = old
        .as_ref()
        .is_some_and(|h| h.publication_id == publication);
    if !retry && old.as_ref() != expected {
        return Err(Error::Changed);
    }
    if inputs.is_empty() || inputs.len() > 32 {
        return Err(Error::Invalid);
    }
    let mut imports = BTreeMap::new();
    for input in inputs {
        if !std::ptr::eq(pool.options(), input.store.context().pool().options()) {
            return Err(Error::Changed);
        }
        let receipt = input
            .store
            .reconcile_closed_import(input.scope, input.fence, input.raw_groups.iter().cloned())
            .await
            .map_err(|_| Error::Changed)?;
        if &receipt.identity != input.identity
            || &receipt.roster != input.roster_head
            || &receipt.admission_fence != input.fence
            || receipt.binding_id != input.scope.binding_id
        {
            return Err(Error::Changed);
        }
        // No field such as production_ready or archive_census_verified is used
        // as authority. This direct verifier establishes only its native facts.
        let binding_id = receipt.binding_id;
        let pin = imported(receipt);
        if imports.insert(binding_id, pin).is_some() {
            return Err(Error::Invalid);
        }
    }
    let previous = if retry {
        read_manifest(&lock, old.as_ref().ok_or(Error::Changed)?)?.previous
    } else {
        old.clone()
    };
    if retry && previous.as_ref() != expected {
        return Err(Error::Changed);
    }
    let manifest = Manifest {
        contract: VERSION.into(),
        root_id: root.id,
        revision: previous.as_ref().map_or(1, |p| p.revision + 1),
        publication_id: publication,
        previous,
        restore_generation,
        imports,
        missing: missing(),
    };
    #[cfg(test)]
    if fault == Fault::SourceAfterObservation {
        sqlx::query("UPDATE memory_item_versions SET recorded_until=GREATEST(clock_timestamp(),recorded_from),is_latest=false,successor_id=id WHERE binding_id=$1")
            .bind(inputs[0].scope.binding_id).execute(pool).await?;
    }
    let head = manifest.head()?;
    if retry && old.as_ref() != Some(&head) {
        return Err(Error::Changed);
    }
    verify_history(&lock, &manifest)?;
    let name = filename(head.revision);
    let bytes = manifest.canonical()?;
    if lock.root.exists(&name)? {
        if lock.root.read(&name)? != bytes {
            return Err(Error::Changed);
        }
    } else {
        lock.root.replace(&name, &bytes, true)?;
    }
    #[cfg(test)]
    if fault == Fault::AfterArtifact {
        return Err(Error::Changed);
    }
    // Pin all independently published rosters before taking any SQL locks. Root
    // ordering is stable; cooperative publishers use nonblocking filesystem locks.
    let mut ordered: Vec<_> = inputs.iter().collect();
    ordered.sort_by_key(|v| v.scope.binding_id);
    let mut pins = Vec::new();
    for input in &ordered {
        pins.push(RuntimePin::acquire(
            input.roster_root,
            input.identity,
            input.roster_head,
        )?);
    }
    let mut tx = pool.begin().await?;
    let mut checks = Vec::new();
    for (input, pin) in ordered.into_iter().zip(pins) {
        let admission = pin.admit(tx, input.fence).await?;
        #[cfg(test)]
        let mut admission = admission;
        #[cfg(test)]
        if fault == Fault::SourceInTransaction {
            sqlx::query("UPDATE memory_item_versions SET recorded_until=GREATEST(clock_timestamp(),recorded_from),is_latest=false,successor_id=id WHERE binding_id=$1")
                .bind(input.scope.binding_id).execute(admission.connection()).await?;
        }
        let (mut access, receipt) = input
            .store
            .reconcile_closed_import_admitted(
                admission,
                input.scope,
                input.fence,
                input.raw_groups.iter().cloned(),
            )
            .await
            .map_err(|_| Error::Changed)?;
        if imported(receipt) != manifest.imports[&input.scope.binding_id] {
            return Err(Error::Changed);
        }
        #[cfg(test)]
        if fault == Fault::PhaseInTransaction {
            sqlx::query(
                "UPDATE memory_item_store_state SET restore_ready=true WHERE binding_id=$1",
            )
            .bind(input.scope.binding_id)
            .execute(&mut *access.tx)
            .await?;
        }
        access.recheck().await.map_err(|_| Error::Changed)?;
        checks.push(access.runtime_checks.take().ok_or(Error::Changed)?);
        tx = access.tx;
        closed_snapshot(
            &mut tx,
            input.scope.binding_id,
            &manifest.imports[&input.scope.binding_id],
        )
        .await?;
    }
    project(&mut tx, &manifest, &head).await?;
    #[cfg(test)]
    if fault == Fault::GrantExpiredBeforeCommit {
        sqlx::query("UPDATE memory_facade_grants SET expires_at=clock_timestamp()-interval '1 second' WHERE binding_id=$1 AND actor_id=$2")
            .bind(inputs[0].scope.binding_id).bind(inputs[0].scope.actor_id).execute(&mut *tx).await?;
    }
    for check in &checks {
        check.require_operator()?;
        check.recheck(&mut tx).await?;
    }
    for input in inputs {
        crate::memory::store::items::recheck_grant(&mut tx, input.scope)
            .await
            .map_err(|_| Error::Changed)?;
        closed_snapshot(
            &mut tx,
            input.scope.binding_id,
            &manifest.imports[&input.scope.binding_id],
        )
        .await?;
    }
    crate::memory::store::items::metrix::operator::recheck_operator(&mut tx)
        .await
        .map_err(|_| Error::Changed)?;
    #[cfg(test)]
    if fault == Fault::HeadBeforeCommit {
        corrupt_head(&lock, &head)?;
    }
    recheck_publication(&lock, old.as_ref(), &head, &bytes)?;
    tx.commit().await?;
    #[cfg(test)]
    if fault == Fault::HeadAfterSqlCommit {
        corrupt_head(&lock, &head)?;
    }
    #[cfg(test)]
    if fault == Fault::AfterSqlCommit {
        return Err(Error::Changed);
    }
    let _ = fault; // Production has only Fault::None; no injectable runtime API.
                   // A crash before head replacement is retryable with exactly the same inputs.
                   // SQL ahead of the independent head can never be accepted as current custody.
                   // Check again after the commit await: an unexpected operator replacement is
                   // a conflict, never permission to overwrite a different independent head.
    recheck_publication(&lock, old.as_ref(), &head, &bytes)?;
    lock.root.replace(
        "generation-head.json",
        &serde_json::to_vec(&head).map_err(|_| Error::Invalid)?,
        false,
    )?;
    drop(checks);
    Ok(head)
}
pub(super) fn filename(revision: i64) -> String {
    format!("generation-{revision:020}.json")
}
pub(super) fn current(lock: &Lock) -> Result<Option<Head>> {
    lock.recheck_path()?;
    if !lock.root.exists("generation-head.json")? {
        if lock.root.exists(&filename(2))? {
            return Err(Error::Changed);
        }
        return Ok(None);
    }
    let head: Head = serde_json::from_slice(&lock.root.read("generation-head.json")?)
        .map_err(|_| Error::Changed)?;
    if head.root_id != lock.root.id || !(1..=MAX_REVISIONS).contains(&head.revision) {
        return Err(Error::Changed);
    }
    read_manifest(lock, &head)?;
    Ok(Some(head))
}
pub(super) fn read_manifest(lock: &Lock, head: &Head) -> Result<Manifest> {
    lock.recheck_path()?;
    let value = Manifest::decode(&lock.root.read(&filename(head.revision))?)?;
    if &value.head()? != head || head.root_id != lock.root.id {
        return Err(Error::Changed);
    }
    Ok(value)
}
pub(super) fn verify_history(lock: &Lock, manifest: &Manifest) -> Result<()> {
    let mut cursor = manifest.previous.clone();
    let mut generations = BTreeSet::from([manifest.restore_generation]);
    while let Some(head) = cursor {
        let previous = read_manifest(lock, &head)?;
        if !generations.insert(previous.restore_generation) {
            return Err(Error::Changed);
        }
        let before = &previous
            .imports
            .values()
            .next()
            .ok_or(Error::Invalid)?
            .identity;
        let after = &manifest
            .imports
            .values()
            .next()
            .ok_or(Error::Invalid)?
            .identity;
        // This first producer supports only inactive same-epoch preparation.
        // Actual restore/epoch rotation requires the missing restore producer.
        if (
            before.installation_id,
            before.authority_id,
            before.authority_epoch,
            before.tenant_id,
            &before.origin,
        ) != (
            after.installation_id,
            after.authority_id,
            after.authority_epoch,
            after.tenant_id,
            &after.origin,
        ) {
            return Err(Error::MissingEvidence);
        }
        cursor = previous.previous;
    }
    Ok(())
}
async fn closed_snapshot(
    tx: &mut Transaction<'_, Postgres>,
    binding: Uuid,
    pin: &ImportPin,
) -> Result<()> {
    roster::runtime::target(tx, &pin.identity, &pin.admission_fence).await?;
    let row=sqlx::query("SELECT snapshot_revision,fixture_only,mode,paused,restore_ready FROM memory_item_store_state WHERE binding_id=$1 FOR UPDATE")
        .bind(binding).fetch_optional(&mut **tx).await?.ok_or(Error::Changed)?;
    if row.try_get::<i64, _>("snapshot_revision")? != pin.target_snapshot_revision
        || row.try_get::<bool, _>("fixture_only")?
        || row.try_get::<String, _>("mode")? != "off"
        || !row.try_get::<bool, _>("paused")?
        || row.try_get::<bool, _>("restore_ready")?
    {
        return Err(Error::Changed);
    }
    Ok(())
}
async fn project(
    tx: &mut Transaction<'_, Postgres>,
    manifest: &Manifest,
    head: &Head,
) -> Result<()> {
    for (binding, pin) in &manifest.imports {
        let value = serde_json::to_value(pin).map_err(|_| Error::Invalid)?;
        sqlx::query("INSERT INTO memory_cutover_generations(binding_id,root_id,revision,restore_generation,publication_id,manifest_sha256,import_pin) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(binding_id,root_id,revision) DO NOTHING")
            .bind(binding).bind(head.root_id).bind(head.revision).bind(manifest.restore_generation).bind(head.publication_id).bind(&head.manifest_sha256).bind(&value).execute(&mut **tx).await?;
        let matches:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_cutover_generations WHERE binding_id=$1 AND root_id=$2 AND revision=$3 AND restore_generation=$4 AND publication_id=$5 AND manifest_sha256=$6 AND import_pin=$7)")
            .bind(binding).bind(head.root_id).bind(head.revision).bind(manifest.restore_generation).bind(head.publication_id).bind(&head.manifest_sha256).bind(&value).fetch_one(&mut **tx).await?;
        if !matches {
            return Err(Error::Changed);
        }
        let existing:Option<(Uuid,i64)>=sqlx::query_as("SELECT root_id,revision FROM memory_cutover_current_generation WHERE binding_id=$1 FOR UPDATE").bind(binding).fetch_optional(&mut **tx).await?;
        match existing {
            None => {
                sqlx::query("INSERT INTO memory_cutover_current_generation VALUES($1,$2,$3)")
                    .bind(binding)
                    .bind(head.root_id)
                    .bind(head.revision)
                    .execute(&mut **tx)
                    .await?;
            }
            Some((root, revision)) if root == head.root_id && revision == head.revision => {}
            Some((root, revision)) if root == head.root_id && revision < head.revision => {
                sqlx::query(
                    "UPDATE memory_cutover_current_generation SET revision=$2 WHERE binding_id=$1",
                )
                .bind(binding)
                .bind(head.revision)
                .execute(&mut **tx)
                .await?;
            }
            _ => return Err(Error::Changed),
        }
    }
    Ok(())
}

fn imported(
    receipt: crate::memory::store::items::metrix::operator::LocalImportReceipt,
) -> ImportPin {
    ImportPin {
        identity: receipt.identity,
        roster: receipt.roster,
        admission_fence: receipt.admission_fence,
        target_snapshot_revision: receipt.target_snapshot_revision,
        source_head: receipt.source_head.into(),
        snapshot_id: receipt.snapshot_id,
        inventory_sha256: receipt.inventory_sha256,
        source_snapshot_sha256: receipt.source_snapshot_sha256,
        archive_manifest_sha256: receipt.archive_manifest_sha256,
        native_plan_sha256: receipt.native_plan_sha256,
        native_families_verified: receipt.native_families_verified,
        preserved_tombstones: receipt.preserved_tombstones,
    }
}

fn recheck_publication(
    lock: &Lock,
    expected: Option<&Head>,
    proposed: &Head,
    bytes: &[u8],
) -> Result<()> {
    lock.require_operator()?;
    if current(lock)?.as_ref() != expected || lock.root.read(&filename(proposed.revision))? != bytes
    {
        return Err(Error::Changed);
    }
    Ok(())
}
#[cfg(test)]
fn corrupt_head(lock: &Lock, head: &Head) -> Result<()> {
    let mut changed = head.clone();
    changed.publication_id = Uuid::new_v4();
    lock.root.replace(
        "generation-head.json",
        &serde_json::to_vec(&changed).map_err(|_| Error::Invalid)?,
        false,
    )?;
    Ok(())
}
