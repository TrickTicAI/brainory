//! Separate ingress identity. Normal agent grants never gain owner-trust writes.
use super::*;
pub struct IngressCredential {
    pub actor_id: Uuid,
    pub credential_id: Uuid,
    /// Ephemeral authenticated host delivery only; never logged or exported.
    pub token: String,
}
impl LocalSync {
    /// Explicit owner authorization, composed by the authenticated host adapter.
    /// No browser or agent dispatch route can register roots or mint this grant.
    pub async fn authorize_ingress(&self, s: &Scope, f: &Fence) -> Result<IngressCredential> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", true)
            .await?;
        let credential_id = Uuid::new_v4();
        let actor_id = Uuid::new_v4();
        let token = format!(
            "rsm_{}",
            mac(
                a.secret,
                &serde_json::to_vec(&("local-ingress-v1", credential_id))?
            )?
        );
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'agent',$4,$1,$5,$6,false,clock_timestamp()+interval '30 days')")
            .bind(credential_id).bind(s.binding_id).bind(actor_id).bind(crate::auth::hash_secret(&token)).bind(vec!["remember",INGRESS_CAPABILITY]).bind(&s.sensitivities).execute(&mut *a.tx).await?;
        a.commit().await?;
        Ok(IngressCredential {
            actor_id,
            credential_id,
            token,
        })
    }
}
