use serde_json::{json, Value};

pub(super) const MINIMUM: usize = 30;
pub(super) const MARGIN: f64 = 0.05;

pub(super) fn estimate(holdout: &[f64], memory: &[f64]) -> Value {
    let sizes = json!({"holdout":holdout.len(),"memory":memory.len()});
    if holdout.len() < MINIMUM || memory.len() < MINIMUM {
        return json!({"sample_sizes":sizes,"savings_ratio":null,"confidence_interval":null});
    }
    let moments = |values: &[f64]| {
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        let variance =
            values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (values.len() - 1) as f64;
        (mean, variance / values.len() as f64)
    };
    let (h, hv) = moments(holdout);
    let (m, mv) = moments(memory);
    // Conservative t critical value for >=30 independent sessions per arm.
    // Abstain when the denominator itself cannot be distinguished from zero.
    if h <= 0.0 || h - 2.05 * hv.sqrt() <= 0.0 {
        return json!({"sample_sizes":sizes,"savings_ratio":null,"confidence_interval":null});
    }
    let savings = 1.0 - m / h;
    let error = 2.05 * (mv / h.powi(2) + m.powi(2) * hv / h.powi(4)).sqrt();
    json!({"sample_sizes":sizes,"savings_ratio":savings,"confidence_interval":{"lower":savings-error,"upper":savings+error,"level":0.95},"holdout_mean":h,"memory_mean":m})
}

/// The savings interval against the 5% practical margin.
pub(super) fn conclude(ci: &Value) -> &'static str {
    match ci["lower"].as_f64().zip(ci["upper"].as_f64()) {
        Some((low, _)) if low > MARGIN => "savings",
        Some((_, high)) if high < -MARGIN => "worse",
        Some((low, high)) if low >= -MARGIN && high <= MARGIN => "no_difference",
        _ => "insufficient_data",
    }
}

pub(super) fn statistics(rows: &[(bool, Option<f64>, Option<f64>)]) -> Value {
    let metric = |tokens: bool| {
        let mut holdout = Vec::new();
        let mut memory = Vec::new();
        for (arm, t, e) in rows {
            if let Some(value) = if tokens { *t } else { *e } {
                if *arm {
                    holdout.push(value);
                } else {
                    memory.push(value);
                }
            }
        }
        estimate(&holdout, &memory)
    };
    let tokens = metric(true);
    let exploration = metric(false);
    let (primary, measurement) = if !tokens["confidence_interval"].is_null() {
        (&tokens, "tokens")
    } else {
        (&exploration, "exploration")
    };
    let ci = &primary["confidence_interval"];
    let conclusion = conclude(ci);
    let sentence = match conclusion {
        "savings" => {
            "Automatic memory reduced reported effort by more than the 5% practical margin."
        }
        "worse" => {
            "Automatic memory increased reported effort by more than the 5% practical margin."
        }
        "no_difference" => "The interval is entirely within the 5% practical equivalence margin.",
        _ => {
            "There are too few complete sessions or the interval cannot support a clear conclusion."
        }
    };
    json!({"contract_version":"memory.causal-ab/v1","kind":"causal_ab",
        "status":if conclusion=="insufficient_data" {"insufficient_data"} else {"completed"},
        "conclusion":conclusion,"summary":sentence,"confidence":if conclusion=="insufficient_data" {"insufficient"} else {"95% approximate"},
        "confidence_level":0.95,"confidence_interval":ci,"primary_measurement":measurement,
        "token_savings_ratio":tokens["savings_ratio"],"explore_savings_ratio":exploration["savings_ratio"],
        "tokens":tokens,"exploration":exploration,
        "sample_sizes":{"assigned_holdout":rows.iter().filter(|r| r.0).count(),"assigned_memory":rows.iter().filter(|r| !r.0).count()},
        "minimum_per_arm":MINIMUM,"practical_margin":MARGIN,
        "method":"independent_session_mean_ratio_delta_interval_t_2.05",
        "estimand":"intention_to_treat_automatic_memory_offer_deliberate_recall_available",
        "limitations":["Approximate interval assumes independent sessions with finite variance.","Missing or unfinished client telemetry is excluded and can bias the comparison.","Tool-name counts are a proxy for exploration, not a count of files or content."]})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synthetic_savings_equivalence_worse_and_insufficient() {
        for (cost, conclusion, ratio) in [
            (70.0, "savings", 0.3),
            (100.0, "no_difference", 0.0),
            (130.0, "worse", -0.3),
        ] {
            let mut rows = vec![(true, Some(100.0), Some(20.0)); 30];
            rows.extend(vec![(false, Some(cost), Some(cost / 5.0)); 30]);
            let report = statistics(&rows);
            assert_eq!(report["conclusion"], conclusion);
            assert!((report["token_savings_ratio"].as_f64().unwrap() - ratio).abs() < 1e-9);
            assert_eq!(report["tokens"]["sample_sizes"]["holdout"], 30);
            assert!(
                (report["confidence_interval"]["lower"].as_f64().unwrap() - ratio).abs() < 1e-9
            );
        }
        assert_eq!(statistics(&[])["conclusion"], "insufficient_data");
        let mut missing = vec![(true, None, Some(20.0)); 30];
        missing.extend(vec![(false, None, Some(10.0)); 30]);
        assert_eq!(statistics(&missing)["primary_measurement"], "exploration");
        assert_eq!(statistics(&missing)["conclusion"], "savings");
        let thin = vec![(true, Some(100.0), Some(20.0)); 29];
        assert!(statistics(&thin)["token_savings_ratio"].is_null());
        assert!(statistics(&[(true, Some(0.0), Some(0.0)); 60])["confidence_interval"].is_null());
    }
    #[test]
    fn uncertain_difference_does_not_claim_equivalence() {
        let rows = (0..60)
            .map(|i| {
                (
                    i % 2 == 0,
                    Some(if i % 3 == 0 { 1000.0 } else { 10.0 }),
                    None,
                )
            })
            .collect::<Vec<_>>();
        let report = statistics(&rows);
        assert_eq!(report["conclusion"], "insufficient_data");
        assert!(report["confidence_interval"]["upper"].as_f64().unwrap() > 0.05);
    }
}
