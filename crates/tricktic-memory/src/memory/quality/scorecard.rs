//! Metrix PR #1922, 2ae6f134428defa1a59f575ce8ead349a5040563; v6 adds automatic delivery health (EX-82).
pub use crate::memory::retrieval::automatic::PRECISION_FLOOR;
use serde_json::{json, Value};

pub const DEFINITIONS_VERSION: &str = "memory.scorecard/v9";
/// Legacy display metadata retained for old clients; not a confidence margin.
pub const MAX_MARGIN: f64 = 0.15;
pub const WINDOW_DAYS: u64 = 7;

fn number(v: &Value, key: &str) -> f64 {
    v[key].as_f64().unwrap_or(0.0)
}
fn share(n: f64, d: f64) -> Option<f64> {
    (d > 0.0).then(|| (n / d).clamp(0.0, 1.0))
}

/// Historical minimum retained as a descriptive display policy. It does not
/// establish sample independence, representativeness or population confidence.
pub fn minimum_sample() -> u64 {
    43
}

/// The one verdict rule shared by Results and injection precision: helped
/// counts 1, mixed ½ and not helped 0. "Can't tell" (`unknown`) is no verdict,
/// neither a success nor a failure; it is counted, never scored.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Verdicts {
    pub positive: f64,
    pub mixed: f64,
    pub negative: f64,
    pub cant_tell: f64,
}
impl Verdicts {
    pub fn from(v: &Value) -> Self {
        Self {
            positive: number(v, "positive"),
            mixed: number(v, "mixed"),
            negative: number(v, "negative"),
            cant_tell: number(v, "cant_tell"),
        }
    }
    pub fn decided(&self) -> f64 {
        self.positive + self.mixed + self.negative
    }
    pub fn helped(&self) -> Option<f64> {
        share(self.positive + 0.5 * self.mixed, self.decided())
    }
    fn add(&mut self, other: Self) {
        self.positive += other.positive;
        self.mixed += other.mixed;
        self.negative += other.negative;
        self.cant_tell += other.cant_tell;
    }
    fn json(&self) -> Value {
        json!({"positive":self.positive,"mixed":self.mixed,"negative":self.negative,"cant_tell":self.cant_tell})
    }
}

fn causal_score(inputs: &Value) -> Option<f64> {
    let causal = &inputs["live_quality"]["causal_ab"];
    let conclusion = causal["conclusion"].as_str().unwrap_or("no_data");
    // Token savings is the primary measurement; exploration is its fallback.
    let savings = causal["token_savings_ratio"]
        .as_f64()
        .or_else(|| causal["explore_savings_ratio"].as_f64());
    savings
        .filter(|_| {
            causal["status"] != "no_data"
                && conclusion != "no_data"
                && conclusion != "insufficient_data"
                && causal["injection_health"]["near_empty"] != true
                && conclusion != "near_empty_injection"
        })
        .map(|s| 10.0 * (s / 0.3).clamp(0.0, 1.0))
}

/// Content-free counts behind one project's scores. Counts pool by addition, so
/// the account score is the same arithmetic over every included project.
pub fn evidence(inputs: &Value) -> Value {
    let daily = &inputs["live_quality"]["daily"];
    let improvement = [
        "thresholds_tuned",
        "audit_or_tune",
        "live_precision_not_worse",
        "bounded_corpus_with_evidence",
        "no_old_pulse_alarms",
    ]
    .iter()
    .filter(|key| inputs["improvement"][**key] == true)
    .count() as f64
        * 2.0;
    let injection = &inputs["injection_7d"];
    json!({"definitions_version":DEFINITIONS_VERSION,
        "sessions":number(inputs,"sessions"),
        "automatic_health":inputs["automatic_health"],
        "deliberate_sessions":number(&daily["deliberate_use"],"sessions_with_deliberate_use"),
        "internal_recalls":number(inputs,"internal_recalls"),
        "lookups":number(&daily["rerank"],"lookups"),
        "rerank_timeouts":number(&daily["rerank"],"timeouts"),
        "judged_7d":Verdicts::from(&inputs["judged_7d"]).json(),
        "injection_7d":{"unknown_receipts":injection["unknown_receipts"],"injected":number(injection,"injected"),"verdicts":Verdicts::from(injection).json(),
            "distinct_items":injection["distinct_items"],"distinct_sessions":injection["distinct_sessions"],"missing_session_items":injection["missing_session_items"]},
        "report_release":env!("MEMORY_BUILD_COMMIT"),
        "causal_score":causal_score(inputs),
        "causal_headline":inputs["live_quality"]["causal_ab"]["conclusion"].as_str().unwrap_or("no_data"),
        "improvement":improvement})
}

