//! D10 owned request/response copies. No request body or diagnostic log exists.
use super::*;
pub const FAMILY: &str = "D10.providers";
pub const CONFIGURATION_COLLECTIONS: &[&str] =
    &["assignments", "history", "policies", "credentials"];
pub const COPIES: &[&str] = &[
    "memory_provider_usage.response",
    "memory_provider_usage.request_mac",
];
impl Providers {
    /// Portable nonsecret configuration. Enumerate every collection plus usage;
    /// history is not replaced by the latest assignment snapshot.
    pub async fn export_configuration_page(
        &self,
        scope: &Scope,
        fence: &Fence,
        collection: &str,
        after: Option<&str>,
    ) -> Result<Value> {
        let mut a = self
            .store
            .access(scope, fence, "memory.export", false)
            .await?;
        let source=match collection {
            "assignments"=>"SELECT surface AS cursor,jsonb_build_object('surface',surface,'revision',revision,'active_revision',active_revision,'active',active,'draft',draft,'health',health,'checked_at',checked_at) AS payload FROM memory_provider_assignments WHERE binding_id=$1",
            "history"=>"SELECT id::text AS cursor,jsonb_build_object('id',id,'surface',surface,'revision',revision,'active',active,'changed_at',changed_at) AS payload FROM memory_provider_history WHERE binding_id=$1",
            "policies"=>"SELECT scope_id::text AS cursor,jsonb_build_object('scope',CASE WHEN scope_id=tenant_id THEN 'tenant' ELSE 'project' END,'revision',revision,'policy',policy) AS payload FROM memory_provider_policies WHERE scope_id=$1 OR scope_id=(SELECT account_id FROM memory_facade_bindings WHERE id=$1)",
            "credentials"=>"SELECT id::text AS cursor,jsonb_build_object('id',id,'surface',surface,'revision',revision,'revoked',revoked,'custody','rebind_required') AS payload FROM memory_provider_credentials WHERE binding_id=$1",
            _=>return Err(Error::Invalid),
        };
        let query=format!("SELECT cursor,payload FROM ({source}) c WHERE ($2::text IS NULL OR cursor>$2) ORDER BY cursor LIMIT 101");
        let mut rows: Vec<(String, Value)> = sqlx::query_as(&query)
            .bind(scope.binding_id)
            .bind(after)
            .fetch_all(&mut *a.tx)
            .await?;
        let more = rows.len() > 100;
        rows.truncate(100);
        let next = if more {
            rows.last().map(|r| r.0.clone())
        } else {
            None
        };
        a.commit().await?;
        Ok(
            json!({"family":FAMILY,"collection":collection,"items":rows.into_iter().map(|r|r.1).collect::<Vec<_>>(),"next_cursor":next}),
        )
    }
    /// Requires an existing durable erasure fence; cannot erase arbitrary IDs.
    pub async fn erase_batch(&self, scope: &Scope, fence: &Fence, ledger: Uuid) -> Result<bool> {
        erase_batch(&self.store, scope, fence, ledger).await
    }
    pub async fn verify_absent(&self, scope: &Scope, fence: &Fence, ledger: Uuid) -> Result<bool> {
        verify_absent(&self.store, scope, fence, ledger).await
    }
    /// Content responses are transient caches; portable export retains only
    /// assignment/accounting metadata, never encrypted secrets or request MACs.
    pub async fn export_page(
        &self,
        scope: &Scope,
        fence: &Fence,
        after: Option<Uuid>,
    ) -> Result<Value> {
        let mut a = self
            .store
            .access(scope, fence, "memory.export", false)
            .await?;
        let mut rows:Vec<(Uuid,Value)>=sqlx::query_as("SELECT id,jsonb_build_object('id',id,'surface',surface,'generation_mode',generation_mode,'job_id',job_id,'external_retention',external_retention,'assignment_revision',assignment_revision,'assignment',assignment,'purpose',purpose,'state',state,'attempts',attempts,'reserved_microusd',reserved_microusd,'cost',cost,'lineages',lineages,'incarnations',incarnations,'created_at',created_at) FROM memory_provider_usage WHERE tenant_id=$1 AND binding_id=$2 AND ($3::uuid IS NULL OR id>$3) ORDER BY id LIMIT 101").bind(scope.tenant_id).bind(scope.binding_id).bind(after).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 100;
        rows.truncate(100);
        let next = if more { rows.last().map(|r| r.0) } else { None };
        a.commit().await?;
        Ok(
            json!({"family":FAMILY,"usage":rows.into_iter().map(|r|r.1).collect::<Vec<_>>(),"next_cursor":next,"external_disposition":"Provider retention requires a separately verified provider deletion process."}),
        )
    }
    pub async fn expire_caches(&self) -> Result<u64> {
        if !self.enabled {
            return Err(Error::Unavailable);
        }
        // A dropped outer request may not reach its result handler. Expired
        // durable reservations keep unknown cost and an explicit interruption.
        sqlx::query("UPDATE memory_provider_usage SET state='failed',failure=coalesce(failure,'{\"class\":\"interrupted\",\"subtype\":\"reservation_expired\"}'::jsonb),finished_at=clock_timestamp() WHERE state IN ('reserved','dispatched') AND expires_at<clock_timestamp()")
            .execute(&self.pool).await?;
        Ok(sqlx::query("UPDATE memory_provider_usage SET response=NULL,request_mac=NULL WHERE created_at<clock_timestamp()-interval '15 minutes' AND (response IS NOT NULL OR request_mac IS NOT NULL)").execute(&self.pool).await?.rows_affected())
    }
}
async fn require(a: &mut Access, ledger: Uuid) -> Result<()> {
    let found: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$2)",
    )
    .bind(a.scope.binding_id)
    .bind(ledger)
    .fetch_one(&mut *a.tx)
    .await?;
    if found {
        Ok(())
    } else {
        Err(Error::NotFound)
    }
}
async fn absent(a: &mut Access, ledger: Uuid) -> Result<bool> {
    let dirty:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_provider_usage u JOIN memory_item_erasure_fences f ON f.binding_id=u.binding_id AND (f.lineage_id=ANY(u.lineages) OR f.source_incarnation=ANY(u.incarnations)) WHERE f.binding_id=$1 AND f.job_id=$2 AND (u.response IS NOT NULL OR u.request_mac IS NOT NULL))").bind(a.scope.binding_id).bind(ledger).fetch_one(&mut *a.tx).await?;
    Ok(!dirty)
}

