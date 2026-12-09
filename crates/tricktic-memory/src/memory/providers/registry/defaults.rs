//! EX-18 account-level model defaults. The owner makes one binding's tested,
//! active assignment the account default for its surface; every binding of
//! that account then follows it, including bindings created automatically on
//! first use. Defaults name no key: calls use the account's key for the
//! model's provider (EX-17), so a new token is never copied into projects.
use super::*;
use crate::memory::providers::embeddings;
use memory_protocol::memory::ActorKind;
use sqlx::{Postgres, Transaction};

async fn synthetic(tx: &mut Transaction<'static, Postgres>, binding: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_synthetic_scopes WHERE binding_id=$1)")
        .bind(binding)
        .fetch_one(&mut **tx)
        .await
}

impl Providers {
    pub(super) async fn model_defaults(&self, a: &mut Access) -> Result<Value> {
        let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('surface',surface,'revision',revision,'assignment',assignment,'source_binding_id',source_binding_id,'updated_at',updated_at) FROM memory_account_model_defaults WHERE account_id=$1 ORDER BY surface")
            .bind(a.scope.tenant_id).fetch_all(&mut *a.tx).await?;
        Ok(
            json!({"defaults":rows,"message":"Every project of this account follows these settings unless it is changed on its own."}),
        )
    }

    /// Makes this binding's active assignment the account default. A model
    /// must have passed its connection test here. `expected` is the current
    /// default revision (0 for none).
    pub(super) async fn promote_default(
        &self,
        a: &mut Access,
        s: Surface,
        expected: i64,
    ) -> Result<Value> {
        if a.scope.actor_kind != ActorKind::Owner || s == Surface::LearnedRerank {
            return Err(Error::Denied);
        }
        let row: Option<(Value, String)> = sqlx::query_as("SELECT active,active_health FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2 FOR SHARE")
            .bind(a.scope.binding_id).bind(s.key()).fetch_optional(&mut *a.tx).await?;
        let (mut assignment, health) = match row {
            Some((active, health)) => (serde_json::from_value(active)?, health),
            None => (default_assignment(s), "unverified".into()),
        };
        self.validate_assignment(s, &assignment)?;
        if let Assignment::Model { selection: m } = &mut assignment {
            if health != "ready" {
                return Err(Error::Conflict);
            }
            // A key reference applied before EX-17 belongs to this binding.
            m.credential = None;
        }
        self.independent_default(a, s, &assignment).await?;
        let current: Option<i64> = sqlx::query_scalar("SELECT revision FROM memory_account_model_defaults WHERE account_id=$1 AND surface=$2 FOR UPDATE")
            .bind(a.scope.tenant_id).bind(s.key()).fetch_optional(&mut *a.tx).await?;
        if current.unwrap_or(0) != expected {
            return Err(Error::Conflict);
        }
        let value = serde_json::to_value(&assignment)?;
        sqlx::query("INSERT INTO memory_account_model_defaults(account_id,surface,revision,assignment,source_binding_id) VALUES($1,$2,$3,$4,$5) ON CONFLICT(account_id,surface) DO UPDATE SET revision=excluded.revision,assignment=excluded.assignment,source_binding_id=excluded.source_binding_id,updated_at=clock_timestamp()")
            .bind(a.scope.tenant_id).bind(s.key()).bind(expected + 1).bind(&value).bind(a.scope.binding_id).execute(&mut *a.tx).await?;
        Ok(
            json!({"surface":s,"revision":expected+1,"assignment":value,"message":"This setting is now the account default. Every project follows it within a minute."}),
        )
    }
}

/// A new project's spend policy and worker model egress come from the
/// account's global binding (its project policy, else the tenant policy).
/// Only missing rows are added: a policy or egress the owner set or closed
/// on this binding is never reopened here.
pub(crate) async fn adopt_template(
    tx: &mut Transaction<'static, Postgres>,
    tenant: Uuid,
    binding: Uuid,
) -> sqlx::Result<()> {
    if synthetic(tx, binding).await? {
        return Ok(());
    }
    adopt_policy(tx, tenant, binding).await?;
    sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) SELECT $2,e.model_allowed,e.cloud_allowed FROM memory_job_egress e JOIN memory_facade_bindings g ON g.id=e.binding_id WHERE g.account_id=$1 AND g.scope_type='global_user' AND g.revoked_at IS NULL AND g.id<>$2 LIMIT 1 ON CONFLICT(binding_id) DO NOTHING")
        .bind(tenant).bind(binding).execute(&mut **tx).await?;
    Ok(())
}

