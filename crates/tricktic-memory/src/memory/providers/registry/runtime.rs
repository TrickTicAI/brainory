use super::*;
use crate::memory::retrieval::timing::{self, Stage};
use crate::memory::{
    jobs::registry::Failure as WorkerFailure,
    ports::{Model as ModelPort, Permit},
};
use memory_protocol::memory::jobs::{Purpose, Reference};
use std::time::Duration;
use tokio::time::Instant;

// Only for local Busy, before an effect has been reserved. Keep the first
// 50 ms probe. On embedding, trade a full admission transaction for room
// for a typical in-flight call to finish. Keep a short last probe instead
// when the longer wait would cut into the time for an answer.
pub(in crate::memory::providers) fn capacity_pause(
    surface: Surface,
    retry: usize,
    deadline: Option<Instant>,
) -> Option<Duration> {
    let ms = match (surface, retry) {
        (Surface::Embedding, 0) => 50,
        (Surface::Embedding, 1) => 100,
        (Surface::Embedding, 2) => {
            if deadline.is_some_and(|end| end < Instant::now() + Duration::from_millis(350 + 1200))
            {
                50
            } else {
                350
            }
        }
        (Surface::Rerank, 0) => 50,
        (Surface::Rerank, 1) => 150,
        (Surface::LearnedRerank, 0..=3) => 50,
        _ => return None,
    };
    Some(Duration::from_millis(ms))
}

/// EX-228: how long storage errors may last before an in-flight call ends.
pub(crate) const STORAGE_GRACE: Duration = Duration::from_secs(10);