/// Pure arithmetic; missing denominators and thin samples abstain.
pub fn scores(inputs: &Value) -> Value {
    let mut v = from_evidence(&evidence(inputs));
    v["improvement_checks"] = super::improvement::checks(inputs);
    v
}

/// Injection quality as two numbers: coverage (injected items with a verdict)
/// and assessed precision (how much of what was decided helped). Unchecked and
/// can't-tell items are neither successes nor failures.
pub fn injection(e: &Value) -> Value {
    let injected = number(&e["injection_7d"], "injected");
    let verdicts = Verdicts::from(&e["injection_7d"]["verdicts"]);
    let decided = verdicts.decided();
    // A display threshold is not evidence of random sampling or independence.
    let enough = injected > 0.0
        && decided + verdicts.cant_tell <= injected
        && (decided >= minimum_sample() as f64 || decided == injected);
    let margin: Option<f64> = None;
    json!({"window_days":WINDOW_DAYS,"unknown_receipts":e["injection_7d"]["unknown_receipts"],"injected":injected,"checked":decided+verdicts.cant_tell,
        "decided":decided,"cant_tell":verdicts.cant_tell,"unchecked":(injected-decided-verdicts.cant_tell).max(0.0),
        "coverage":share(decided,injected),"assessed_precision":verdicts.helped(),
        "count_unit":"item_delivery","distinct_items":e["injection_7d"]["distinct_items"],
        "distinct_sessions":e["injection_7d"]["distinct_sessions"],"missing_session_items":e["injection_7d"]["missing_session_items"],
        "margin":margin,"uncertainty":"unavailable_selective_correlated_labels",
        "selection_limitations":"Descriptive judged subset; repeated items and sessions are not independent samples. Missing labels may be selective. No population confidence interval.",
        "checked_coverage":share(decided+verdicts.cant_tell,injected),
        "precision_numerator":verdicts.positive+0.5*verdicts.mixed,
        "population_bounds":(injected > 0.0 && decided <= injected).then(|| json!([
            (verdicts.positive+0.5*verdicts.mixed)/injected,
            (verdicts.positive+0.5*verdicts.mixed+injected-decided)/injected])),
        "max_margin":MAX_MARGIN,"enough":enough,"precision_floor":PRECISION_FLOOR})
}

/// Results' descriptive judged half. Minimum is a display policy, not confidence.
pub fn helping(e: &Value) -> Value {
    let verdicts = Verdicts::from(&e["judged_7d"]);
    let decided = verdicts.decided();
    let minimum = minimum_sample();
    json!({"window_days":WINDOW_DAYS,"judged":decided,"positive":verdicts.positive,"mixed":verdicts.mixed,
        "negative":verdicts.negative,"cant_tell":verdicts.cant_tell,"helped":verdicts.helped(),
        "observed_margin":null,"uncertainty":"unavailable_selective_correlated_labels",
        "checked":decided+verdicts.cant_tell,"decided":decided,
        "helped_numerator":verdicts.positive+0.5*verdicts.mixed,
        "selection_limitations":"Conditional on available judgments; repeated items and correlated sessions are not independent. Unknown outcomes may be selective. No population confidence interval.",
        "minimum":minimum,"max_margin":MAX_MARGIN,
        "enough":decided >= minimum as f64})
}

