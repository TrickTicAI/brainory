use super::super::credentials::Material;
use super::*;
use crate::memory::ports::Permit;
use crate::memory::retrieval::timing::{self, Detail};
use sqlx::{Postgres, Transaction};
/// Setup probes of generation models: process start plus one bounded call.
pub(super) const SETUP_GENERATION_TIMEOUT_MS: u32 = 120_000;
/// The chooser has an outer absolute deadline in retrieval. Most interactive
/// calls still have a four-second provider cap. A smaller owner policy wins in both.
fn interactive_timeout_ms(
    policy_ms: u32,
    surface: Surface,
    purpose: &memory_protocol::memory::jobs::Purpose,
    input: &Value,
) -> u32 {
    use crate::memory::retrieval::chooser;
    use memory_protocol::memory::jobs::Purpose;
    let cap = if *purpose == Purpose::Recall
        && surface == Surface::Distill
        && input["mode"] == "task_start_choice"
    {
        chooser::call_cutoff_ms(chooser::EXTRA_MS) as u32
    } else if matches!(purpose, Purpose::Recall | Purpose::Replay)
        && matches!(
            surface,
            Surface::Embedding | Surface::Rerank | Surface::LearnedRerank
        )
    {
        crate::memory::retrieval::STAGE_MS as u32
    } else {
        4000
    };
    policy_ms.min(cap)
}

pub(super) struct Admission {
    pub guard: Transaction<'static, Postgres>,
    pub model: Model,
    pub producer: Value,
    pub routing: Value,
    pub material: Option<Material>,
    pub limits: Limits,
    pub cached: Option<Value>,
    pub account_revision: i64,
    pub snapshots: crate::memory::providers::generation::policy::Snapshots,
}
pub(super) fn mac(secret: Uuid, value: &Value) -> Result<String> {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|_| Error::Invalid)?;
    mac.update(&serde_json::to_vec(value)?);
    Ok(mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}
