use super::super::{credentials::Material, rerank::source};
use super::*;
use crate::memory::{domain, retrieval::automatic};
use memory_protocol::memory::{providers::rerank::Selection, retrieval::Recall};
pub(super) struct Admitted {
    pub body: Vec<u8>,
    pub key: Material,
    pub candidates: Vec<wire::Candidate>,
    pub effect: Uuid,
    pub token_bound: u64,
    pub remaining_calls: u64,
    pub remaining_spend: u64,
}
impl Selector {
    pub(super) async fn admit(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        settings: &Settings,
        ids: &[(String, i64)],
    ) -> Result<Admitted> {
        if !self.providers.enabled
            || settings.config.mode == Mode::Off
            || ids.is_empty()
            || ids.len() > settings.config.max_candidates
            || q.as_of.is_some()
            || q.valid_at.is_some()
            || q.include_historical_workspaces
            || domain::raw_secret_signal(&q.query).is_some()
        {
            return Err(Error::Denied);
        }
        let mut a = self
            .providers
            .store
            .access(scope, fence, "recall", false)
            .await?;
        if a.effective_mode() == memory_protocol::memory::Mode::Off
            || Self::settings(&mut a).await? != *settings
        {
            return Err(Error::Conflict);
        }
        let policies = super::policy::policies(&mut a, settings).await?;
        let selection = Selection {
            workspace_id: q.workspace_id,
            observation_id: q.observation_id,
        };
        let mut candidates = Vec::new();
        for (id, revision) in ids {
            let (r, _) = source::hydrate(&mut a, id, &selection).await?;
            if r.revision != *revision
                || automatic::foreign(&r, q, scope)
                || r.instruction_risk != "none"
                || policies
                    .iter()
                    .any(|p| !p.sensitivities.contains(&r.sensitivity))
                || [&r.title, &r.summary, &r.content]
                    .iter()
                    .any(|s| domain::raw_secret_signal(s).is_some())
                || !crate::memory::operational::recallable(&mut a, &r).await?
            {
                return Err(Error::Denied);
            }
            candidates.push(wire::Candidate::from_record(&r));
        }
        let body = wire::request(&q.query, &candidates)?;
        let credential = settings.config.credential.as_ref().ok_or(Error::NotFound)?;
        let sealed:Option<Vec<u8>>=sqlx::query_scalar("SELECT sealed FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider='jev' AND id=$2 AND revision=$3 AND NOT revoked FOR SHARE")
            .bind(scope.tenant_id).bind(credential.id).bind(credential.revision).fetch_optional(&mut *a.tx).await?;
        let key = self.providers.custody().open_account(
            scope.tenant_id,
            "jev",
            credential.id,
            credential.revision,
            &sealed.ok_or(Error::NotFound)?,
        )?;
        // Worst-case input tokens <= UTF-8 request bytes; no refund is inferred
        // from missing usage, cancellation, provider failure or process death.
        let token_bound = body.len() as u64;
        let reserve = token_bound
            .checked_mul(settings.config.microusd_per_million_input_tokens)
            .and_then(|n| n.checked_add(999999))
            .ok_or(Error::Invalid)?
            / 1000000;
        // Serialize admissions under a separate transaction after releasing
        // configuration SHARE locks, avoiding lock upgrades across requests.
        a.commit().await?;
        let mut tx = self.providers.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,24024))")
            .bind(scope.tenant_id.to_string())
            .execute(&mut *tx)
            .await?;
        for (index, policy) in policies.iter().enumerate() {
            let binding = (index > 0).then_some(scope.binding_id);
            let (calls, active) = super::policy::counts(&mut tx, scope.tenant_id, binding).await?;
            let (other_calls,other_active):(i64,i64)=sqlx::query_as("SELECT coalesce(sum(requests_reserved) FILTER(WHERE created_at>=date_trunc('hour',clock_timestamp())),0)::bigint,count(*) FILTER(WHERE state IN ('reserved','dispatched') AND expires_at>clock_timestamp()) FROM memory_provider_usage WHERE tenant_id=$1 AND ($2::uuid IS NULL OR binding_id=$2) AND (created_at>=date_trunc('hour',clock_timestamp()) OR expires_at>clock_timestamp())")
                .bind(scope.tenant_id).bind(binding).fetch_one(&mut *tx).await?;
            if calls + other_calls >= i64::from(policy.limits.requests_per_hour) {
                return Err(Error::Quota);
            }
            if active + other_active >= i64::from(policy.limits.concurrency) {
                return Err(Error::Busy);
            }
        }
        let limits:Option<(i64,i64)>=sqlx::query_as("UPDATE memory_jev_config SET calls=calls+1,reserved_microusd=reserved_microusd+$3 WHERE binding_id=$1 AND revision=$2 AND calls<$4 AND reserved_microusd<=$5-$3 RETURNING calls,reserved_microusd")
            .bind(scope.binding_id).bind(settings.revision).bind(reserve as i64)
            .bind(settings.config.call_limit as i64).bind(settings.config.spend_limit_microusd as i64).fetch_optional(&mut *tx).await?;
        let (calls, spend) = limits.ok_or(Error::Quota)?;
        let effect = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_jev_usage(id,binding_id,configuration_revision,state,reserved_microusd,candidates,tenant_id,expires_at) VALUES($1,$2,$3,'dispatched',$4,$5,$6,clock_timestamp()+interval '1 second')")
            .bind(effect).bind(scope.binding_id).bind(settings.revision).bind(reserve as i64).bind(ids.len() as i32).bind(scope.tenant_id).execute(&mut *tx).await?;
        tx.commit().await?;
        // Reacquire original policy/source/config after reservation. A changed
        // grant never gets refreshed automatically and a reservation is not
        // permission to send. Unknown reservations are deliberately retained.
        let mut a = self
            .providers
            .store
            .access(scope, fence, "recall", false)
            .await?;
        Self::current(&mut a, settings).await?;
        for c in &candidates {
            let (r, _) = source::hydrate(&mut a, &c.id, &selection).await?;
            if r.revision != c.revision {
                return Err(Error::Conflict);
            }
        }
        a.commit().await?;
        Ok(Admitted {
            body,
            key,
            candidates,
            effect,
            token_bound,
            remaining_calls: settings.config.call_limit - calls as u64,
            remaining_spend: settings.config.spend_limit_microusd - spend as u64,
        })
    }
}
