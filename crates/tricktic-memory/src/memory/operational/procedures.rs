use super::*;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Procedure {
    pub reference_kind: String,
    pub reference_id: String,
    pub reference_revision: String,
    pub steps: Vec<String>,
    pub success_criteria: Vec<String>,
}
impl Procedure {
    pub fn validate(&self) -> Result<()> {
        if !["skill_version", "workflow"].contains(&self.reference_kind.as_str())
            || self.reference_id.is_empty()
            || self.reference_id.len() > 200
            || self.reference_revision.is_empty()
            || self.reference_revision.len() > 200
            || self.steps.is_empty()
            || self.steps.len() > 64
            || self.success_criteria.is_empty()
            || self.success_criteria.len() > 32
            || self.steps.iter().chain(&self.success_criteria).any(|t| {
                t.trim().is_empty()
                    || t.chars().count() > 500
                    || domain::raw_secret_signal(t).is_some()
            })
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
    pub(super) async fn references(&self, a: &mut Access) -> Result<()> {
        let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_procedure_references WHERE binding_id=$1 AND kind=$2 AND id=$3 AND revision=$4 AND active)")
   .bind(a.scope.binding_id).bind(&self.reference_kind).bind(&self.reference_id).bind(&self.reference_revision).fetch_one(&mut *a.tx).await?;
        if active {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }
}
impl Operational {
    /// Owner-imported reference identity. No ADE filesystem/database dependency.
    pub async fn reference(
        &self,
        s: &Scope,
        f: &Fence,
        kind: &str,
        id: &str,
        revision: &str,
        active: bool,
    ) -> Result<()> {
        if !["skill_version", "workflow"].contains(&kind)
            || id.is_empty()
            || id.len() > 200
            || revision.is_empty()
            || revision.len() > 200
        {
            return Err(Error::Invalid);
        }
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        sqlx::query("INSERT INTO memory_procedure_references(binding_id,kind,id,revision,active) VALUES($1,$2,$3,$4,$5) ON CONFLICT(binding_id,kind,id) DO UPDATE SET revision=excluded.revision,active=excluded.active")
   .bind(s.binding_id).bind(kind).bind(id).bind(revision).bind(active).execute(&mut *a.tx).await?;
        a.advance().await?;
        a.commit().await
    }
    #[allow(clippy::too_many_arguments)] // Scope, fence and idempotency accompany the exact revision/outcome.
    pub async fn outcome(
        &self,
        s: &Scope,
        f: &Fence,
        id: &str,
        key: &str,
        revision: i64,
        outcome: &str,
        evidence: Value,
    ) -> Result<Value> {
        if !["success", "failure", "unknown"].contains(&outcome)
            || serde_json::to_vec(&evidence)?.len() > 16000
            || domain::raw_secret_signal(&evidence.to_string()).is_some()
        {
            return Err(Error::Invalid);
        }
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        if a.fence.paused || a.effective_mode() == memory_protocol::memory::Mode::Off {
            return Err(Error::Denied);
        }
        let mac=a.request_mac(&json!({"operation":"procedure_outcome","id":id,"revision":revision,"outcome":outcome,"evidence":evidence}))?;
        if let Some(v) = a.replay_effect(key, &mac).await? {
            a.commit().await?;
            return Ok(v);
        }
        let row = a.stored(id).await?;
        if row.revision != revision || row.recorded_until.is_some() {
            return Err(Error::Conflict);
        }
        let r: Record = serde_json::from_value(row.payload)?;
        a.authorize_record(&r)?;
        if r.kind != "procedural" {
            return Err(Error::Invalid);
        }
        let p: Procedure = serde_json::from_value(r.metadata["operational"].clone())?;
        p.validate()?;
        p.references(&mut a).await?;
        let event = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_procedure_outcomes(id,binding_id,tenant_id,item_id,item_revision,actor_id,outcome,evidence) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
   .bind(event).bind(s.binding_id).bind(s.tenant_id).bind(id).bind(revision).bind(s.actor_id).bind(outcome).bind(evidence).execute(&mut *a.tx).await?;
        a.advance().await?;
        let result = a
            .save_effect(
                key,
                &mac,
                vec![id.into()],
                json!({"outcome_id":event,"item_id":id,"revision":revision,"outcome":outcome}),
            )
            .await?;
        a.commit().await?;
        Ok(result)
    }
}
pub(super) async fn details(a: &mut Access, r: &Record) -> Result<Value> {
    let p: Procedure = match serde_json::from_value(r.metadata["operational"].clone()) {
        Ok(p) => p,
        Err(_) => return Ok(json!({"recallable":false,"state":"definition_missing"})),
    };
    let active = p.validate().is_ok() && p.references(a).await.is_ok();
    let (success,failure):(i64,i64)=sqlx::query_as("SELECT count(*) FILTER(WHERE outcome='success'),count(*) FILTER(WHERE outcome='failure') FROM memory_procedure_outcomes WHERE binding_id=$1 AND item_id=$2 AND item_revision=$3 AND evidence IS NOT NULL")
  .bind(a.scope.binding_id).bind(&r.id).bind(r.revision).fetch_one(&mut *a.tx).await?;
    Ok(
        json!({"procedure":p,"revision":r.revision,"recallable":active,"state":if active{"active"}else{"reference_unavailable"},"successful_outcomes":success,"failed_outcomes":failure,
 "usefulness_score":if success+failure>0 {(success-failure) as f64/(success+failure) as f64}else{0.0}}),
    )
}