pub struct BoundModel {
    pub(in crate::memory::providers::registry) providers: Providers,
    pub(in crate::memory::providers::registry) surface: Surface,
    pub(in crate::memory::providers::registry) revision: i64,
    pub(in crate::memory::providers::registry) cloud: bool,
}
impl Providers {
    /// Expiring a dispatch reservation exhausts its time budget. A revoked or
    /// terminal reservation is cancellation, even when its deadline also passed.
    async fn reservation_current(&self, effect: Uuid) -> Result<()> {
        let reservation: Option<(String, bool)> = sqlx::query_as(
            "SELECT state,expires_at<=clock_timestamp() FROM memory_provider_usage WHERE id=$1",
        )
        .bind(effect)
        .fetch_optional(&self.pool)
        .await?;
        match reservation {
            Some((state, expired)) if matches!(state.as_str(), "reserved" | "dispatched") => {
                if expired {
                    Err(Error::Timeout)
                } else {
                    Ok(())
                }
            }
            _ => Err(Error::Cancelled),
        }
    }
    /// Wait for a lookup call of this account to end, or until `until`.
    pub(in crate::memory) async fn slot_freed(&self, tenant: Uuid, until: Instant) {
        timing::measure(
            timing::Detail::ProviderCapacity,
            self.slots.freed(tenant, until),
        )
        .await;
    }
    /// Settle a lookup call that failed or was dropped, in case the call did
    /// not do that itself. Unknown cost stays unknown. Only a row that this
    /// ends frees a slot: a refused call has none, and an ended one has already
    /// woken a waiting lookup.
    pub(in crate::memory::providers) async fn settle_failed(
        &self,
        tenant: Uuid,
        effect: Uuid,
        failure: Option<Value>,
    ) -> Result<()> {
        let ended = sqlx::query("UPDATE memory_provider_usage SET state='failed',failure=coalesce(failure,$2),finished_at=clock_timestamp() WHERE id=$1 AND state IN ('reserved','dispatched')")
            .bind(effect).bind(failure).execute(&self.pool).await?;
        if ended.rows_affected() > 0 {
            self.slot_released(tenant);
        }
        Ok(())
    }
    /// After the usage row of a lookup call is settled, in any way.
    pub(in crate::memory::providers) fn slot_released(&self, tenant: Uuid) {
        self.slots.release(tenant);
    }
    /// Resolve an exact assignment for a worker. Stale handles fail closed.
    pub async fn bind_model(
        &self,
        scope: &Scope,
        fence: &Fence,
        surface: Surface,
    ) -> Result<Arc<dyn ModelPort>> {
        let mut a = self.management(scope, fence, false).await?;
        if surface == Surface::Embedding {
            let read: Option<Uuid> = sqlx::query_scalar(
                "SELECT space_id FROM memory_embedding_reads WHERE binding_id=$1",
            )
            .bind(scope.binding_id)
            .fetch_optional(&mut *a.tx)
            .await?
            .flatten();
            if let Some(id) = read {
                let (revision, m) = self.embedding_selection(&mut a, Some(id)).await?;
                a.commit().await?;
                return Ok(Arc::new(BoundModel {
                    providers: self.clone(),
                    surface,
                    revision,
                    cloud: m.placement == Placement::Cloud,
                }));
            }
        }
        let (revision,active):(i64,Value)=sqlx::query_as("SELECT active_revision,active FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2").bind(scope.binding_id).bind(surface.key()).fetch_optional(&mut *a.tx).await?.ok_or(Error::Unavailable)?;
        let Assignment::Model { selection: m } = serde_json::from_value(active)? else {
            return Err(Error::Unavailable);
        };
        a.commit().await?;
        Ok(Arc::new(BoundModel {
            providers: self.clone(),
            surface,
            revision,
            cloud: m.placement == Placement::Cloud,
        }))
    }
    /// The source port has already validated these receipt identities. These
    /// bindings add restrictions; they never replace the job's project authority.
    pub(super) async fn usefulness_bindings(
        &self,
        db: impl sqlx::PgExecutor<'_>,
        p: &Permit<'_>,
    ) -> Result<Vec<Uuid>> {
        let ids = p
            .reference
            .sources
            .iter()
            .filter(|s| s.family == crate::memory::feedback::global::FAMILY)
            .map(|s| s.id.parse::<Uuid>().map_err(|_| Error::Invalid))
            .collect::<Result<Vec<_>>>()?;
        if ids.is_empty() {
            return Ok(vec![]);
        }
        Ok(sqlx::query_scalar("SELECT DISTINCT r.binding_id FROM memory_retrieval_receipts r JOIN memory_facade_bindings b ON b.id=r.binding_id WHERE r.id=ANY($1) AND b.account_id=$2 AND b.scope_type='global_user' AND r.actor_id=$3 ORDER BY r.binding_id")
            .bind(ids).bind(p.reference.scope.tenant_id).bind(p.reference.scope.actor_id).fetch_all(db).await?)
    }
    pub(super) async fn current(&self, p: &Permit<'_>, worker: bool, cloud: bool) -> Result<()> {
        self.current_in(&mut *self.pool.acquire().await?, p, worker, cloud)
            .await
    }
    /// The same check on a connection the caller already has. A caller that
    /// holds an admission lock must not wait for a second connection.
    pub(super) async fn current_in(
        &self,
        db: &mut sqlx::PgConnection,
        p: &Permit<'_>,
        worker: bool,
        cloud: bool,
    ) -> Result<()> {
        if !self.enabled || !p.internal {
            return Err(Error::Denied);
        }
        if !worker && matches!(p.reference.purpose, Purpose::Recall | Purpose::Replay) {
            return self.rerank_current_in(db, p.reference).await;
        }
        let scope = &p.reference.scope;
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_facade_grants g JOIN memory_item_store_state s ON s.binding_id=g.binding_id JOIN memory_facade_bindings b ON b.id=s.binding_id JOIN memory_facade_accounts a ON a.id=b.account_id JOIN memory_facade_authorities v ON v.id=a.authority_id WHERE g.binding_id=$1 AND g.actor_id=$2 AND g.revision=$3 AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() AND security_authority_current(g.security_generation) AND s.fixture_only=$8 AND s.restore_ready AND s.policy_epochs=$4 AND s.permission_revision=$5 AND s.deletion_watermark=$6 AND b.account_id=$7 AND b.revoked_at IS NULL AND a.revoked_at IS NULL AND v.revoked_at IS NULL)")
            .bind(scope.binding_id).bind(scope.actor_id).bind(scope.grant_revision).bind(&p.reference.fence.policy_epochs).bind(p.reference.fence.permission_revision).bind(p.reference.fence.deletion_watermark).bind(scope.tenant_id).bind(self.context.fixture()).fetch_one(&mut *db).await?;
        if !valid {
            return Err(Error::Cancelled);
        }
        if worker {
            if p.reference.purpose == Purpose::Learning
                && (p.reference.fence.mode != memory_protocol::memory::Mode::Learn
                    || p.reference.fence.paused)
            {
                return Err(Error::Cancelled);
            }
            // Match the complete authenticated reference, not just caller IDs.
            // Context holds short-call locks; long calls re-admit before commit.
            let reference:Option<Value>=sqlx::query_scalar("SELECT j.reference FROM memory_jobs j JOIN memory_job_effects e ON e.job_id=j.id JOIN memory_job_egress g ON g.binding_id=j.binding_id WHERE e.effect_id=$1 AND j.binding_id=$2 AND j.actor_id=$3 AND j.state='running' AND j.lease_until>clock_timestamp() AND (e.state='dispatching' OR (e.state='acknowledged' AND EXISTS(SELECT 1 FROM memory_provider_usage u WHERE u.id=e.effect_id AND u.state='succeeded'))) AND g.model_allowed AND (NOT $4 OR g.cloud_allowed) AND g.revision=$5")
                .bind(p.effect_id).bind(scope.binding_id).bind(scope.actor_id).bind(cloud).bind(p.reference.egress_revision).fetch_optional(&mut *db).await?.flatten();
            if reference.as_ref() != Some(&serde_json::to_value(p.reference)?) {
                return Err(Error::Cancelled);
            }
            // WorkerGeneration resolves cloud placement at dispatch, so the
            // secondary source's static Model::cloud value is insufficient.
            for binding in self.usefulness_bindings(&mut *db, p).await? {
                let allowed: bool = sqlx::query_scalar("SELECT model_allowed AND (NOT $2 OR cloud_allowed) FROM memory_job_egress WHERE binding_id=$1")
                    .bind(binding).bind(cloud).fetch_optional(&mut *db).await?.unwrap_or(false);
                if !allowed {
                    return Err(Error::Cancelled);
                }
            }
        } else if p.reference.purpose != Purpose::Setup
            || !p.reference.sources.is_empty()
            || scope.actor_kind != memory_protocol::memory::ActorKind::Owner
        {
            return Err(Error::Denied);
        }
        Ok(())
    }
    pub(in crate::memory::providers) async fn invoke(
        &self,
        p: &Permit<'_>,
        s: Surface,
        revision: i64,
        draft: bool,
        worker: bool,
        input: &Value,
    ) -> Result<Value> {
        self.invoke_with(p, s, revision, draft, worker, input, None, None)
            .await
    }
    /// `key` is a candidate account key under test; otherwise admission opens
    /// the account's current key.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn invoke_with(
        &self,
        p: &Permit<'_>,
        s: Surface,
        revision: i64,
        draft: bool,
        worker: bool,
        input: &Value,
        key: Option<&super::super::credentials::Material>,
        dispatch_deadline: Option<Instant>,
    ) -> Result<Value> {
        let stages = match s {
            Surface::Embedding => Some((
                Stage::EmbeddingAdmission,
                Stage::EmbeddingDispatch,
                Stage::EmbeddingReceipt,
            )),
            Surface::Rerank | Surface::LearnedRerank => Some((
                Stage::RerankProviderAdmission,
                Stage::RerankDispatch,
                Stage::RerankReceipt,
            )),
            _ => None,
        };
        if let Some(stages) = stages {
            timing::mark(stages.0);
        }
        let limit = if capability(s) == Capability::StructuredGeneration {
            crate::memory::providers::generation::input_limit(input)
        } else {
            32768
        };
        if serde_json::to_vec(input)?.len() > limit {
            return Err(Error::Invalid);
        }
        adapters::validate_request(s, input)?;
        let generation =
            capability(s) == Capability::StructuredGeneration && s != Surface::QueryExpansion;
        self.listings(generation).await;
        if generation {
            let r = crate::memory::providers::generation::request(input)?;
            if (p.reference.purpose == Purpose::Recall) != r.mode.recall_time()
                && p.reference.purpose != Purpose::Setup
            {
                return Err(Error::Denied);
            }
            if r.mode.surface() != s {
                return Err(Error::Invalid);
            }
            if worker {
                self.generation_current(p).await?;
            }
        }
        self.current(p, worker, false).await?;
        // Hold only the switch row across the bounded usefulness call. Once an
        // operator's update returns, even an admitted retry can no longer send.
        let _grading_guard = if worker
            && s == Surface::UsefulnessJudge
            && p.reference.purpose == Purpose::Learning
        {
            let mut tx = self.pool.begin().await?;
            if !crate::memory::feedback::admit_automatic_grading(&mut tx).await? {
                return Err(Error::Cancelled);
            }
            Some(tx)
        } else {
            None
        };
        let wait_for_capacity = !worker
            && !draft
            && p.reference.purpose == Purpose::Recall
            && matches!(
                s,
                Surface::Embedding | Surface::Rerank | Surface::LearnedRerank
            );
        let lookup = !worker && super::budget::interactive(&p.reference.purpose);
        let mut retries = 0;
        let mut pause_end: Option<Instant> = None;
        let admitted = loop {
            match self
                .reserve(p, s, revision, draft, worker, input, key.is_some())
                .await
            {
                Err(Error::Busy) if wait_for_capacity => {
                    // EX-298: ask again as soon as a call of this account
                    // ends. Losing that slot to another lookup does not use up
                    // the pause, so no lookup gives up earlier than before.
                    let until = match pause_end {
                        Some(until) if until > Instant::now() => until,
                        _ => {
                            let pause =
                                capacity_pause(s, retries, dispatch_deadline).ok_or(Error::Busy)?;
                            retries += 1;
                            Instant::now() + pause
                        }
                    };
                    pause_end = Some(until);
                    self.slot_freed(p.reference.scope.tenant_id, until).await;
                    self.current(p, worker, false).await?;
                }
                result => break result?,
            }
        };
        let mut guard = Some(admitted.guard);
        let long = generation && worker && p.reference.purpose == Purpose::Learning;
        let cloud = admitted.model.placement == Placement::Cloud;
        if let Some(cached) = admitted.cached {
            // Checked last by `reserve`. This transaction still holds the
            // reservation lock, so it must not wait for another connection.
            guard.take().unwrap().commit().await?;
            return Ok(cached);
        }
        // A lookup's next step is the same check, right before it is sent.
        if !lookup {
            self.current(p, worker, cloud).await?;
        }
        let adapter = self
            .adapters
            .get(&admitted.model.provider)
            .ok_or(Error::Unavailable)?;
        if long {
            guard.take().unwrap().commit().await?;
        }
        let call = async {
            let attempts = if input["mode"] == "bounded_recall" {
                1
            } else if p.reference.purpose == Purpose::Recall {
                admitted.limits.max_attempts.min(2)
            } else {
                admitted.limits.max_attempts
            };
            for attempt in 1..=attempts {
                self.current(p, worker, cloud).await?;
                if long {
                    self.generation_current(p).await?;
                    self.generation_configuration(
                        &p.reference.scope,
                        s,
                        revision,
                        &admitted.model,
                        &admitted.snapshots,
                    )
                    .await?
                    .commit()
                    .await?;
                }
                let updated=sqlx::query("UPDATE memory_provider_usage SET state='dispatched',attempts=$2,dispatched_at=coalesce(dispatched_at,clock_timestamp()) WHERE id=$1 AND state IN ('reserved','dispatched') AND expires_at>clock_timestamp()")
                    .bind(p.effect_id).bind(i32::from(attempt)).execute(&self.pool).await?;
                if updated.rows_affected() != 1 {
                    self.reservation_current(p.effect_id).await?;
                    return Err(Error::Cancelled);
                }
                // Purpose, scope, applicability, policy epochs and source
                // incarnations are carried into every transport attempt.
                if let Some(stages) = stages {
                    timing::mark(stages.1);
                }
                match tape::call(
                    self.tape.as_deref(),
                    adapter.as_ref(),
                    p,
                    s,
                    &admitted.model,
                    key.or(admitted.material.as_ref()),
                    input,
                )
                .await
                {
                    Ok(reply) => return Ok(reply),
                    Err(adapters::Failure::NotSent) if attempt < attempts => {
                        tokio::time::sleep(Duration::from_millis(25 * u64::from(attempt))).await
                    }
                    Err(adapters::Failure::NotSent) => {
                        sqlx::query("UPDATE memory_provider_usage SET failure=$2 WHERE id=$1")
                            .bind(p.effect_id)
                            .bind(json!({"class":"unavailable","subtype":"not_sent"}))
                            .execute(&self.pool)
                            .await?;
                        return Err(Error::Unavailable);
                    }
                    Err(adapters::Failure::Credentials) => return Err(Error::NotFound),
                    Err(adapters::Failure::Quota) => return Err(Error::Quota),
                    Err(adapters::Failure::Unavailable) => return Err(Error::Unavailable),
                    Err(adapters::Failure::Unknown) => return Err(Error::Unknown),
                    Err(adapters::Failure::Reported(report)) => {
                        sqlx::query("UPDATE memory_provider_usage SET failure=$2 WHERE id=$1 AND state='dispatched'")
                            .bind(p.effect_id).bind(serde_json::to_value(report)?).execute(&self.pool).await?;
                        return Err(match report.class {
                            adapters::Class::Timeout => Error::Timeout,
                            adapters::Class::Credentials => Error::NotFound,
                            adapters::Class::Quota => Error::Quota,
                            adapters::Class::Unavailable => Error::Unavailable,
                            adapters::Class::InvalidOutput => Error::Response,
                            adapters::Class::Rejected => Error::Invalid,
                            adapters::Class::Unknown => Error::Unknown,
                        });
                    }
                }
            }
            Err(Error::Unavailable)
        };
        let cancellation = async {
            // EX-228: a storage error answers nothing about revocation. One
            // slow or failed check used to end the in-flight call (recorded
            // as an unavailable provider). A definite refusal still ends it at
            // once; only storage errors lasting STORAGE_GRACE end it.
            let mut failing_since: Option<std::time::Instant> = None;
            loop {
                tokio::time::sleep(Duration::from_millis(25)).await;
                let check = async {
                    timing::measure(timing::Detail::Cancellation, self.current(p, worker, cloud))
                        .await?;
                    if long {
                        self.generation_current(p).await?;
                        self.generation_configuration(
                            &p.reference.scope,
                            s,
                            revision,
                            &admitted.model,
                            &admitted.snapshots,
                        )
                        .await?
                        .commit()
                        .await?;
                    }
                    self.reservation_current(p.effect_id).await
                };
                match check.await {
                    Ok(()) => failing_since = None,
                    Err(Error::Unavailable) => {
                        let since = *failing_since.get_or_insert_with(std::time::Instant::now);
                        if since.elapsed() >= STORAGE_GRACE {
                            return Err(Error::Unavailable);
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        let result = tokio::select! {
            r=tokio::time::timeout(Duration::from_millis(admitted.limits.timeout_ms.into()),call)=>r.unwrap_or(Err(Error::Timeout)),
            r=cancellation=>r,
        };
        if let Some(stages) = stages {
            timing::mark(stages.2);
        }
        let result = async {
                let reply = result?;
                let mut checked = false;
                // Billing evidence survives a malformed or substituted result.
                // Provider-controlled model strings are not diagnostic logs.
                if !matches!(reply.cost,Cost::Observed{microusd}|Cost::Estimated{microusd} if microusd>i64::MAX as u64)
                {
                    let billing = sqlx::query("UPDATE memory_provider_usage SET cost=$2,billed_tokens=$3 WHERE id=$1 AND state='dispatched'")
                        .bind(p.effect_id)
                        .bind(serde_json::to_value(&reply.cost)?)
                        .bind(reply.billed_tokens.as_ref().map(sqlx::types::Json))
                        .execute(&self.pool);
                    if lookup {
                        // Both start after the reply; the evidence is written
                        // whatever the check says (EX-298).
                        let (billed, live) = tokio::join!(billing, self.current(p, worker, cloud));
                        billed?;
                        live?;
                        checked = true;
                    } else {
                        billing.await?;
                    }
                }
                // Repository vectors are returned to the derived library. Its operator-only
                // registry retains an accounting receipt without duplicating vectors in Postgres.
                let reply_limit = if self.repository_batches && s == Surface::Embedding { 512 * 1024 } else { 65536 };
                // Reject model substitution even when a response looks valid.
                if reply.observed_model != admitted.model.model
                    || reply.observed_revision != admitted.model.model_revision
                    || serde_json::to_vec(&reply.value)?.len() > reply_limit
                {
                    return Err(Error::Response);
                } else if generation && reply.value["disposition"] == "refused" {
                    return Err(Error::Refused);
                } else if adapters::validate_reply(s, &admitted.model, input, &reply.value).is_err() {
                    return Err(Error::Response);
                }
                if !checked { self.current(p, worker, cloud).await?; }
                if long { self.generation_current(p).await?; }
                if long {
                    guard = Some(
                        self.generation_configuration(
                            &p.reference.scope,
                            s,
                            revision,
                            &admitted.model,
                            &admitted.snapshots,
                        )
                        .await?,
                    );
                }
                if matches!(reply.cost,Cost::Observed{microusd}|Cost::Estimated{microusd} if microusd>i64::MAX as u64)
                {
                    return Err(Error::Invalid);
                }
                Ok(reply)
        }.await;
        let outcome = match result {
            Ok(mut reply) => {
                if generation {
                    reply.value["model"] = super::super::generation::identity(&admitted.model);
                    reply.value["producer"] = admitted.producer;
                    reply.value["routing"] = admitted.routing;
                }
                let updated=sqlx::query("UPDATE memory_provider_usage SET state='succeeded',cost=$2,response=$3,observed_model=$4,observed_revision=$5,finished_at=clock_timestamp() WHERE id=$1 AND state='dispatched'")
                    .bind(p.effect_id).bind(serde_json::to_value(reply.cost)?).bind((!self.repository_batches).then_some(&reply.value)).bind(&reply.observed_model).bind(&reply.observed_revision).execute(&self.pool).await?;
                if updated.rows_affected() != 1 {
                    return Err(Error::Cancelled);
                }
                let guard = guard.take().unwrap();
                if lookup {
                    // It holds share locks only; see `Access::release`.
                    guard.rollback().await?;
                } else {
                    guard.commit().await?;
                }
                Ok(reply.value)
            }
            Err(e) => {
                // Even auth/timeouts can have uncertain accounting. Never
                // claim zero spend without authoritative provider evidence.
                // An adapter's own report wins; otherwise the error says why.
                sqlx::query("UPDATE memory_provider_usage SET state=$2,failure=coalesce(failure,$3),finished_at=clock_timestamp() WHERE id=$1 AND state IN ('reserved','dispatched')")
                    .bind(p.effect_id).bind(if e==Error::Cancelled{"cancelled"}else{"failed"})
                    .bind(adapters::failure_of(&e, admitted.limits.timeout_ms.into())).execute(&self.pool).await?;
                Err(e)
            }
        };
        if lookup {
            self.slot_released(p.reference.scope.tenant_id);
        }
        if worker && p.reference.purpose == Purpose::Learning {
            self.background_result(
                p.reference.scope.tenant_id,
                adapter
                    .credential(&admitted.model)
                    .unwrap_or(&admitted.model.provider),
                admitted.account_revision,
                p.effect_id,
                &outcome,
            )
            .await?;
        }
        if long && outcome == Err(Error::Unavailable) && self.confirmed_outage(p.effect_id).await? {
            return Err(Error::BackgroundUnavailable);
        }
        outcome
    }
    pub(super) async fn test(
        &self,
        a: &mut Access,
        s: Surface,
        revision: i64,
        effect: Uuid,
    ) -> Result<Value> {
        let assignment:Option<Value>=sqlx::query_scalar("SELECT draft FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2 AND revision=$3").bind(a.scope.binding_id).bind(s.key()).bind(revision).fetch_optional(&mut *a.tx).await?.flatten();
        let assignment: Assignment = serde_json::from_value(assignment.ok_or(Error::Conflict)?)?;
        let verified_context = self.verification_context(a, s).await?;
        let reference = Reference {
            scope: a.scope.clone(),
            fence: a.fence.clone(),
            egress_revision: 0,
            workspace_id: None,
            observation_id: None,
            purpose: Purpose::Setup,
            sources: vec![],
        };
        let provider_test = matches!(assignment, Assignment::Model { .. });
        let mut mode_receipts = Vec::new();
        let result = if let Assignment::Model { selection: m } = &assignment {
            let adapter = self.adapters.get(&m.provider).ok_or(Error::Unavailable)?;
            let modes = if capability(s) == Capability::StructuredGeneration
                && s != Surface::QueryExpansion
            {
                memory_protocol::memory::providers::generation::Mode::ALL
                    .into_iter()
                    .filter(|mode| mode.surface() == s)
                    .collect::<Vec<_>>()
            } else {
                vec![]
            };
            let mut result = Ok(());
            let probes = if s == Surface::QueryExpansion {
                vec![(None, account::expansion_probe())]
            } else if modes.is_empty() {
                vec![(None, adapter.synthetic_probe(m))]
            } else {
                modes
                    .into_iter()
                    .map(|mode| {
                        (
                            Some(mode),
                            crate::memory::providers::generation::synthetic(mode),
                        )
                    })
                    .collect()
            };
            for (index, (mode, probe)) in probes.into_iter().enumerate() {
                if mode.is_some_and(|mode| !adapter.generation_modes(m).contains(&mode)) {
                    result = Err(Error::Unavailable);
                    break;
                }
                let effect = if index == 0 { effect } else { Uuid::new_v4() };
                let attempt = self
                    .invoke(
                        &Permit {
                            reference: &reference,
                            effect_id: effect,
                            internal: true,
                        },
                        s,
                        revision,
                        true,
                        false,
                        &probe,
                    )
                    .await
                    .map(|_| ());
                mode_receipts
                    .push(json!({"mode":mode,"usage_receipt":effect,"verified":attempt.is_ok()}));
                if let Err(e) = attempt {
                    result = Err(e);
                    break;
                }
            }
            result
        } else {
            Ok(())
        };
        let health = match &result {
            Ok(_) => "ready",
            Err(e) => account::health(e),
        };
        let checked_at:time::OffsetDateTime=sqlx::query_scalar("UPDATE memory_provider_assignments SET health=$4,checked_at=clock_timestamp(),verified_context=$5 WHERE binding_id=$1 AND surface=$2 AND revision=$3 RETURNING checked_at").bind(a.scope.binding_id).bind(s.key()).bind(revision).bind(health).bind(verified_context).fetch_one(&mut *a.tx).await?;
        let mut body = json!({"state":health,"checked_at":checked_at.to_string(),"expires_at":(checked_at+time::Duration::minutes(15)).to_string(),"verified":result.is_ok(),"revision":revision,"purpose":"setup","provider_test":if provider_test{"attempted"}else{"skipped"},"usage_receipt":if provider_test{Some(effect)}else{None},"message":match result {Ok(_) if provider_test=>"The draft passed its connection check. Apply it within fifteen minutes.".to_owned(),Ok(_)=>"No provider invocation is required for this assignment.".to_owned(),Err(e)=>e.to_string()},"next_action":if health=="ready"{"Apply the reviewed draft."}else{"Correct the reported setup step, then test again. Active settings are preserved."}});
        body["mode_checks"] = json!(mode_receipts);
        Ok(body)
    }
}
#[async_trait::async_trait]
impl ModelPort for BoundModel {
    fn cloud(&self) -> bool {
        self.cloud
    }
    fn timeout(&self) -> Duration {
        if capability(self.surface) == Capability::StructuredGeneration
            && self.surface != Surface::QueryExpansion
        {
            Duration::from_secs(181)
        } else {
            Duration::from_secs(5)
        }
    }
    async fn call(
        &self,
        p: &Permit<'_>,
        surface: &str,
        input: &Value,
    ) -> std::result::Result<Value, WorkerFailure> {
        if surface != self.surface.key() {
            return Err(WorkerFailure::Permanent);
        }
        self.providers
            .invoke(p, self.surface, self.revision, false, true, input)
            .await
            .map_err(|e| match e {
                Error::Timeout | Error::Unknown
                    if self.surface != Surface::QueryExpansion
                        && capability(self.surface) == Capability::StructuredGeneration =>
                {
                    WorkerFailure::Uncertain
                }
                Error::BackgroundUnavailable => WorkerFailure::ProviderOutage,
                Error::Busy => WorkerFailure::Busy,
                Error::Quota => WorkerFailure::Quota,
                Error::Timeout => WorkerFailure::Timeout,
                Error::Unavailable => WorkerFailure::Unavailable,
                _ => WorkerFailure::Permanent,
            })
    }
}