pub fn from_evidence(e: &Value) -> Value {
    let sessions = number(e, "sessions");
    let deliberate = share(number(e, "deliberate_sessions"), sessions);
    let injection = injection(e);
    let precision = injection["assessed_precision"]
        .as_f64()
        .filter(|_| injection["enough"] == true);
    let timeout_share = share(number(e, "rerank_timeouts"), number(e, "lookups")).unwrap_or(0.0);
    let penalty = if timeout_share > 0.05 || number(e, "internal_recalls") > 0.0 {
        2.0
    } else {
        0.0
    };
    let near_empty = e["automatic_health"]["near_empty"] == true;
    let triggering = precision
        .filter(|_| !near_empty)
        .zip(deliberate)
        .map(|(p, d)| (10.0 * (0.8 * p + 0.2 * d) - penalty).clamp(0.0, 10.0));
    let helping = helping(e);
    let judged_score = helping["helped"]
        .as_f64()
        .filter(|_| helping["enough"] == true)
        .map(|s| 10.0 * s);
    let causal_score = e["causal_score"].as_f64();
    let results = judged_score.map(|j| causal_score.map_or(j, |c| 0.5 * j + 0.5 * c));
    let improvement = number(e, "improvement");
    let overall = triggering
        .zip(results)
        .map(|(t, r)| 0.3 * t + 0.45 * r + 0.25 * improvement);
    json!({"triggering":triggering, "results":results, "improvement":improvement, "overall":overall,
        "judged_score":judged_score, "causal_score":causal_score,
        "results_status":if helping["enough"] != true {"insufficient_judged"} else if causal_score.is_none() {"causal_half_missing"} else {"complete"},
        "triggering_status":if near_empty {"near_empty_injection"} else if sessions <= 0.0 {"no_sessions"} else if precision.is_none() {"not_enough_checked"} else {"complete"},
        "results_headline":e["causal_headline"].as_str().unwrap_or("no_data"), "causal_half_missing":causal_score.is_none(),
        "automatic_health":e["automatic_health"],"triggering_penalty":penalty,"helping_evidence":helping,"injection_quality":injection,"evidence":e})
}

