//! Scoped grant rotation uses facade authentication, never another token cache.
//! Raw material is hydrated only for the authenticated daemon command channel.
use super::*;
use crate::memory::store::items::Access;
use hmac::{Hmac, Mac};
use sha2::Sha256;

pub(super) fn material(secret: Uuid, id: Uuid) -> Result<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|_| Error::Invalid)?;
    mac.update(b"memory-client-credential-v1");
    mac.update(id.as_bytes());
    Ok(format!("rsm_{}", hex::encode(mac.finalize().into_bytes())))
}

pub(super) async fn issue(a: &mut Access, client: Uuid) -> Result<Uuid> {
    let s = &a.scope;
    let id = Uuid::new_v4();
    let token = material(a.secret, id)?;
    // Enrolled clients never inherit browser administration, export or erasure.
    let allowed = [
        "recall",
        "remember",
        "correct",
        "forget",
        "memory.mark_useful",
        "memory.request_promotion",
        "memory.promotion_status",
        "memory.execute_promotion",
    ];
    // Global profiles may recall and vote on their own delivered receipts when
    // the enrolling owner grants both capabilities. Never inherit content
    // mutation, capture or administrative authority from the project profile.
    let global_recall = s.scope_type == "global_user";
    let capabilities: Vec<String> = s
        .capabilities
        .iter()
        .filter(|v| {
            allowed.contains(&v.as_str())
                && (!global_recall || matches!(v.as_str(), "recall" | "memory.mark_useful"))
        })
        .cloned()
        .collect();
    if !capabilities.iter().any(|c| c == "recall") {
        return Err(Error::Denied);
    }
    let actor = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'agent',$4,$1,$5,$6,$7,clock_timestamp()+interval '30 days')")
        .bind(id).bind(s.binding_id).bind(actor).bind(crate::auth::hash_secret(&token))
        .bind(&capabilities).bind(&s.sensitivities).bind(s.read_only || (global_recall && !capabilities.iter().any(|c| c == "memory.mark_useful"))).execute(&mut *a.tx).await?;
    if s.scope_type == "business_context" {
        let n = sqlx::query("INSERT INTO memory_business_enrollments(binding_id,actor_id,specialist_id,config_version_id,config_revision,context_revision,grant_revision,mode,capabilities,native_coverage,runtime) SELECT binding_id,$3,specialist_id,config_version_id,config_revision,context_revision,grant_revision,mode,capabilities,'{\"state\":\"unavailable\"}'::jsonb,runtime FROM memory_business_enrollments WHERE binding_id=$1 AND actor_id=$2")
            .bind(s.binding_id).bind(s.actor_id).bind(actor).execute(&mut *a.tx).await?.rows_affected();
        if n != 1 {
            return Err(Error::Denied);
        }
    }
    // Keep grant history; revoke every prior credential for this client before
    // publishing the replacement generation. Offline status stays pending.
    revoke(a, client).await?;
    sqlx::query("UPDATE memory_capture_sources SET actor_id=$3,fence=NULL WHERE binding_id=$1 AND actor_id=(SELECT g.actor_id FROM memory_clients c JOIN memory_facade_grants g ON g.id=c.credential_id WHERE c.id=$2)")
        .bind(a.scope.binding_id).bind(client).bind(actor).execute(&mut *a.tx).await?;
    sqlx::query("INSERT INTO memory_client_credentials(client_id,grant_id) VALUES($1,$2)")
        .bind(client)
        .bind(id)
        .execute(&mut *a.tx)
        .await?;
    sqlx::query("UPDATE memory_clients SET credential_id=$2,revoked=false,cleanup_complete=false WHERE id=$1")
        .bind(client).bind(id).execute(&mut *a.tx).await?;
    Ok(id)
}
pub(super) async fn revoke(a: &mut Access, client: Uuid) -> Result<()> {
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp(),revision=revision+1 WHERE id=(SELECT credential_id FROM memory_clients WHERE id=$1 AND binding_id=$2) AND revoked_at IS NULL")
        .bind(client).bind(a.scope.binding_id).execute(&mut *a.tx).await?;
    Ok(())
}

/// Closed preparation must fence every previously issued key, including a
/// historical grant that became live again outside the normal rotation path.
/// Validate the complete set before changing anything; never revoke an owner or
/// another binding through a malformed client credential relation.
pub(super) async fn revoke_history(a: &mut Access, client: Uuid) -> Result<()> {
    let current: Option<Uuid> = sqlx::query_scalar(
        "SELECT credential_id FROM memory_clients WHERE id=$1 AND binding_id=$2 FOR UPDATE",
    )
    .bind(client)
    .bind(a.scope.binding_id)
    .fetch_optional(&mut *a.tx)
    .await?
    .ok_or(Error::NotFound)?;
    let mut ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT grant_id FROM memory_client_credentials WHERE client_id=$1 FOR SHARE",
    )
    .bind(client)
    .fetch_all(&mut *a.tx)
    .await?;
    ids.extend(current);
    ids.sort_unstable();
    ids.dedup();
    let rows = sqlx::query(
        "SELECT id,binding_id,actor_kind FROM memory_facade_grants WHERE id=ANY($1) FOR UPDATE",
    )
    .bind(&ids)
    .fetch_all(&mut *a.tx)
    .await?;
    if rows.len() != ids.len()
        || rows.iter().any(|r| {
            r.get::<Uuid, _>("binding_id") != a.scope.binding_id
                || r.get::<String, _>("actor_kind") != "agent"
        })
    {
        return Err(Error::Denied);
    }
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp(),revision=revision+1 WHERE id=ANY($1) AND revoked_at IS NULL")
        .bind(&ids).execute(&mut *a.tx).await?;
    Ok(())
}