// Lifecycle-only composition never loads credential custody or invokes a provider.
pub async fn erase_batch(
    store: &ItemStore,
    scope: &Scope,
    fence: &Fence,
    ledger: Uuid,
) -> Result<bool> {
    let mut a = store.access(scope, fence, "memory.erase", true).await?;
    require(&mut a, ledger).await?;
    sqlx::query("UPDATE memory_provider_usage SET response=NULL,request_mac=NULL,state=CASE WHEN state='succeeded' THEN state ELSE 'cancelled' END WHERE id IN(SELECT u.id FROM memory_provider_usage u JOIN memory_item_erasure_fences f ON f.binding_id=u.binding_id AND (f.lineage_id=ANY(u.lineages) OR f.source_incarnation=ANY(u.incarnations)) WHERE f.binding_id=$1 AND f.job_id=$2 AND (u.response IS NOT NULL OR u.request_mac IS NOT NULL) ORDER BY u.id LIMIT 100)").bind(scope.binding_id).bind(ledger).execute(&mut *a.tx).await?;
    let done = absent(&mut a, ledger).await?;
    a.commit().await?;
    Ok(done)
}

pub async fn verify_absent(
    store: &ItemStore,
    scope: &Scope,
    fence: &Fence,
    ledger: Uuid,
) -> Result<bool> {
    let mut a = store.access(scope, fence, "memory.erase", false).await?;
    require(&mut a, ledger).await?;
    let result = absent(&mut a, ledger).await?;
    a.commit().await?;
    Ok(result)
}
