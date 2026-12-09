use super::*;
impl Context {
    pub async fn workspaces(&self, s: &Scope, f: &Fence) -> Result<Value> {
        let mut a = self.gate(s, f).await?;
        if !s.sensitivities.iter().any(|v| v == "normal") {
            a.commit().await?;
            return Ok(json!({"items":[],"capped":false,"experimental_inclusion_available":false}));
        }
        let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('source_id',x.id,'observation_id',x.observation->>'id','workspace_id',x.workspace_id,'session_id',x.session_id,'agent',x.agent,'branch_ref',x.observation->>'branch_ref','commit_oid',x.observation->>'commit_oid','dirty',x.observation->'dirty') FROM memory_capture_sources x WHERE x.binding_id=$1 AND (x.actor_id=$2 OR $3) AND x.repository_id=$4 AND NOT x.erased AND NOT x.excluded AND NOT x.internal AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=$5 AND (e.lineage_id=x.lineage OR e.source_incarnation=x.incarnation)) ORDER BY x.id LIMIT 51").bind(s.binding_id).bind(s.actor_id).bind(s.actor_kind==memory_protocol::memory::ActorKind::Owner).bind(s.repository_id).bind(s.tenant_id).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 50;
        let rows: Vec<_> = rows.into_iter().take(50).collect();
        a.commit().await?;
        Ok(
            json!({"items":rows,"capped":more,"experimental_inclusion_available":s.actor_kind==memory_protocol::memory::ActorKind::Owner}),
        )
    }
}