/// The spend policy part of `adopt_template`; returns how many rows it added.
pub(super) async fn adopt_policy(
    tx: &mut Transaction<'static, Postgres>,
    tenant: Uuid,
    binding: Uuid,
) -> sqlx::Result<u64> {
    if synthetic(tx, binding).await? {
        return Ok(0);
    }
    let added = sqlx::query("INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) SELECT $1,$2,p.policy FROM memory_provider_policies p WHERE p.tenant_id=$1 AND p.scope_id IN (SELECT id FROM memory_facade_bindings WHERE account_id=$1 AND scope_type='global_user' AND revoked_at IS NULL UNION ALL SELECT $1) AND p.scope_id<>$2 ORDER BY p.scope_id=$1 LIMIT 1 ON CONFLICT(scope_id) DO NOTHING")
        .bind(tenant).bind(binding).execute(&mut **tx).await?;
    Ok(added.rows_affected())
}

/// Brings one binding to its account's current model defaults and returns
/// how many surfaces changed. A surface already on the default's model only
/// records the default revision: a key reference applied before EX-17 is
/// not a different model, and an embedding read space stays valid. A
/// per-binding change made after the last default sticks until the default
/// changes again.
pub(crate) async fn follow(
    tx: &mut Transaction<'static, Postgres>,
    tenant: Uuid,
    binding: Uuid,
) -> sqlx::Result<usize> {
    if synthetic(tx, binding).await? {
        return Ok(0);
    }
    let defaults: Vec<(String, i64, Value)> = sqlx::query_as("SELECT surface,revision,assignment FROM memory_account_model_defaults WHERE account_id=$1 ORDER BY surface")
        .bind(tenant).fetch_all(&mut **tx).await?;
    let mut changed = 0;
    for (key, revision, assignment) in defaults {
        let Some(surface) = Surface::ALL.into_iter().find(|s| s.key() == key) else {
            continue;
        };
        sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
            .bind(binding).bind(&key).bind(serde_json::to_value(default_assignment(surface)).map_err(|e| sqlx::Error::Decode(e.into()))?).execute(&mut **tx).await?;
        let (active, followed): (Value, Option<i64>) = sqlx::query_as("SELECT active,default_revision FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2 FOR UPDATE")
            .bind(binding).bind(&key).fetch_one(&mut **tx).await?;
        if followed == Some(revision) {
            continue;
        }
        if same_model(&active, &assignment) {
            sqlx::query("UPDATE memory_provider_assignments SET default_revision=$3 WHERE binding_id=$1 AND surface=$2")
                .bind(binding).bind(&key).bind(revision).execute(&mut **tx).await?;
            continue;
        }
        // The default passed its connection test where the owner applied it.
        let (applied, active): (i64, Value) = sqlx::query_as("UPDATE memory_provider_assignments SET active=$3,draft=NULL,revision=revision+1,active_revision=revision+1,active_health='ready',active_checked_at=clock_timestamp(),health='unverified',checked_at=NULL,verified_context=NULL,default_revision=$4 WHERE binding_id=$1 AND surface=$2 RETURNING revision,active")
            .bind(binding).bind(&key).bind(&assignment).bind(revision).fetch_one(&mut **tx).await?;
        sqlx::query("INSERT INTO memory_provider_history(binding_id,surface,revision,active) VALUES($1,$2,$3,$4)")
            .bind(binding).bind(&key).bind(applied).bind(active).execute(&mut **tx).await?;
        changed += 1;
    }
    first_space(tx, binding).await?;
    Ok(changed)
}

fn same_model(active: &Value, default: &Value) -> bool {
    let strip = |v: &Value| {
        let mut v = v.clone();
        if let Some(selection) = v.get_mut("selection").and_then(Value::as_object_mut) {
            selection.remove("credential");
        }
        v
    };
    strip(active) == strip(default)
}

