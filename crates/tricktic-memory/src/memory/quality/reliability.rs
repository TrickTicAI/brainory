//! Availability is separate from relevance and learning quality.
use super::*;
pub const FAILURE_THRESHOLD: f64 = 0.05;
pub const DEGRADED_THRESHOLD: f64 = 0.10;
pub const MINIMUM_CALLS: u64 = 20;
impl Quality {
    pub(super) async fn reliability(
        tx: &mut AlarmTx,
        binding: Uuid,
        from: OffsetDateTime,
        to: OffsetDateTime,
    ) -> Result<Value> {
        let mut value: Value = sqlx::query_scalar(include_str!("reliability.sql"))
            .bind(binding)
            .bind(from)
            .bind(to)
            .fetch_one(&mut **tx)
            .await?;
        value["thresholds"] = json!({"failure_rate":FAILURE_THRESHOLD,"degraded_rate":DEGRADED_THRESHOLD,"minimum_calls":MINIMUM_CALLS});
        value["alarms"] = alarms(&value);
        Ok(value)
    }
}
pub(super) fn alarms(v: &Value) -> Value {
    let enough = v["completed"].as_u64().unwrap_or(0) >= MINIMUM_CALLS;
    let high = |v: &Value, limit| v.as_f64().is_some_and(|n| n > limit);
    let mut alarms = json!({
        "recall_failure_rate_high":enough && high(&v["failure_rate"],FAILURE_THRESHOLD),
        "recall_degraded_rate_high":v["completed"].as_u64().unwrap_or(0).saturating_sub(v["failed"].as_u64().unwrap_or(0)) >= MINIMUM_CALLS && high(&v["degraded_rate"],DEGRADED_THRESHOLD),
        "recall_interrupted":v["interrupted"].as_u64().unwrap_or(0)>0,
    });
    for (surface, code) in [
        ("memory.embedding", "embedding_failure_rate_high"),
        ("memory.rerank", "rerank_failure_rate_high"),
        ("memory.learned_rerank", "learned_rerank_failure_rate_high"),
    ] {
        let p = &v["providers"][surface];
        alarms[code] = json!(
            p["completed"].as_u64().unwrap_or(0) >= MINIMUM_CALLS
                && high(&p["failure_rate"], FAILURE_THRESHOLD)
        );
    }
    alarms
}
