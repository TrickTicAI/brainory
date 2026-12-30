//! Content-free request outcomes. Automatic identities count attempted prompts;
//! only a delivered receipt can establish a non-empty injection.
use super::*;
use memory_protocol::Uuid;
/// How long a finished lookup may wait to record its outcome. Tests read that
/// record back, so on a busy host they must not lose it.
const OBSERVE_END: Duration = Duration::from_millis(if cfg!(test) { 30_000 } else { 100 });
impl Retrieval {
    pub(super) async fn observe_start(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        hook: bool,
        budget_ms: u64,
    ) -> Result<Uuid> {
        let mut a = self.gate(scope, fence).await?;
        let id = Uuid::new_v4();
        let composition = Self::attach_event(&mut a, q, hook).await?;
        sqlx::query("INSERT INTO memory_recall_observations(id,binding_id,automatic,deadline_at,automatic_event_id,automatic_trigger,actor_id,session_id,composition_id) VALUES($1,$2,$3,clock_timestamp()+($4::bigint*interval '1 millisecond'),$5,$6,$7,$8,$9)")
            .bind(id).bind(scope.binding_id).bind(hook).bind(budget_ms as i64)
            .bind(if hook { q.automatic_event_id } else { None }).bind(automatic::trigger(q, hook))
            .bind(Some(scope.actor_id)).bind(q.session_id).bind(composition)
            .execute(&mut *a.tx).await?;
        a.commit().await?;
        Ok(id)
    }
    pub(super) async fn observe_end(&self, id: Uuid, result: &Result<Value>, timing: &Value) {
        let (outcome, class) = match result {
            Ok(v) if v["degraded"] == true => ("degraded", v["degradation"]["reason"].as_str()),
            // An asked lookup can deliver ordinary memories while its eligible
            // repository search fails. Count that partial reply in the bench
            // and live health without marking ordinary retrieval as degraded.
            Ok(v) if v["repo_status"] == "unavailable" => {
                ("degraded", Some("repository_unavailable"))
            }
            Ok(_) => ("succeeded", None),
            Err(e) => (
                "failed",
                Some(match e {
                    Error::Timeout => "timeout",
                    Error::Denied => "policy_denied",
                    Error::Conflict | Error::Expired => "configuration_changed",
                    Error::RateLimited => "rate_limited",
                    Error::Invalid => "invalid_request",
                    Error::Unavailable | Error::ProviderUnavailable => "unavailable",
                    _ => "internal",
                }),
            ),
        };
        // Observability must never discard a delivered lookup. An interrupted
        // write remains pending and is counted as expired, never as success.
        let _ = tokio::time::timeout(OBSERVE_END,
            sqlx::query("UPDATE memory_recall_observations SET outcome=$2,failure_class=$3,finished_at=clock_timestamp(),timing=$4 WHERE id=$1")
                .bind(id).bind(outcome).bind(class).bind(timing).execute(self.store.context().pool())).await;
    }
}