/// Account evidence: counts are summed, so pooled Results and precision follow
/// the same rule as one project. Care checks and the causal half are means of
/// the projects that report them. `None` when any part predates v5.
pub fn pooled(parts: &[Value]) -> Option<Value> {
    if parts.is_empty()
        || parts
            .iter()
            .any(|p| p["definitions_version"] != DEFINITIONS_VERSION)
    {
        return None;
    }
    let sum = |key: &str| parts.iter().map(|p| number(p, key)).sum::<f64>();
    let mut judged = Verdicts::default();
    let mut injected = Verdicts::default();
    for p in parts {
        judged.add(Verdicts::from(&p["judged_7d"]));
        injected.add(Verdicts::from(&p["injection_7d"]["verdicts"]));
    }
    let causal: Vec<f64> = parts
        .iter()
        .filter_map(|p| p["causal_score"].as_f64())
        .collect();
    let headline = if parts
        .iter()
        .any(|p| p["causal_headline"] == "near_empty_injection")
    {
        "near_empty_injection"
    } else if causal.is_empty() {
        "no_data"
    } else {
        "project_mean"
    };
    Some(
        json!({"definitions_version":DEFINITIONS_VERSION,"projects":parts.len(),
        "report_release":env!("MEMORY_BUILD_COMMIT"),"distinct_count_limit":"project_counts_not_account_distinct",
        "automatic_health":{
            "near_empty":parts.iter().any(|p| p["automatic_health"]["near_empty"] == true),
            "affected_projects":parts.iter().filter(|p| p["automatic_health"]["near_empty"] == true).count()},
        "sessions":sum("sessions"),"deliberate_sessions":sum("deliberate_sessions"),
        "internal_recalls":sum("internal_recalls"),"lookups":sum("lookups"),"rerank_timeouts":sum("rerank_timeouts"),
        "judged_7d":judged.json(),
        "injection_7d":{"unknown_receipts":parts.iter().map(|p| number(&p["injection_7d"],"unknown_receipts")).sum::<f64>(),"distinct_items":null,"distinct_sessions":null,"missing_session_items":null,"injected":parts.iter().map(|p| number(&p["injection_7d"],"injected")).sum::<f64>(),"verdicts":injected.json()},
        "causal_score":(!causal.is_empty()).then(|| causal.iter().sum::<f64>()/causal.len() as f64),
        "causal_projects":causal.len(),"causal_headline":headline,
        "improvement":sum("improvement")/parts.len() as f64}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn assert_score(v: &Value, key: &str, expected: f64) {
        assert!(
            (v[key].as_f64().unwrap() - expected).abs() < 1e-9,
            "{key}: {v}"
        );
    }
    fn fixture() -> Value {
        json!({"sessions":10,"internal_recalls":0,
          "live_quality":{"daily":{"sessions_with_nonempty_recall":8,"injected_rate":0.8,
            "deliberate_use":{"sessions_with_deliberate_use":8},"rerank":{"timeout_share":0.05,"timeouts":5,"lookups":100}},
            "causal_ab":{"status":"no_data","conclusion":"no_data"}},
          "injection_7d":{"injected":50,"positive":40,"mixed":0,"negative":10,"cant_tell":0},
          "judged_7d":{"judged":100,"positive":20,"mixed":20,"negative":60,"cant_tell":0},
          "improvement":{"thresholds_tuned":true,"audit_or_tune":true,"live_precision_not_worse":true,
            "bounded_corpus_with_evidence":false,"no_old_pulse_alarms":false}})
    }
    #[test]
    fn automatic_shutoff_is_not_hidden_by_high_precision_or_account_pooling() {
        let mut input = fixture();
        input["automatic_health"] = super::super::automatic::metrics(100, 1);
        input["live_quality"]["causal_ab"] = json!({"status":"insufficient_data","conclusion":"near_empty_injection","token_savings_ratio":0.3,"injection_health":{"near_empty":true}});
        let result = scores(&input);
        assert_eq!(result["triggering_status"], "near_empty_injection");
        assert!(result["triggering"].is_null());
        assert!(result["causal_score"].is_null());
        let combined = pooled(&[evidence(&input), evidence(&fixture())]).unwrap();
        assert_eq!(combined["causal_headline"], "near_empty_injection");
        assert_eq!(
            from_evidence(&combined)["triggering_status"],
            "near_empty_injection"
        );
        input["automatic_health"] = super::super::automatic::metrics(100, 10);
        assert_eq!(scores(&input)["triggering_status"], "complete");
    }
    #[test]
    fn selective_correlated_labels_never_gain_population_confidence() {
        let mut input = fixture();
        input["injection_7d"] = json!({"injected":1000,"positive":900,"negative":0,"mixed":0,"cant_tell":100,
            "distinct_items":1,"distinct_sessions":1,"missing_session_items":0});
        let result = scores(&input);
        let q = &result["injection_quality"];
        assert_eq!(q["decided"], 900.0);
        assert_eq!(q["checked"], 1000.0);
        assert_eq!(q["distinct_sessions"], 1);
        assert!(q["margin"].is_null());
        assert!(result["helping_evidence"]["observed_margin"].is_null());
        assert_eq!(q["population_bounds"], json!([0.9, 1.0]));
        assert_eq!(q["uncertainty"], "unavailable_selective_correlated_labels");
        input["injection_7d"]["injected"] = json!(0);
        assert!(
            scores(&input)["triggering"].is_null(),
            "labels cannot create success without observed deliveries"
        );
    }
    #[test]
    fn minimum_is_only_a_display_policy() {
        assert_eq!(minimum_sample(), 43);
        let result = scores(&fixture());
        assert!(result["injection_quality"]["margin"].is_null());
        assert!(result["helping_evidence"]["observed_margin"].is_null());
    }
    #[test]
    fn injection_volume_cannot_raise_triggering_and_noise_lowers_it() {
        let mut input = fixture();
        let before = scores(&input)["triggering"].clone();
        input["live_quality"]["daily"]["injected_rate"] = json!(1.0);
        input["live_quality"]["daily"]["sessions_with_nonempty_recall"] = json!(1000);
        assert_eq!(scores(&input)["triggering"], before);
        input["injection_7d"]["positive"] = json!(20);
        input["injection_7d"]["negative"] = json!(30);
        assert!(scores(&input)["triggering"].as_f64().unwrap() < before.as_f64().unwrap());
        input["injection_7d"] = json!({"injected":0});
        assert!(scores(&input)["triggering"].is_null());
    }
    #[test]
    fn unchecked_items_are_neither_successes_nor_failures() {
        let mut input = fixture();
        // Full observed coverage supports a descriptive score, not true usefulness.
        let full = scores(&input);
        assert_score(&full["injection_quality"], "assessed_precision", 0.8);
        assert_score(&full["injection_quality"], "coverage", 1.0);
        assert_score(&full, "triggering", 8.0);
        // Ten times as many shown, none of the extra checked: precision is unchanged,
        // coverage drops; 50 decided still meets the descriptive display minimum.
        input["injection_7d"]["injected"] = json!(500);
        let low = scores(&input);
        assert_score(&low["injection_quality"], "assessed_precision", 0.8);
        assert_score(&low["injection_quality"], "coverage", 0.1);
        assert_score(&low, "triggering", 8.0);
        // Twenty decided of 500 is too few to say: abstain, never score it as noise.
        input["injection_7d"] = json!({"injected":500,"positive":2,"negative":18,"cant_tell":300});
        let thin = scores(&input);
        assert!(thin["triggering"].is_null());
        assert_eq!(thin["triggering_status"], "not_enough_checked");
        assert_eq!(thin["injection_quality"]["enough"], false);
        assert_score(&thin["injection_quality"], "assessed_precision", 0.1);
        assert_score(&thin["injection_quality"], "unchecked", 180.0);
        // Full observed coverage allows a descriptive score below the display minimum.
        input["injection_7d"] = json!({"injected":20,"positive":2,"negative":18});
        assert_score(
            &scores(&input),
            "triggering",
            10.0 * (0.8 * 0.1 + 0.2 * 0.8),
        );
    }
    #[test]
    fn cant_tell_is_one_rule_for_results_and_precision() {
        let mut input = fixture();
        let verdicts = json!({"positive":101,"mixed":40,"negative":3,"cant_tell":1107});
        input["judged_7d"] = verdicts.clone();
        input["injection_7d"] = verdicts.clone();
        input["injection_7d"]["injected"] = json!(1251);
        let v = scores(&input);
        let helped = (101.0 + 20.0) / 144.0;
        assert_score(&v["helping_evidence"], "helped", helped);
        assert_score(&v["injection_quality"], "assessed_precision", helped);
        assert_score(&v, "judged_score", 10.0 * helped);
        assert_score(&v["helping_evidence"], "cant_tell", 1107.0);
        assert_score(&v["injection_quality"], "checked", 1251.0);
        assert_score(&v["injection_quality"], "coverage", 144.0 / 1251.0);
        // Can't-tell verdicts change no score, only the checked count.
        input["judged_7d"]["cant_tell"] = json!(5000);
        input["injection_7d"]["cant_tell"] = json!(0);
        assert_eq!(scores(&input)["judged_score"], v["judged_score"]);
        assert_eq!(scores(&input)["triggering"], v["triggering"]);
    }
    #[test]
    fn fixed_definitions_abstain_blend_and_penalize_exactly() {
        let mut input = fixture();
        let v = scores(&input);
        for (k, n) in [
            ("triggering", 8.0),
            ("results", 3.0),
            ("improvement", 6.0),
            ("overall", 5.25),
        ] {
            assert_score(&v, k, n);
        }
        assert_eq!(v["results_status"], "causal_half_missing");
        assert_eq!(v["evidence"]["definitions_version"], DEFINITIONS_VERSION);
        input["live_quality"]["causal_ab"] = json!({"status":"completed","conclusion":"savings","token_savings_ratio":0.15,"explore_savings_ratio":0.3});
        let v = scores(&input);
        assert_score(&v, "results", 4.0);
        assert_score(&v, "overall", 5.7);
        input["live_quality"]["daily"]["rerank"]["timeouts"] = json!(6);
        assert_score(&scores(&input), "triggering", 6.0);
        input["internal_recalls"] = json!(1);
        assert_score(&scores(&input), "triggering", 6.0); // one shared penalty
        input["live_quality"]["causal_ab"]["token_savings_ratio"] = json!(-0.1);
        assert_score(&scores(&input), "results", 1.5);
        input["live_quality"]["causal_ab"]["token_savings_ratio"] = Value::Null;
        assert_score(&scores(&input), "results", 6.5); // exploration fallback
        input["judged_7d"] = json!({"positive":20,"mixed":20,"negative":2,"cant_tell":400});
        assert!(scores(&input)["results"].is_null());
        assert_eq!(scores(&input)["results_status"], "insufficient_judged");
        assert!(scores(&input)["overall"].is_null());
        input["judged_7d"]["negative"] = json!(3);
        assert!(scores(&input)["results"].is_number()); // 43 decided
        input["sessions"] = json!(0);
        assert!(scores(&input)["triggering"].is_null());
        assert_eq!(scores(&input)["triggering_status"], "no_sessions");
    }
    #[test]
    fn pooled_results_exist_where_no_single_project_has_enough() {
        let project = |positive: u64, mixed: u64, negative: u64| {
            let mut input = fixture();
            input["judged_7d"] =
                json!({"positive":positive,"mixed":mixed,"negative":negative,"cant_tell":100});
            evidence(&input)
        };
        // The 2026-10-15 shape: 45, 32, 29, 25, 9, 3 and 1 decided verdicts.
        let parts = [
            project(30, 13, 2),
            project(23, 9, 0),
            project(21, 8, 0),
            project(17, 7, 1),
            project(6, 3, 0),
            project(3, 0, 0),
            project(1, 0, 0),
        ];
        let per_project: Vec<Value> = parts.iter().map(from_evidence).collect();
        assert!(per_project[0]["results"].is_number()); // 45 ≥ 43
        assert!(per_project[1..].iter().all(|v| v["results"].is_null()));
        let account = from_evidence(&pooled(&parts).unwrap());
        assert_eq!(account["helping_evidence"]["judged"], 144.0);
        assert_score(&account["helping_evidence"], "cant_tell", 700.0);
        assert_score(&account, "judged_score", 10.0 * (101.0 + 20.0) / 144.0);
        assert_score(&account["evidence"], "sessions", 70.0);
        assert_score(&account, "improvement", 6.0);
        assert_eq!(account["evidence"]["projects"], 7);
        // Pooling is addition: the account equals one project holding all counts.
        let mut whole = fixture();
        whole["sessions"] = json!(70);
        whole["live_quality"]["daily"]["deliberate_use"]["sessions_with_deliberate_use"] =
            json!(56);
        whole["live_quality"]["daily"]["rerank"] = json!({"timeouts":35,"lookups":700});
        whole["injection_7d"] = json!({"injected":350,"positive":280,"negative":70});
        whole["judged_7d"] = json!({"positive":101,"mixed":40,"negative":3,"cant_tell":700});
        let whole = from_evidence(&evidence(&whole));
        for key in ["triggering", "results", "overall"] {
            assert_score(&account, key, whole[key].as_f64().unwrap());
        }
    }
    #[test]
    fn earlier_definitions_never_pool_or_blend() {
        let mut old = evidence(&fixture());
        old["definitions_version"] = json!("memory.scorecard/v4");
        assert!(pooled(&[evidence(&fixture()), old]).is_none());
        assert!(pooled(&[]).is_none());
        assert!(pooled(&[json!({"scores":{"overall":5}})]).is_none());
        assert_ne!(DEFINITIONS_VERSION, "memory.scorecard/v4");
    }
}
