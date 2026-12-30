//! Delivery health is observable even when no item reaches the judge.
use super::*;
pub const MIN_LOOKUPS: u64 = 20;
pub const MIN_RATE: f64 = 0.10;
pub const CODE: &str = "automatic_injection_near_zero";

pub(super) fn metrics(lookups: u64, nonempty: u64) -> Value {
    let rate = (lookups > 0).then(|| nonempty.min(lookups) as f64 / lookups as f64);
    json!({"window_hours":24,"lookups":lookups,"nonempty":nonempty,
        "injection_rate":rate,"empty_share":rate.map(|r| 1.0-r),
        "minimum_lookups":MIN_LOOKUPS,"unit":"eligible_receipt_leg",
        "sample_state":if lookups == 0 {"no_traffic"} else if lookups < MIN_LOOKUPS {"low_sample"} else if nonempty == 0 {"zero_result"} else {"sufficient"},"minimum_rate":MIN_RATE,
        "near_empty":lookups >= MIN_LOOKUPS && rate.is_some_and(|r| r < MIN_RATE)})
}
impl Quality {
    pub(super) async fn automatic_health(
        tx: &mut AlarmTx,
        binding: Uuid,
        to: OffsetDateTime,
    ) -> Result<Value> {
        let (lookups, nonempty, skipped): (i64, i64, i64) =
            sqlx::query_as(include_str!("automatic.sql"))
                .bind(binding)
                .bind(to)
                .fetch_one(&mut **tx)
                .await?;
        let mut value = metrics(lookups as u64, nonempty as u64);
        let legacy: (i64, i64, i64) = sqlx::query_as(include_str!("automatic_legacy.sql"))
            .bind(binding)
            .bind(to)
            .fetch_one(&mut **tx)
            .await?;
        value["legacy_lookups"] = json!(legacy.0);
        value["legacy_nonempty"] = json!(legacy.1);
        value["attribution_delta"] = json!(lookups - legacy.0);
        value["trigger_policy"] = json!(crate::memory::retrieval::automatic::TRIGGER_POLICY);
        value["fallback"] = json!(true);
        value["skipped"] = json!(skipped);
        let prompts: Value = sqlx::query_scalar(include_str!("automatic_tasks.sql"))
            .bind(binding)
            .bind(to)
            .fetch_one(&mut **tx)
            .await?;
        if let (Some(target), Some(source)) = (value.as_object_mut(), prompts.as_object()) {
            target.extend(source.clone());
        }
        if lookups == 0
            && (value["composed_unknown"].as_u64().unwrap_or(0) > 0
                || value["legacy_unknown_events"].as_u64().unwrap_or(0) > 0)
        {
            value["sample_state"] = json!("unknown");
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn silent_shutoff_fires_and_clears_without_labels() {
        assert_eq!(metrics(0, 0)["injection_rate"], Value::Null);
        assert_eq!(metrics(19, 0)["near_empty"], false);
        assert_eq!(metrics(19, 0)["sample_state"], "low_sample");
        assert_eq!(metrics(20, 0)["sample_state"], "zero_result");
        assert_eq!(metrics(20, 1)["near_empty"], true);
        assert_eq!(metrics(20, 2)["near_empty"], false);
        assert_eq!(metrics(20, 20)["empty_share"], 0.0);
    }
}
