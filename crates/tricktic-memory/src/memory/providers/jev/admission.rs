use super::super::{credentials::Material, registry, rerank::source};
use super::*;
use crate::memory::{domain, retrieval::automatic, store::items::recheck_grant};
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
        let policies = super::policy::policies(&mut a.tx, scope, settings).await?;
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
        // The same three locks in the same order as a background call: its
        // queue, the policies, and the reservation lock under which everyone
        // counts and reserves (EX-298). The policies are read again here: the
        // owner can have lowered a limit during the wait, and cannot change it
        // now before this reservation is durable.
        registry::serialize(&mut tx, registry::admission_lock(scope.tenant_id, false)).await?;
        let limits: Vec<_> = super::policy::policies(&mut tx, scope, settings)
            .await?
            .into_iter()
            .zip([scope.tenant_id, scope.binding_id])
            .map(|(p, id)| (id, p.limits.requests_per_hour, p.limits.concurrency))
            .collect();
        registry::serialize(&mut tx, registry::admission_lock(scope.tenant_id, true)).await?;
        if let Some(refusal) =
            registry::refusal(&mut tx, scope.tenant_id, &limits, 1, false).await?
        {
            return Err(refusal);
        }
        // A delivery that used the selector keeps this row share-locked until
        // it commits. Every lookup of the account waits for the lock held
        // here, so never wait for the row: this lookup goes on without the
        // optional selection. The update below then waits for nobody.
        let free: Option<i64> = sqlx::query_scalar("SELECT revision FROM memory_jev_config WHERE binding_id=$1 FOR NO KEY UPDATE SKIP LOCKED")
            .bind(scope.binding_id).fetch_optional(&mut *tx).await?;
        if free.is_none() {
            tx.rollback().await?;
            return Err(Error::Busy);
        }
        let limits:Option<(i64,i64)>=sqlx::query_as("UPDATE memory_jev_config SET calls=calls+1,reserved_microusd=reserved_microusd+$3 WHERE binding_id=$1 AND revision=$2 AND calls<$4 AND reserved_microusd<=$5-$3 RETURNING calls,reserved_microusd")
            .bind(scope.binding_id).bind(settings.revision).bind(reserve as i64)
            .bind(settings.config.call_limit as i64).bind(settings.config.spend_limit_microusd as i64).fetch_optional(&mut *tx).await?;
        let (calls, spend) = limits.ok_or(Error::Quota)?;
        let effect = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_jev_usage(id,binding_id,configuration_revision,state,reserved_microusd,candidates,tenant_id,expires_at) VALUES($1,$2,$3,'dispatched',$4,$5,$6,clock_timestamp()+interval '1 second')")
            .bind(effect).bind(scope.binding_id).bind(settings.revision).bind(reserve as i64).bind(ids.len() as i32).bind(scope.tenant_id).execute(&mut *tx).await?;
        // Last: neither the waits nor the counts may let a caller without
        // authority use up an hourly request.
        recheck_grant(&mut tx, scope).await?;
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
