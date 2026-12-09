//! Explicit owner enrollment, separate from broad-inheriting host first use.
//! No model call, automatic promotion, account-policy edit or provider enablement.
use super::*;
use memory_protocol::memory::providers::{Limits, Policy};
use rand::RngCore;
use serde::Deserialize;

const CONTRACT: &str = "memory.synthetic-scope.v1";
const CAPABILITIES: &[&str] = &[
    "recall",
    "remember",
    "correct",
    "forget",
    "memory.inspect",
    "memory.manage_content",
    "memory.manage_clients",
    "memory.integrate_clients",
    "memory.manage_models",
    "memory.capture",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Open {
    contract_version: String,
    /// A stable name: reconnecting never recreates a scope or resets budgets.
    name: String,
    /// Explicit confirmation of the data boundary, not inferred from a name.
    synthetic_only: bool,
    fence: Fence,
}

pub(super) async fn open(
    State(authority): State<Authority>,
    headers: HeaderMap,
    Json(request): Json<Open>,
) -> Result<Json<Value>, Failure> {
    let invalid = Failure::invalid;
    if request.contract_version != CONTRACT
        || !request.synthetic_only
        || !request.name.starts_with("synthetic-")
        || !(11..=80).contains(&request.name.len())
        || !request
            .name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(invalid());
    }
    let principal = authority.principal_scope(&headers, true).await?;
    let scope = &principal.scope;
    if scope.actor_kind != ActorKind::Owner
        || scope.read_only
        || !scope
            .capabilities
            .iter()
            .any(|c| c == "memory.manage_models")
        || !scope.sensitivities.iter().any(|s| s == "normal")
    {
        return Err(Failure::denied());
    }
    let mut access = authority
        .store
        .access(scope, &request.fence, "memory.manage_clients", true)
        .await
        .map_err(failure)?;
    let unavailable = |_| Failure::unavailable();
    // Same account/name lock as host first-use identity; the unique repository
    // identity additionally prevents racing host enrollment from being adopted.
    let binding = host::stable(&[
        "binding",
        &scope.upstream_owner_id,
        "project",
        &request.name,
    ]);
    let repository = host::stable(&["repository", &scope.upstream_owner_id, &request.name]);
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,138))")
        .bind(binding.to_string())
        .execute(&mut *access.tx)
        .await
        .map_err(unavailable)?;
    // Never delegate for longer than either authenticating credential/grant.
    let expires: Option<time::OffsetDateTime> = sqlx::query_scalar("SELECT least(c.expires_at,g.expires_at,clock_timestamp()+interval '1 hour') FROM memory_service_credentials c JOIN memory_facade_grants g ON g.id=c.grant_id WHERE c.id=$1 AND g.id=$2 AND c.revoked_at IS NULL AND g.revoked_at IS NULL AND c.expires_at>clock_timestamp() AND g.expires_at>clock_timestamp() AND security_authority_current(c.security_generation) AND security_authority_current(g.security_generation) FOR SHARE OF c,g")
        .bind(principal.credential_id).bind(principal.grant_id)
        .fetch_optional(&mut *access.tx).await.map_err(unavailable)?;
    let expires = expires.ok_or_else(Failure::denied)?;
    let existing: Option<(Uuid, Option<time::OffsetDateTime>)> = sqlx::query_as("SELECT id,revoked_at FROM memory_facade_bindings WHERE account_id=$1 AND upstream_project_id=$2 AND scope_type='project'")
        .bind(scope.tenant_id).bind(&request.name)
        .fetch_optional(&mut *access.tx).await.map_err(unavailable)?;
    let caps: Vec<String> = CAPABILITIES
        .iter()
        .filter(|c| scope.capabilities.iter().any(|held| held == **c))
        .map(|c| (*c).into())
        .collect();
    let created = existing.is_none();
    let grant = if let Some((found, revoked)) = existing {
        if found != binding || revoked.is_some() {
            return Err(Failure::denied());
        }
        // An ordinary project, another creator's scope, a revoked grant or
        // changed delegation is never adopted or repaired by reconnecting.
        let grant: Option<Uuid> = sqlx::query_scalar("SELECT g.id FROM memory_synthetic_scopes s JOIN memory_facade_grants g ON g.id=s.owner_grant_id WHERE s.binding_id=$1 AND s.parent_grant_id=$2 AND g.actor_id=$3 AND g.actor_kind='owner' AND NOT g.read_only AND g.revoked_at IS NULL AND security_authority_current(g.security_generation) AND g.capabilities=$4 AND g.sensitivities=ARRAY['normal']::text[] FOR UPDATE OF g")
            .bind(binding).bind(principal.grant_id).bind(scope.actor_id).bind(&caps)
            .fetch_optional(&mut *access.tx).await.map_err(unavailable)?;
        grant.ok_or_else(Failure::denied)?
    } else {
        sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project',$4)")
            .bind(binding).bind(scope.tenant_id).bind(repository).bind(&request.name)
            .execute(&mut *access.tx).await.map_err(unavailable)?;
        sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode,paused) VALUES($1,$2,ARRAY[1,1,1],1,true,'learn',false)")
            .bind(binding).bind(authority.context.fixture())
            .execute(&mut *access.tx).await.map_err(unavailable)?;
        let grant = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$1,$4,ARRAY['normal'],false,$5)")
            .bind(grant).bind(binding).bind(scope.actor_id).bind(&caps).bind(expires)
            .execute(&mut *access.tx).await.map_err(unavailable)?;
        sqlx::query("INSERT INTO memory_synthetic_scopes(binding_id,parent_grant_id,owner_grant_id) VALUES($1,$2,$3)")
            .bind(binding).bind(principal.grant_id).bind(grant)
            .execute(&mut *access.tx).await.map_err(unavailable)?;
        let policy = Policy {
            cloud_allowed: false,
            endpoints: vec![],
            regions: vec![],
            sensitivities: vec!["normal".into()],
            diagnostic_body_capture: false,
            limits: Limits {
                requests_per_hour: 32,
                concurrency: 1,
                spend_microusd_per_hour: 250_000,
                max_attempts: 1,
                timeout_ms: 800,
            },
        };
        sqlx::query(
            "INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) VALUES($1,$2,$3)",
        )
        .bind(scope.tenant_id)
        .bind(binding)
        .bind(json!(policy))
        .execute(&mut *access.tx)
        .await
        .map_err(unavailable)?;
        sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,false,false)")
            .bind(binding).execute(&mut *access.tx).await.map_err(unavailable)?;
        grant
    };
    // A reconnect can extend this delegation but never the expiry of old tokens.
    // It does not touch data, scope policies, provider configs or allowances.
    sqlx::query("UPDATE memory_facade_grants SET expires_at=greatest(expires_at,$2) WHERE id=$1")
        .bind(grant)
        .bind(expires)
        .execute(&mut *access.tx)
        .await
        .map_err(unavailable)?;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let token = hex::encode(bytes);
    let credential = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_service_credentials(id,grant_id,token_hash,expires_at) VALUES($1,$2,$3,$4)")
        .bind(credential).bind(grant).bind(crate::auth::hash_secret(&token)).bind(expires)
        .execute(&mut *access.tx).await.map_err(unavailable)?;
    sqlx::query("INSERT INTO memory_facade_audit(request_id,grant_id,operation,outcome) VALUES($1,$2,'synthetic_scope.open',$3)")
        .bind(Uuid::new_v4()).bind(principal.grant_id).bind(if created {"created"} else {"connected"})
        .execute(&mut *access.tx).await.map_err(unavailable)?;
    access.commit().await.map_err(failure)?;
    let (scope, fence) = authority.grant_principal(grant).await?;
    Ok(Json(json!({"contract_version":CONTRACT,"created":created,
        "scope":scope,"fence":fence,"credential_id":credential,"token":token,
        "expires_at":expires.unix_timestamp(),"account_defaults":"never_inherit"})))
}
