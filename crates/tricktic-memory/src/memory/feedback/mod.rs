//! Receipt-bound usefulness; label provenance never comes from an agent argument.
pub(in crate::memory) mod global;
mod maintenance;
pub mod policy;
mod recovery;
mod restore;
pub mod signals;
#[cfg(test)]
mod tests;
mod tool;
mod worker;
use crate::memory::{
    domain::Record,
    store::items::{Access, Error, ItemStore, Result},
};
use memory_protocol::{
    memory::{ActorKind, Fence, Mode, Scope},
    Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;

/// Serialize admission with the operator's switch. Callers that can enqueue,
/// dispatch or commit usefulness work keep this share lock through that action.
pub(in crate::memory) async fn admit_automatic_grading(
    connection: &mut sqlx::PgConnection,
) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT enabled FROM memory_usefulness_grading WHERE singleton FOR SHARE")
        .fetch_one(connection)
        .await
}

#[derive(Clone)]
pub struct Feedback {
    pub store: ItemStore,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Label {
    pub receipt_id: Uuid,
    pub item_id: String,
    pub expected_revision: i64,
    pub signal: String,
    pub score: f64,
}
impl Feedback {
    pub fn new(store: ItemStore) -> Self {
        Self { store }
    }
    pub async fn explicit(&self, s: &Scope, f: &Fence, key: &str, label: Label) -> Result<Value> {
        self.record(s, f, key, label, None).await
    }
    /// Worker-only seam. Requires an independent judge capability, an admitted
    /// post-session handoff and a versioned model identity; no browser verdicts.
    pub async fn judged(
        &self,
        s: &Scope,
        f: &Fence,
        key: &str,
        label: Label,
        handoff: Uuid,
        model: Value,
    ) -> Result<Value> {
        if model["model"].as_str().is_none_or(str::is_empty)
            || model["revision"].as_str().is_none_or(str::is_empty)
        {
            return Err(Error::Invalid);
        }
        self.record(s, f, key, label, Some((handoff, model))).await
    }
    async fn record(
        &self,
        s: &Scope,
        f: &Fence,
        key: &str,
        label: Label,
        judge: Option<(Uuid, Value)>,
    ) -> Result<Value> {
        if !policy::valid_signal(&label.signal, label.score) {
            return Err(Error::Invalid);
        }
        let source = if judge.is_some() {
            "judged.v1"
        } else {
            "explicit.v1"
        };
        let mut a = self
            .store
            .access(
                s,
                f,
                if judge.is_some() {
                    "memory.judge"
                } else {
                    "memory.mark_useful"
                },
                true,
            )
            .await?;
        a.learning()?;
        let mac = a.request_mac(&json!({"feedback":label,"source":source,"judge":judge}))?;
        if let Some(value) = a.replay_effect(key, &mac).await? {
            a.commit().await?;
            return Ok(value);
        }
        let row = a.stored(&label.item_id).await?;
        // An explicit mark describes the version actually shown, even when a
        // newer version has since superseded it. Judges still require live work.
        if row.revision != label.expected_revision
            || (judge.is_some() && row.recorded_until.is_some())
        {
            return Err(Error::Conflict);
        }
        let record: Record = serde_json::from_value(row.payload)?;
        a.authorize_record(&record)?;
        let receipt = sqlx::query("SELECT actor_id,session_id FROM memory_retrieval_receipts WHERE id=$1 AND binding_id=$2 AND purpose='recall' AND learning_allowed AND NOT withheld AND NOT invalidated AND selection @> $3")
            .bind(label.receipt_id).bind(s.binding_id).bind(json!([{"id":label.item_id,"revision":label.expected_revision}]))
            .fetch_optional(&mut *a.tx).await?.ok_or(Error::Denied)?;
        if judge.is_none()
            && s.actor_kind != ActorKind::Owner
            && !receipt_actors(&mut a)
                .await?
                .contains(&receipt.try_get::<Uuid, _>("actor_id")?)
        {
            return Err(Error::Denied);
        }
        let session: Option<Uuid> = receipt.try_get("session_id")?;
        if let Some(session) = session {
            let excluded:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_capture_sources WHERE binding_id=$1 AND session_id=$2 AND (erased OR internal OR excluded))")
                .bind(s.binding_id).bind(session).fetch_one(&mut *a.tx).await?;
            if excluded {
                return Err(Error::Denied);
            }
        }
        if let Some((handoff, _)) = &judge {
            let eligible:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_capture_handoffs h JOIN memory_capture_sources s ON s.id=h.source_id JOIN memory_capture_admissions a ON a.id=h.admission_id WHERE h.id=$1 AND s.binding_id=$2 AND s.session_id=$3 AND h.payload IS NOT NULL AND h.phase='final' AND NOT s.erased AND NOT s.internal AND NOT s.excluded AND a.fence=$4 AND NOT a.revoked)")
                .bind(handoff).bind(s.binding_id).bind(session).bind(json!(f)).fetch_one(&mut *a.tx).await?;
            if !eligible {
                return Err(Error::Denied);
            }
        }
        let id = Uuid::new_v4();
        let saved:Uuid=sqlx::query_scalar("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id,handoff_id,model_identity) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) ON CONFLICT(receipt_id,item_id,source) DO UPDATE SET signal=excluded.signal,score=excluded.score,actor_id=excluded.actor_id,handoff_id=excluded.handoff_id,model_identity=excluded.model_identity,recorded_at=clock_timestamp() RETURNING id")
            .bind(id).bind(s.binding_id).bind(s.tenant_id).bind(label.receipt_id).bind(&label.item_id).bind(label.expected_revision).bind(source).bind(&label.signal).bind(label.score).bind(s.actor_id).bind(judge.as_ref().map(|v|v.0)).bind(judge.as_ref().map(|v|&v.1)).fetch_one(&mut *a.tx).await?;
        a.advance().await?;
        let value = a
            .save_effect(
                key,
                &mac,
                vec![label.item_id],
                json!({"id":saved,"source":source,"signal":label.signal,"score":label.score}),
            )
            .await?;
        a.commit().await?;
        Ok(value)
    }
    pub async fn calibration(&self, s: &Scope, f: &Fence, persist: bool) -> Result<Value> {
        let mut a = self
            .store
            .access(
                s,
                f,
                if persist {
                    "memory.manage_content"
                } else {
                    "memory.inspect"
                },
                persist,
            )
            .await?;
        let pairs:Vec<(f64,f64)>=sqlx::query_as("SELECT i.score,CASE WHEN j.signal='positive' THEN 1.0::float8 ELSE -1.0::float8 END FROM memory_feedback_eligible i JOIN memory_feedback_eligible j ON j.receipt_id=i.receipt_id AND j.item_id=i.item_id AND j.binding_id=i.binding_id WHERE i.binding_id=$1 AND i.source='implicit.v2' AND j.source='judged.v1' AND j.signal IN ('positive','negative') ORDER BY j.recorded_at DESC,j.id LIMIT 10000")
            .bind(s.binding_id).fetch_all(&mut *a.tx).await?;
        let report = policy::calibrate(&pairs);
        if persist {
            a.learning()?;
            sqlx::query("INSERT INTO memory_implicit_calibrations(id,binding_id,policy_version,report) VALUES($1,$2,'memory.implicit-calibration/v1',$3)").bind(Uuid::new_v4()).bind(s.binding_id).bind(&report).execute(&mut *a.tx).await?;
        }
        a.commit().await?;
        Ok(report)
    }
}

