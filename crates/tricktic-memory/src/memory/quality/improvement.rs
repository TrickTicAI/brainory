//! Evidence and plain reasons for all five daily care checks. Missing work earns
//! no points; neither an old pulse nor an empty audit constitutes today's pass.
use serde_json::{json, Value};

fn check(pass: bool, status: &str, reason: impl Into<String>) -> Value {
    json!({"pass":pass,"status":if pass {"pass"}else{status},"reason":reason.into()})
}

pub(super) fn checks(inputs: &Value) -> Value {
    let e = &inputs["improvement_evidence"];
    if e.is_null() {
        // Retained v1 snapshots are not rewritten or presented as new evidence.
        return Value::Object(["thresholds_tuned","audit_or_tune","live_precision_not_worse","bounded_corpus_with_evidence","no_old_pulse_alarms"].into_iter().map(|key|
            (key.into(),check(inputs["improvement"][key]==true,"unknown","Legacy scorecard retained its boolean result; detailed daily evidence was not recorded."))).collect());
    }
    let t = &e["thresholds"];
    let thresholds = check(
        t["state"] == "completed" && t["report"]["source"] == "f1_sweep",
        if t["state"] == "insufficient_data" {
            "insufficient_data"
        } else {
            "fail"
        },
        t["report"]["reason"]
            .as_str()
            .unwrap_or("No threshold tuning run was recorded today."),
    );
    let a = &e["audit"];
    let precision = a["report"]["precision"].as_f64();
    let floor = a["report"]["precision_threshold"].as_f64();
    let audit = if a["state"] == "completed" && a["report"]["sample_size"].as_u64().unwrap_or(0) > 0
    {
        let pass = precision.zip(floor).is_some_and(|(p, f)| p >= f);
        check(
            pass,
            "fail",
            if pass {
                "Today's independent promotion sample met the precision threshold."
            } else {
                "Today's promotion sample fell below the precision threshold; inspect the retained audit rejection reasons."
            },
        )
    } else if let Some(job) = e["audit_job"]["state"].as_str() {
        check(
            false,
            "fail",
            format!(
                "Today's promotion audit job is {job}; a completed independent sample is required."
            ),
        )
    } else {
        check(
            false,
            if a["state"] == "insufficient_data" {
                "insufficient_data"
            } else {
                "fail"
            },
            a["report"]["reason"]
                .as_str()
                .unwrap_or("No promotion audit attempt was recorded today."),
        )
    };
    let l = &e["live"];
    let p = &e["prior"];
    let precision = if l["state"] == "completed" && p["state"] == "completed" {
        match l["report"]["p_at_1"]
            .as_f64()
            .zip(p["report"]["p_at_1"].as_f64())
        {
            Some((now, before)) => check(
                now >= before,
                "fail",
                format!("Today's P@1 is {now:.3}; seven days ago it was {before:.3}."),
            ),
            None => check(
                false,
                "insufficient_data",
                "Comparable P@1 measurements are missing.",
            ),
        }
    } else {
        check(
            false,
            "insufficient_data",
            format!(
                "Need completed live evaluations today and seven days ago; today: {}, prior: {}.",
                l["state"].as_str().unwrap_or("missing"),
                p["state"].as_str().unwrap_or("missing")
            ),
        )
    };
    let bounded = if e["archive_judged_misses"] != true {
        check(false,"insufficient_data","No archive_judged_misses evidence was recorded today; bounded growth alone does not prove care.")
    } else {
        let growth = inputs["corpus"]["net_growth"].as_i64();
        check(
            growth.is_some_and(|n| n <= 10),
            "fail",
            format!(
                "Judged-miss archive evidence exists; today's net corpus growth is {} (limit 10).",
                growth.map_or("unknown".into(), |n| n.to_string())
            ),
        )
    };
    let alarms = e["old_alarms"].as_array();
    let pulse = if e["pulse_today"] != true {
        check(
            false,
            "insufficient_data",
            "No completed care pulse was recorded today.",
        )
    } else if alarms.is_some_and(|a| a.is_empty()) {
        check(
            true,
            "pass",
            "Today's care pulse found no alarms active for more than seven days.",
        )
    } else {
        check(
            false,
            "fail",
            format!(
                "Alarms have remained active for more than seven days: {}.",
                e["old_alarms"]
            ),
        )
    };
    json!({"thresholds_tuned":thresholds,"audit_or_tune":audit,"live_precision_not_worse":precision,"bounded_corpus_with_evidence":bounded,"no_old_pulse_alarms":pulse})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_check_has_pass_fail_and_missing_evidence_reasons() {
        let mut v = json!({"corpus":{"net_growth":0},"improvement_evidence":{
            "thresholds":{"state":"completed","report":{"source":"f1_sweep","reason":"F1 recommendation computed."}},
            "audit":{"state":"completed","report":{"sample_size":10,"precision":0.9,"precision_threshold":0.9}},
            "live":{"state":"completed","report":{"p_at_1":0.8}},"prior":{"state":"completed","report":{"p_at_1":0.7}},
            "archive_judged_misses":true,"pulse_today":true,"old_alarms":[]}});
        for c in checks(&v).as_object().unwrap().values() {
            assert_eq!(c["pass"], true);
            assert!(!c["reason"].as_str().unwrap().is_empty());
        }
        v["improvement_evidence"]["thresholds"] =
            json!({"state":"no_safe_threshold","report":{"reason":"No safe threshold."}});
        v["improvement_evidence"]["audit"]["report"]["precision"] = json!(0.8);
        v["improvement_evidence"]["live"]["report"]["p_at_1"] = json!(0.6);
        v["corpus"]["net_growth"] = json!(11);
        v["improvement_evidence"]["old_alarms"] = json!(["promotion_audit_low_precision"]);
        for c in checks(&v).as_object().unwrap().values() {
            assert_eq!(c["pass"], false);
            assert_eq!(c["status"], "fail");
        }
        v["improvement_evidence"] = json!({"thresholds":{"state":"insufficient_data","report":{"reason":"Too few labels."}},"audit":{"state":"insufficient_data","report":{"reason":"No eligible promotions."}}});
        for c in checks(&v).as_object().unwrap().values() {
            assert_eq!(c["pass"], false);
            assert_eq!(c["status"], "insufficient_data");
            assert!(!c["reason"].as_str().unwrap().is_empty());
        }
        v["improvement_evidence"]["audit_job"] = json!({"state":"failed","reason":"quota"});
        assert!(checks(&v)["audit_or_tune"]["reason"]
            .as_str()
            .unwrap()
            .contains("failed"));
    }
}