/// A binding with no memory yet reads its active embedding space at once:
/// there is nothing to backfill, so the space is complete and switched on
/// as created. Bindings holding items keep the previewed backfill and switch.
async fn first_space(tx: &mut Transaction<'static, Postgres>, binding: Uuid) -> sqlx::Result<()> {
    let active: Option<(i64, Value)> = sqlx::query_as("SELECT active_revision,active->'selection' FROM memory_provider_assignments WHERE binding_id=$1 AND surface='memory.embedding' AND active->>'state'='model'")
        .bind(binding).fetch_optional(&mut **tx).await?;
    let Some((revision, selection)) = active else {
        return Ok(());
    };
    let occupied: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_embedding_reads WHERE binding_id=$1 AND space_id IS NOT NULL) OR EXISTS(SELECT 1 FROM memory_item_versions WHERE binding_id=$1)")
        .bind(binding).fetch_one(&mut **tx).await?;
    if occupied {
        return Ok(());
    }
    let Ok(model) = serde_json::from_value::<Model>(selection.clone()) else {
        return Ok(());
    };
    let Ok(space) = embeddings::space::validate(&model, revision) else {
        return Ok(());
    };
    let space = serde_json::to_value(space).map_err(|e| sqlx::Error::Decode(e.into()))?;
    sqlx::query("INSERT INTO memory_embedding_spaces(id,binding_id,assignment_revision,assignment,model_space,state) VALUES($1,$2,$3,$4,$5,'ready') ON CONFLICT DO NOTHING")
        .bind(Uuid::new_v4()).bind(binding).bind(revision).bind(&selection).bind(&space).execute(&mut **tx).await?;
    let id: Option<Uuid> = sqlx::query_scalar("SELECT id FROM memory_embedding_spaces WHERE binding_id=$1 AND assignment_revision=$2 AND model_space=$3 AND state='ready'")
        .bind(binding).bind(revision).bind(&space).fetch_optional(&mut **tx).await?;
    let Some(id) = id else {
        return Ok(());
    };
    sqlx::query("INSERT INTO memory_embedding_reads(binding_id,space_id,revision) VALUES($1,$2,1) ON CONFLICT(binding_id) DO UPDATE SET space_id=excluded.space_id,revision=memory_embedding_reads.revision+1 WHERE memory_embedding_reads.space_id IS NULL")
        .bind(binding).bind(id).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO memory_retrieval_config(binding_id,model_space,provider_allowed,cloud_allowed) VALUES($1,$2,true,$3) ON CONFLICT(binding_id) DO UPDATE SET model_space=excluded.model_space,provider_allowed=true,cloud_allowed=excluded.cloud_allowed")
        .bind(binding).bind(&space).bind(model.placement == Placement::Cloud).execute(&mut **tx).await?;
    Ok(())
}

/// Worker schedule: bindings whose surfaces do not yet follow their
/// account's current defaults, a bounded batch per tick.
pub async fn reconcile(context: &RuntimeAuthority) -> sqlx::Result<usize> {
    if !context.enabled() {
        return Ok(0);
    }
    let pool = context.pool();
    let due: Vec<(Uuid, Uuid)> = sqlx::query_as("SELECT b.account_id,b.id FROM memory_facade_bindings b JOIN memory_item_store_state s ON s.binding_id=b.id JOIN memory_facade_accounts a ON a.id=b.account_id WHERE b.revoked_at IS NULL AND a.revoked_at IS NULL AND s.fixture_only=$1 AND NOT EXISTS(SELECT 1 FROM memory_synthetic_scopes y WHERE y.binding_id=b.id) AND EXISTS(SELECT 1 FROM memory_account_model_defaults d WHERE d.account_id=b.account_id AND NOT EXISTS(SELECT 1 FROM memory_provider_assignments m WHERE m.binding_id=b.id AND m.surface=d.surface AND m.default_revision=d.revision)) ORDER BY b.id LIMIT 25")
        .bind(context.fixture()).fetch_all(pool).await?;
    let mut done = 0;
    for (tenant, binding) in due {
        let mut tx = pool.begin().await?;
        let result = async {
            adopt_template(&mut tx, tenant, binding).await?;
            follow(&mut tx, tenant, binding).await
        }
        .await;
        // One binding's lock or conflict never stalls the others; it is due
        // again on the next tick.
        if result.is_ok() && tx.commit().await.is_ok() {
            done += 1;
        }
    }
    Ok(done)
}