/// Shared preflight and final receipt privacy gate; false never collects diagnostics.
pub(in crate::memory) async fn learning_eligible(
    a: &mut Access,
    q: &memory_protocol::memory::retrieval::Recall,
    purpose: crate::memory::retrieval::Purpose,
    hook: bool,
) -> Result<bool> {
    let safe = crate::memory::domain::raw_secret_signal(&q.query).is_none()
        && !q.query.to_ascii_lowercase().contains("[redacted");
    let excluded = signals::excluded_query(&q.query, q.query_source.as_deref());
    let mut eligible = crate::memory::retrieval::automatic::skip_reason(q, hook).is_none()
        && !excluded
        && matches!(purpose, crate::memory::retrieval::Purpose::Recall)
        && a.effective_mode() == Mode::Learn
        && !a.fence.paused
        && !a.scope.read_only
        && safe;
    if let Some(session) = q.session_id {
        // Startup recall precedes the first capture handoff. Authenticated
        // delivery is sufficient for explicit feedback; if capture evidence
        // already exists it must belong to this actor and remain eligible.
        let admitted:bool=sqlx::query_scalar("SELECT (NOT EXISTS(SELECT 1 FROM memory_capture_sources WHERE binding_id=$1 AND session_id=$3) OR EXISTS(SELECT 1 FROM memory_capture_sources WHERE binding_id=$1 AND actor_id=$2 AND session_id=$3 AND NOT internal AND NOT excluded AND NOT erased)) AND NOT EXISTS(SELECT 1 FROM memory_capture_sources WHERE binding_id=$1 AND session_id=$3 AND (internal OR excluded OR erased))")
            .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(session).fetch_one(&mut *a.tx).await?;
        eligible &= admitted;
    }
    Ok(eligible)
}

