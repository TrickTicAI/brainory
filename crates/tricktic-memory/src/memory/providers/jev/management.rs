use super::*;
use memory_protocol::memory::ActorKind;
pub(super) fn validate(c: &Config) -> Result<()> {
    if !(1..=8).contains(&c.max_candidates)
        || !(50..=1000).contains(&c.deadline_ms)
        || !c.confidence_floor.is_finite()
        || !(0.5..=1.0).contains(&c.confidence_floor)
        || c.call_limit > 1_000_000
        || c.spend_limit_microusd > 1_000_000_000_000
        || c.microusd_per_million_input_tokens > 1_000_000_000
        || c.mode != Mode::Off
            && (c.credential.is_none()
                || c.call_limit == 0
                || c.spend_limit_microusd == 0
                || c.microusd_per_million_input_tokens == 0)
        || c.credential.as_ref().is_some_and(|c| c.revision < 1)
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
impl Selector {
    /// Owner-only explicit configuration. Does not reset consumed allowances,
    /// change any other provider, create a key, or open cloud egress policy.
    pub async fn configure(
        &self,
        scope: &Scope,
        fence: &Fence,
        expected_revision: i64,
        configuration: Config,
    ) -> Result<i64> {
        let mut a = self.providers.management(scope, fence, true).await?;
        let revision = Self::configure_with(&mut a, expected_revision, configuration).await?;
        a.commit().await?;
        Ok(revision)
    }
    pub(in crate::memory::providers) async fn configure_with(
        a: &mut Access,
        expected_revision: i64,
        configuration: Config,
    ) -> Result<i64> {
        validate(&configuration)?;
        if a.scope.actor_kind != ActorKind::Owner {
            return Err(Error::Denied);
        }
        let current = Self::settings(a).await?;
        if current.revision != expected_revision {
            return Err(Error::Conflict);
        }
        let revision = expected_revision.checked_add(1).ok_or(Error::Invalid)?;
        sqlx::query("INSERT INTO memory_jev_config(binding_id,revision,configuration) VALUES($1,$2,$3) ON CONFLICT(binding_id) DO UPDATE SET revision=excluded.revision,configuration=excluded.configuration")
            .bind(a.scope.binding_id).bind(revision).bind(serde_json::to_value(configuration)?).execute(&mut *a.tx).await?;
        Ok(revision)
    }
    /// Content-free counts only; no candidate IDs, prompt, key or response body.
    pub async fn counters(&self, scope: &Scope, fence: &Fence) -> Result<serde_json::Value> {
        let mut a = self.providers.management(scope, fence, false).await?;
        let value = Self::counters_with(&mut a).await?;
        a.commit().await?;
        Ok(value)
    }
    pub(in crate::memory::providers) async fn counters_with(
        a: &mut Access,
    ) -> Result<serde_json::Value> {
        let value:serde_json::Value=sqlx::query_scalar("SELECT jsonb_build_object('calls',count(*),'succeeded',count(*) FILTER(WHERE state='succeeded'),'failed',count(*) FILTER(WHERE state='failed'),'timeout',count(*) FILTER(WHERE state='timeout'),'unknown',count(*) FILTER(WHERE state='dispatched'),'reserved_microusd',coalesce(sum(reserved_microusd),0),'input_tokens',coalesce(sum(input_tokens),0),'included',coalesce(sum(included),0),'excluded',coalesce(sum(excluded),0),'uncertain',coalesce(sum(uncertain),0)) FROM memory_jev_usage WHERE binding_id=$1")
            .bind(a.scope.binding_id).fetch_one(&mut *a.tx).await?;
        Ok(value)
    }
}