impl Providers {
    #[allow(clippy::too_many_arguments)] // The admitted scope, assignment and call purpose travel together.
    pub(super) async fn reserve(
        &self,
        p: &Permit<'_>,
        s: Surface,
        revision: i64,
        draft: bool,
        worker: bool,
        input: &Value,
        supplied: bool,
    ) -> Result<Admission> {
        let scope = &p.reference.scope;
        let mut sensitivities = Vec::new();
        if matches!(
            p.reference.purpose,
            memory_protocol::memory::jobs::Purpose::Recall
                | memory_protocol::memory::jobs::Purpose::Replay
        ) {
            // A query is not classified by the candidate documents. Conservatively
            // require approval for every sensitivity accessible to this caller.
            sensitivities.extend(scope.sensitivities.clone());
        } else if p.reference.sources.is_empty() {
            sensitivities.push("normal".to_owned());
        }
        let mut item_ids = Vec::new();
        let mut revisions = Vec::new();
        for source in &p.reference.sources {
            if source.family == "items" {
                item_ids.push(source.id.as_str());
                revisions.push(source.revision);
            } else {
                // External families remain conservative until their source port
                // supplies a qualified sensitivity classification.
                sensitivities.extend(scope.sensitivities.clone());
            }
        }
        if !item_ids.is_empty() {
            // Keep one row per requested version, including a NULL for a missing
            // or erased item. A partial match must never authorize a dispatch.
            let rows: Vec<Option<String>> = sqlx::query_scalar(
                "SELECT v.sensitivity
                 FROM unnest($3::text[], $4::bigint[]) AS requested(id, revision)
                 LEFT JOIN memory_item_versions v ON v.tenant_id=$1 AND v.binding_id=$2
                   AND v.id=requested.id AND v.revision=requested.revision
                   AND v.payload IS NOT NULL",
            )
            .bind(scope.tenant_id)
            .bind(scope.binding_id)
            .bind(item_ids)
            .bind(revisions)
            .fetch_all(&self.pool)
            .await?;
            for sensitivity in rows {
                sensitivities.push(sensitivity.ok_or(Error::Denied)?);
            }
        }
        let mut guard = timing::measure(Detail::Pool, self.pool.begin()).await?;
        // Same lock order for every process and project. This lock covers only
        // admission, not network time; provider policy uses compatible shares.
        // EX-187: a lookup's admission takes its own lock. Behind the shared
        // one it waited for the worker's background admissions: after a start
        // the worker's catch-up burst held lookups for up to 2.5 s, which left
        // the embedding no time (20 November 2026, live, first lookups).
        let interactive = interactive(&p.reference.purpose);
        // EX-298: every caller also takes the reservation lock below, only
        // around the count and the reservation and after its share locks. No
        // settings change takes that lock.
        if !interactive {
            serialize(&mut guard, admission_lock(scope.tenant_id, false)).await?;
        }
        let mut policies = Vec::new();
        let mut snapshots = Vec::new();
        let secondary = self.usefulness_bindings(&mut *guard, p).await?;
        let mut policy_ids = vec![scope.tenant_id, scope.binding_id];
        policy_ids.extend(secondary.iter().copied());
        for (id, r, v) in policy::shared(&mut guard, scope.tenant_id, &policy_ids).await? {
            let policy: Policy = serde_json::from_value(v.clone())?;
            snapshots.push((id, r, v));
            policy::validate(&policy)?;
            policies.push(policy);
        }
        let assignment = self
            .assignment_at(&mut guard, scope.binding_id, s, revision, draft)
            .await?;
        self.validate_assignment(s, &assignment)?;
        let Assignment::Model { selection: model } = assignment else {
            return Err(Error::Unavailable);
        };
        if policies
            .iter()
            .any(|v| !policy::allows(v, &model, &sensitivities))
        {
            return Err(Error::Denied);
        }
        let model = *model;
        // Dynamic worker ports do not know placement until this assignment is
        // resolved. Preserve the pre-reservation cloud egress gate. A lookup
        // has no such port; its check under the reservation lock is the same.
        if !interactive {
            self.current_in(&mut guard, p, worker, model.placement == Placement::Cloud)
                .await?;
        }
        let mut producer =
            if !draft && p.reference.purpose == memory_protocol::memory::jobs::Purpose::Learning {
                self.independent_assignment(&mut guard, scope.binding_id, s, &model)
                    .await?
            } else {
                Value::Null
            };
        for binding in &secondary {
            self.independent_assignment(&mut guard, *binding, s, &model)
                .await?;
        }
        if s == Surface::LearnedRerank && !draft {
            self.learned_live(&mut guard, scope.binding_id, &model)
                .await?;
            self.learned_scope(&mut guard, p.reference).await?;
        }
        let (model, routing) = if worker
            && p.reference.purpose == memory_protocol::memory::jobs::Purpose::Learning
            && model.capability == Capability::StructuredGeneration
            && s != Surface::QueryExpansion
        {
            self.background_selection(&mut guard, scope, s, &model)
                .await?
        } else {
            (model, Value::Null)
        };
        self.validate_assignment(
            s,
            &Assignment::Model {
                selection: Box::new(model.clone()),
            },
        )?;
        if policies
            .iter()
            .any(|v| !policy::allows(v, &model, &sensitivities))
        {
            return Err(Error::Denied);
        }
        if worker && p.reference.purpose == memory_protocol::memory::jobs::Purpose::Learning {
            producer = self
                .independent_assignment(&mut guard, scope.binding_id, s, &model)
                .await?;
            for binding in &secondary {
                self.independent_assignment(&mut guard, *binding, s, &model)
                    .await?;
            }
        }
        let adapter = self
            .adapters
            .get(&model.provider)
            .ok_or(Error::Unavailable)?;
        // A call needs no known price and reserves no money (ADR 0005). The
        // spending limit is the one its owner sets on the key at the provider.
        if !adapter.sends(&model, input) {
            return Err(Error::Denied);
        }
        let attempts = policies
            .iter()
            .map(|p| p.limits.max_attempts)
            .min()
            .unwrap();
        let attempts = if p.reference.purpose == memory_protocol::memory::jobs::Purpose::Recall {
            attempts.min(2)
        } else {
            attempts
        };
        let mut timeout = policies.iter().map(|p| p.limits.timeout_ms).min().unwrap();
        if model.capability == Capability::StructuredGeneration
            && s != Surface::QueryExpansion
            && p.reference.purpose == memory_protocol::memory::jobs::Purpose::Learning
        {
            let mode = crate::memory::providers::generation::request(input)?.mode;
            if mode.surface() != s
                || !adapter.generation_modes(&model).contains(&mode)
                || timeout < mode.timeout_floor_ms()
            {
                return Err(Error::Denied);
            }
        } else if model.capability == Capability::StructuredGeneration
            && s != Surface::QueryExpansion
            && p.reference.purpose == memory_protocol::memory::jobs::Purpose::Setup
        {
            // A subscription probe starts the CLI process, which alone exceeds
            // the four-second setup bound; keep the learning-call deadline.
            timeout = timeout.min(SETUP_GENERATION_TIMEOUT_MS);
        } else {
            timeout = interactive_timeout_ms(timeout, s, &p.reference.purpose, input);
        }
        // Every project resolves the one account key for this provider. A
        // replacement's live test supplies its candidate key instead.
        let material = match adapter.credential(&model) {
            Some(provider) if !supplied => Some(
                self.account_material(&mut guard, scope.tenant_id, provider)
                    .await?,
            ),
            _ => None,
        };
        let (secret, account_revision): (Uuid, i64) = sqlx::query_as(
            "SELECT idempotency_secret,coalesce((SELECT revision FROM memory_provider_account_credentials WHERE tenant_id=$2 AND provider=$3 AND NOT revoked),0) FROM memory_item_store_state WHERE binding_id=$1",
        )
        .bind(scope.binding_id)
        .bind(scope.tenant_id)
        .bind(adapter.credential(&model).unwrap_or(&model.provider))
        .fetch_one(&mut *guard)
        .await?;
        let fingerprint = mac(
            secret,
            &json!({"surface":s,"revision":revision,"draft":draft,"reference":p.reference,"input":input}),
        )?;
        // Lookups, background calls and the JEV selector share the hourly
        // limits, so one lock covers every count together with its reservation.
        serialize(&mut guard, admission_lock(scope.tenant_id, true)).await?;
        // Until this transaction ends, nothing may wait for another connection:
        // the pool can be full of callers that wait for this lock. Each way out
        // checks the caller's authority last, for the model chosen above. The
        // wait and the counts can outlast it, and a caller without authority
        // must not use up a request of the hour.
        let old=sqlx::query("SELECT request_mac,state,response,assignment,observed_model,observed_revision,binding_id,actor_id,created_at>clock_timestamp()-interval '15 minutes' AS fresh FROM memory_provider_usage WHERE id=$1").bind(p.effect_id).fetch_optional(&mut *guard).await?;
        if let Some(row) = old {
            if row.try_get::<Uuid, _>("binding_id")? != scope.binding_id
                || row.try_get::<Uuid, _>("actor_id")? != scope.actor_id
                || row.try_get::<Option<String>, _>("request_mac")?.as_deref() != Some(&fingerprint)
            {
                return Err(Error::Conflict);
            }
            if row.try_get::<String, _>("state")? != "succeeded"
                || !row.try_get::<bool, _>("fresh")?
            {
                return Err(Error::Unknown);
            }
            let mut cached: Value = row
                .try_get::<Option<Value>, _>("response")?
                .ok_or(Error::Unknown)?;
            if model.capability == Capability::StructuredGeneration
                && s != Surface::QueryExpansion
                && cached.get("model").is_none()
            {
                // Pre-EX-41 cached replies have no envelope identity. Recover
                // it from the persisted admitted call, never today's profile.
                let historical: Model = serde_json::from_value(row.try_get("assignment")?)?;
                if row
                    .try_get::<Option<String>, _>("observed_model")?
                    .as_deref()
                    != Some(historical.model.as_str())
                    || row
                        .try_get::<Option<String>, _>("observed_revision")?
                        .as_deref()
                        != Some(historical.model_revision.as_str())
                {
                    return Err(Error::Response);
                }
                cached["model"] = super::super::generation::identity(&historical);
            }
            self.current_in(&mut guard, p, worker, model.placement == Placement::Cloud)
                .await?;
            return Ok(Admission {
                guard,
                model,
                producer,
                routing,
                material,
                limits: policies[0].limits.clone(),
                cached: Some(cached),
                account_revision,
                snapshots,
            });
        }
        // Retained item lineage attributes cross-binding calls even after the
        // queue retries with another job ID or the item is erased.
        let limits: Vec<_> = policies
            .iter()
            .zip(&policy_ids)
            .map(|(policy, id)| {
                // Leave one slot for interactive recall under both account and
                // project limits. Never raise the configured ceiling; a one-slot
                // installation must still be able to run background work.
                let concurrency = if worker
                    && p.reference.purpose == memory_protocol::memory::jobs::Purpose::Learning
                    && policy.limits.concurrency > 1
                {
                    policy.limits.concurrency - 1
                } else {
                    policy.limits.concurrency
                };
                (*id, policy.limits.requests_per_hour, concurrency)
            })
            .collect();
        if let Some(refusal) = refusal(
            &mut guard,
            scope.tenant_id,
            &limits,
            attempts.into(),
            interactive,
        )
        .await?
        {
            // Persist the refusal before returning. It is not a dispatched
            // call, reserves no budget and must not poison effect retries.
            let reason = if refusal == Error::Quota {
                "hourly"
            } else {
                "concurrency"
            };
            sqlx::query("INSERT INTO memory_provider_limit_refusals(tenant_id,binding_id,day,surface,reason,refusals) VALUES($1,$2,(clock_timestamp() AT TIME ZONE 'UTC')::date,$3,$4,1) ON CONFLICT(tenant_id,binding_id,day,surface,reason) DO UPDATE SET refusals=memory_provider_limit_refusals.refusals+1")
                .bind(scope.tenant_id).bind(scope.binding_id).bind(s.key()).bind(reason)
                .execute(&mut *guard).await?;
            self.current_in(&mut guard, p, worker, model.placement == Placement::Cloud)
                .await?;
            guard.commit().await?;
            return Err(refusal);
        }
        // Elect a recovery probe only after all local capacity checks passed.
        // Otherwise a committed local refusal can strand a probe with no call.
        if worker && s == Surface::UsefulnessJudge {
            let limited: bool = sqlx::query_scalar("SELECT memory_usefulness_limited($1,$2)")
                .bind(scope.tenant_id)
                .bind(i32::from(attempts))
                .fetch_one(&mut *guard)
                .await?;
            if limited {
                return Err(Error::Busy);
            }
        }
        if worker && p.reference.purpose == memory_protocol::memory::jobs::Purpose::Learning {
            let account = adapter.credential(&model);
            let account_adapters: Vec<String> = self
                .adapters
                .iter()
                .filter(|(name, a)| {
                    if account.is_some() {
                        a.credential(&model) == account
                    } else {
                        *name == &model.provider
                    }
                })
                .map(|(name, _)| name.clone())
                .collect();
            Self::background_admit(
                &mut guard,
                scope.tenant_id,
                adapter.credential(&model).unwrap_or(&model.provider),
                account_revision,
                p.effect_id,
                &account_adapters,
            )
            .await?;
        }
        let lineages = p
            .reference
            .sources
            .iter()
            .map(|s| s.lineage)
            .collect::<Vec<_>>();
        let incarnations = p
            .reference
            .sources
            .iter()
            .map(|s| s.incarnation)
            .collect::<Vec<_>>();
        let mode = if model.capability == Capability::StructuredGeneration
            && s != Surface::QueryExpansion
        {
            Some(serde_json::to_value(
                crate::memory::providers::generation::request(input)?.mode,
            )?)
        } else {
            None
        };
        let retention = adapter
            .generation_retention(&model)
            .map(serde_json::to_value)
            .transpose()?;
        sqlx::query("INSERT INTO memory_provider_usage(id,tenant_id,binding_id,actor_id,surface,assignment_revision,assignment,state,purpose,requests_reserved,reserved_microusd,lineages,incarnations,request_mac,expires_at,generation_mode,job_id,external_retention,routing) VALUES($1,$2,$3,$4,$5,$6,$7,'reserved',$8,$9,0,$10,$11,$12,clock_timestamp()+($13::bigint*interval '1 millisecond'),$14,(SELECT job_id FROM memory_job_effects WHERE effect_id=$1),$15,$16)")
            .bind(p.effect_id).bind(scope.tenant_id).bind(scope.binding_id).bind(scope.actor_id).bind(s.key()).bind(revision).bind(serde_json::to_value(&model)?).bind(serde_json::to_value(&p.reference.purpose)?.as_str().ok_or(Error::Invalid)?).bind(i32::from(attempts)).bind(lineages).bind(incarnations).bind(fingerprint).bind(i64::from(timeout)+100).bind(mode.as_ref().and_then(Value::as_str)).bind(retention.as_ref().and_then(Value::as_str)).bind(&routing).execute(&mut *guard).await?;
        self.current_in(&mut guard, p, worker, model.placement == Placement::Cloud)
            .await?;
        guard.commit().await?;
        // Durable intent precedes external effects. Recheck all mutable provider
        // configuration with shared locks for the bounded dispatch interval.
        let mut guard = timing::measure(Detail::Pool, self.pool.begin()).await?;
        let now = policy::shared(&mut guard, scope.tenant_id, &policy_ids).await?;
        for ((_, _, now), policy) in now.into_iter().zip(&policies) {
            if now != serde_json::to_value(policy)? {
                return Err(Error::Conflict);
            }
        }
        let live = self
            .assignment_at(&mut guard, scope.binding_id, s, revision, draft)
            .await?;
        if worker && p.reference.purpose == memory_protocol::memory::jobs::Purpose::Learning {
            self.generation_selection_current(&mut guard, scope, s, &live, &model)
                .await?;
        } else if live
            != (Assignment::Model {
                selection: Box::new(model.clone()),
            })
        {
            return Err(Error::Conflict);
        }
        if s == Surface::LearnedRerank && !draft {
            self.learned_live(&mut guard, scope.binding_id, &model)
                .await?;
            self.learned_scope(&mut guard, p.reference).await?;
        }
        if !supplied
            && !self
                .account_live(&mut guard, scope.tenant_id, &model)
                .await?
        {
            return Err(Error::NotFound);
        }
        let mut limits = policies[0].limits.clone();
        limits.max_attempts = attempts;
        limits.timeout_ms = timeout;
        Ok(Admission {
            guard,
            model,
            producer,
            routing,
            material,
            limits,
            cached: None,
            account_revision,
            snapshots,
        })
    }
}
/// Whether `requests` more fit every limit, for the callers of the registry and
/// for the JEV selector alike: scope, requests per hour and calls at once, with
/// the account first. Call it under the reservation lock with limits whose
/// policies are locked. A project's calls are among its account's calls: while
/// the account's count fits a project limit, the project's does too, and its
/// search through item lineages is not needed (EX-298).
pub(in crate::memory::providers) async fn refusal(
    tx: &mut Transaction<'static, Postgres>,
    tenant: Uuid,
    limits: &[(Uuid, u32, u16)],
    requests: i64,
    interactive: bool,
) -> Result<Option<Error>> {
    let account = usage(tx, tenant, None, interactive).await?;
    for &(scope, hourly, concurrency) in limits {
        let over = |(used, inflight): (i64, i64)| {
            if used.saturating_add(requests) > hourly.into() {
                Some(Error::Quota)
            } else if inflight >= concurrency.into() {
                Some(Error::Busy)
            } else {
                None
            }
        };
        let mut refused = over(account);
        if refused.is_some() && scope != tenant {
            refused = over(usage(tx, tenant, Some(scope), interactive).await?);
        }
        if refused.is_some() {
            return Ok(refused);
        }
    }
    Ok(None)
}
/// Requests reserved this hour and calls in flight, for the account or for one
/// of its projects. Retained item lineage attributes cross-binding calls.
/// EX-187: a lookup counts only the lookups in flight against the limit.
/// Background calls (a Writer or Judge call runs 4 to 6 s) still count every
/// call and leave a lookup its slot. One cutoff per statement, after the
/// admission lock: a volatile clock forces a scan of all historical receipts.
async fn usage(
    tx: &mut Transaction<'static, Postgres>,
    tenant: Uuid,
    project: Option<Uuid>,
    interactive: bool,
) -> Result<(i64, i64)> {
    let (requests, inflight): (i64, i64) = sqlx::query_as("SELECT coalesce(sum(requests_reserved) FILTER(WHERE created_at>=date_trunc('hour',statement_timestamp())),0)::bigint,count(*) FILTER(WHERE state IN ('reserved','dispatched') AND expires_at>statement_timestamp() AND (NOT $3 OR purpose IN ('recall','replay'))) FROM memory_provider_usage WHERE tenant_id=$1 AND ($2::uuid IS NULL OR binding_id=$2 OR EXISTS(SELECT 1 FROM memory_item_versions v WHERE v.tenant_id=memory_provider_usage.tenant_id AND v.binding_id=$2 AND v.lineage_id=ANY(memory_provider_usage.lineages))) AND (created_at>=date_trunc('hour',statement_timestamp()) OR (state IN ('reserved','dispatched') AND expires_at>statement_timestamp()))")
        .bind(tenant).bind(project).bind(interactive).fetch_one(&mut **tx).await?;
    let (jev_requests, jev_active) = super::super::jev::policy::counts(tx, tenant, project).await?;
    Ok((
        requests.saturating_add(jev_requests),
        inflight.saturating_add(jev_active),
    ))
}
/// Takes one lock text of `admission_lock` until the transaction ends.
pub(in crate::memory::providers) async fn serialize(
    tx: &mut Transaction<'static, Postgres>,
    lock: String,
) -> Result<()> {
    timing::measure(
        Detail::ProviderSerialization,
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,24024))")
            .bind(lock)
            .execute(&mut **tx),
    )
    .await?;
    Ok(())
}
/// EX-187: lookups (recall and replay) are admitted apart from background,
/// setup and management calls; see `reserve`.
pub(in crate::memory) fn interactive(purpose: &memory_protocol::memory::jobs::Purpose) -> bool {
    matches!(
        purpose,
        memory_protocol::memory::jobs::Purpose::Recall
            | memory_protocol::memory::jobs::Purpose::Replay
    )
}
/// The advisory-lock texts of one tenant's admissions. Background keeps the
/// original key for its whole admission, so settings changes that take it still
/// serialize with it; lookups read policies with share locks. `reservation` is
/// the short lock around counting and reserving that every caller takes last
/// (EX-298). Its text is the lookup lock of earlier releases.
pub(in crate::memory) fn admission_lock(tenant: Uuid, reservation: bool) -> String {
    if reservation {
        format!("{tenant}:lookups")
    } else {
        tenant.to_string()
    }
}

#[cfg(test)]
mod chooser_tests {
    use super::*;
    use memory_protocol::memory::jobs::Purpose;

    #[test]
    fn chooser_uses_the_task_start_window_subject_to_owner_policy() {
        let input = json!({"mode":"task_start_choice"});
        let timeout =
            |policy, surface, purpose| interactive_timeout_ms(policy, surface, &purpose, &input);
        assert_eq!(timeout(20000, Surface::Distill, Purpose::Recall), 20000);
        assert_eq!(timeout(3500, Surface::Distill, Purpose::Recall), 3500);
        assert_eq!(timeout(20000, Surface::Embedding, Purpose::Recall), 16000);
        assert_eq!(timeout(20000, Surface::Distill, Purpose::Setup), 4000);
        assert_eq!(timeout(20000, Surface::Embedding, Purpose::Setup), 4000);
        assert_eq!(timeout(200, Surface::Embedding, Purpose::Setup), 200);
        assert_eq!(
            interactive_timeout_ms(
                20000,
                Surface::Distill,
                &Purpose::Recall,
                &json!({"mode":"bounded_recall"})
            ),
            4000
        );
    }
}