/// Called inside the admitted retrieval transaction. Receipt metadata is allowed
/// in read-only mode; retained query content and learning are Learn-only.
pub(in crate::memory) async fn receipt(
    a: &mut Access,
    id: Uuid,
    q: &memory_protocol::memory::retrieval::Recall,
    purpose: crate::memory::retrieval::Purpose,
    hook: bool,
    snapshot: &Value,
) -> Result<()> {
    let eligible = learning_eligible(a, q, purpose, hook).await?;
    let excluded = signals::excluded_query(&q.query, q.query_source.as_deref());
    // EX-67: the synthetic caller is kept as a class so ledgers can exclude it.
    let traffic = signals::traffic(q.query_source.as_deref());
    sqlx::query("UPDATE memory_retrieval_receipts SET query_cluster=$2,query_text=$3,snapshot=$4,session_id=$5,hook=$6,learning_allowed=$7,recall_request=$8,purpose=CASE WHEN $9 THEN 'internal' ELSE purpose END,traffic=$10 WHERE id=$1")
        .bind(id).bind(if eligible {policy::memory_query_cluster(&q.query)} else {None})
        .bind(eligible.then_some(&q.query)).bind(eligible.then_some(snapshot)).bind(q.session_id).bind(hook).bind(eligible).bind(eligible.then(||json!(q))).bind(excluded).bind(traffic).execute(&mut *a.tx).await?;
    if eligible {
        signals::repeat(a, id).await?;
    }
    Ok(())
}

/// Current credentials can vote on deliveries to an older credential of the
/// SAME enrolled client and binding. This does not resurrect old credentials,
/// widen content access, or treat arbitrary actors in the account as one user.
async fn receipt_actors(a: &mut Access) -> Result<Vec<Uuid>> {
    let mut actors: Vec<Uuid> = sqlx::query_scalar("SELECT old.actor_id FROM memory_clients c JOIN memory_facade_grants current ON current.id=c.credential_id JOIN memory_client_credentials history ON history.client_id=c.id JOIN memory_facade_grants old ON old.id=history.grant_id WHERE c.binding_id=$1 AND current.binding_id=$1 AND old.binding_id=$1 AND current.actor_id=$2 AND current.actor_kind='agent' AND old.actor_kind='agent' AND current.revoked_at IS NULL AND NOT c.revoked AND NOT c.erased")
        .bind(a.scope.binding_id).bind(a.scope.actor_id).fetch_all(&mut *a.tx).await?;
    actors.push(a.scope.actor_id);
    Ok(actors)
}
