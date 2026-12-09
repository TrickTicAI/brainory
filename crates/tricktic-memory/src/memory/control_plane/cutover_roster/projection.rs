use super::*;
use sqlx::{PgPool, Postgres, Row, Transaction};

pub struct Roster {
    pool: PgPool,
    root: Root,
}
impl Roster {
    pub fn new(pool: PgPool, root: Root) -> Self {
        Self { pool, root }
    }

    /// Operator-only metadata publication. The exact existing target must remain
    /// non-fixture, Off, paused and restore-closed. No identity is provisioned.
    pub async fn publish(&self, manifest: &Manifest) -> Result<Receipt> {
        let head = manifest.head()?;
        if head.root_id != self.root.id {
            return Err(Error::Changed);
        }
        let guard = self.root.lock(true)?;
        let mut tx = self.pool.begin().await?;
        // Both an authenticated OS operator and the migration owner are needed.
        // Ordinary service grants and runtime SQL roles cannot publish metadata.
        let operator: bool = sqlx::query_scalar("SELECT count(*)=2 AND bool_and(pg_get_userbyid(relowner)=current_user) FROM pg_class WHERE oid IN ('public.memory_cutover_rosters'::regclass,'public.memory_cutover_publications'::regclass)")
            .fetch_one(&mut *tx).await?;
        if !operator {
            return Err(Error::Denied);
        }
        target(&mut tx, &manifest.identity, true).await?;
        let current = guard.head()?;
        if let Some(current) = &current {
            let authoritative = guard.manifest(current)?;
            if authoritative.identity != manifest.identity {
                return Err(Error::Changed);
            }
            if head.revision < current.revision {
                if guard.manifest(&head)?.canonical()? != manifest.canonical()? {
                    return Err(Error::Changed);
                }
                verify_projection(&mut tx, &authoritative).await?;
                verify_publication(&mut tx, manifest).await?;
                tx.commit().await?;
                return Ok(receipt(head, current.clone(), manifest.components.len()));
            }
            if current != &head && Some(current) != manifest.previous.as_ref() {
                return Err(Error::Changed);
            }
            // A new publication cannot build on an unprojected predecessor.
            // The exact current publication retry repairs that interrupted step.
            if current != &head {
                verify_projection(&mut tx, &authoritative).await?;
            }
        }
        // Keep target row locks while durably advancing the independent head.
        // If SQL subsequently fails, readers close; retry exact manifest only.
        let current = guard.advance(manifest)?;
        project(&mut tx, manifest).await?;
        verify_projection(&mut tx, manifest).await?;
        tx.commit().await?;
        Ok(receipt(head, current, manifest.components.len()))
    }

    /// No path, home, account, bearer or database URL appears in this report.
    /// This is desired-state/projection evidence, never current enforcement.
    pub async fn inspect(&self) -> Result<Inspection> {
        let guard = self.root.lock(false)?;
        let current = guard.head()?.ok_or(Error::Unavailable)?;
        let manifest = guard.manifest(&current)?;
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await?;
        target(&mut tx, &manifest.identity, false).await?;
        verify_projection(&mut tx, &manifest).await?;
        let active = manifest
            .components
            .iter()
            .filter(|c| c.desired == Disposition::Active)
            .count();
        tx.commit().await?;
        Ok(Inspection {
            contract: VERSION,
            current,
            desired_active: active,
            desired_fenced_offline: manifest.components.len() - active,
            projection_verified: true,
            active_acknowledgements_verified: false,
            offline_fencing_verified: false,
            inventory_complete: false,
            production_ready: false,
        })
    }
}
fn receipt(publication: Head, current: Head, desired_components: usize) -> Receipt {
    Receipt {
        contract: VERSION,
        publication,
        current,
        desired_components,
        projection_verified: true,
        inventory_complete: false,
        production_ready: false,
    }
}
async fn target(tx: &mut Transaction<'_, Postgres>, i: &Identity, writing: bool) -> Result<()> {
    let row = target_identity(tx, i, writing).await?;
    if row.try_get::<bool, _>("fixture_only")?
        || row.try_get::<String, _>("mode")? != "off"
        || !row.try_get::<bool, _>("paused")?
        || row.try_get::<bool, _>("restore_ready")?
    {
        return Err(Error::Denied);
    }
    Ok(())
}
// Shared exact identity/locking semantics. Publication separately requires a
// closed target; runtime membership verification cannot imply that phase.
pub(super) async fn target_identity(
    tx: &mut Transaction<'_, Postgres>,
    i: &Identity,
    writing: bool,
) -> Result<sqlx::postgres::PgRow> {
    let select = "SELECT v.installation_id,v.epoch,v.base_url,b.revision,b.account_id,a.authority_id,s.fixture_only,s.mode,s.paused,s.restore_ready,s.policy_epochs,s.permission_revision,s.deletion_watermark FROM memory_item_store_state s JOIN memory_facade_bindings b ON b.id=s.binding_id JOIN memory_facade_accounts a ON a.id=b.account_id JOIN memory_facade_authorities v ON v.id=a.authority_id WHERE s.binding_id=$1 AND b.revoked_at IS NULL AND a.revoked_at IS NULL AND v.revoked_at IS NULL";
    let query = if writing {
        format!("{select} FOR UPDATE OF s FOR SHARE OF b,a,v")
    } else {
        select.to_owned()
    };
    let row = sqlx::query(&query)
        .bind(i.binding_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Changed)?;
    if row.try_get::<memory_protocol::Uuid, _>("installation_id")? != i.installation_id
        || row.try_get::<memory_protocol::Uuid, _>("account_id")? != i.tenant_id
        || row.try_get::<memory_protocol::Uuid, _>("authority_id")? != i.authority_id
        || row.try_get::<i64, _>("epoch")? != i.authority_epoch
        || row.try_get::<i64, _>("revision")? != i.binding_revision
        || row.try_get::<String, _>("base_url")? != i.origin
    {
        return Err(Error::Changed);
    }
    Ok(row)
}
async fn verify_publication(tx: &mut Transaction<'_, Postgres>, manifest: &Manifest) -> Result<()> {
    let head = manifest.head()?;
    let row = sqlx::query("SELECT root_id,publication_id,manifest_sha256,manifest FROM memory_cutover_publications WHERE binding_id=$1 AND revision=$2 AND octet_length(manifest::text)<=2097152")
        .bind(manifest.identity.binding_id).bind(head.revision).fetch_optional(&mut **tx).await?.ok_or(Error::Changed)?;
    let saved: Manifest =
        serde_json::from_value(row.try_get("manifest")?).map_err(|_| Error::Changed)?;
    if row.try_get::<memory_protocol::Uuid, _>("root_id")? != head.root_id
        || row.try_get::<memory_protocol::Uuid, _>("publication_id")? != head.publication_id
        || row.try_get::<String, _>("manifest_sha256")? != head.manifest_sha256
        || saved.canonical()? != manifest.canonical()?
    {
        return Err(Error::Changed);
    }
    Ok(())
}
pub(super) async fn verify_projection(
    tx: &mut Transaction<'_, Postgres>,
    manifest: &Manifest,
) -> Result<()> {
    let head = manifest.head()?;
    let row = sqlx::query(
        "SELECT root_id,revision,manifest_sha256 FROM memory_cutover_rosters WHERE binding_id=$1",
    )
    .bind(manifest.identity.binding_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Changed)?;
    if row.try_get::<memory_protocol::Uuid, _>("root_id")? != head.root_id
        || row.try_get::<i64, _>("revision")? != head.revision
        || row.try_get::<String, _>("manifest_sha256")? != head.manifest_sha256
    {
        return Err(Error::Changed);
    }
    verify_publication(tx, manifest).await
}
async fn project(tx: &mut Transaction<'_, Postgres>, manifest: &Manifest) -> Result<()> {
    let head = manifest.head()?;
    sqlx::query("INSERT INTO memory_cutover_publications(binding_id,root_id,revision,publication_id,manifest_sha256,manifest) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(binding_id,revision) DO NOTHING")
        .bind(manifest.identity.binding_id).bind(head.root_id).bind(head.revision).bind(head.publication_id)
        .bind(&head.manifest_sha256).bind(serde_json::to_value(manifest).map_err(|_|Error::Invalid)?)
        .execute(&mut **tx).await?;
    verify_publication(tx, manifest).await?;
    sqlx::query("INSERT INTO memory_cutover_rosters(binding_id,root_id,revision,manifest_sha256) VALUES($1,$2,$3,$4) ON CONFLICT(binding_id) DO UPDATE SET revision=excluded.revision,manifest_sha256=excluded.manifest_sha256 WHERE memory_cutover_rosters.root_id=excluded.root_id AND memory_cutover_rosters.revision<excluded.revision")
        .bind(manifest.identity.binding_id).bind(head.root_id).bind(head.revision).bind(&head.manifest_sha256)
        .execute(&mut **tx).await?;
    Ok(())
}
