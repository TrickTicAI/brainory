//! EX-95: task outcomes beside effort. The unit of analysis is a task cluster:
//! every session sharing a client-hashed task key, or the session alone when
//! the client reported no task identity. Only keys, arms, counts and pass/fail
//! states reach this module; no task names, prompts or content.
use super::stats::{conclude, estimate, MINIMUM};
use memory_protocol::Uuid;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

/// Minimum clusters with a known outcome per arm (the effort minimum).
pub(super) const CLUSTERS: usize = MINIMUM;
/// Non-inferiority margin for pass rates, in proportion points: the memory
/// arm may not be more than 5 points worse than the holdout.
pub(super) const OUTCOME_MARGIN: f64 = 0.05;
/// Abstain when more than 20% of an arm's clusters lack a known outcome...
pub(super) const MISSING_LIMIT: f64 = 0.2;
/// ...or when the arms' missing shares differ by more than 10 points.
pub(super) const MISSING_GAP: f64 = 0.1;
/// Abstain when more than 20% of task clusters saw sessions in both arms.
pub(super) const CONTAMINATION_LIMIT: f64 = 0.2;
/// A later session on a completed task within this window is derived rework.
pub(super) const REWORK_DAYS: i64 = 7;
const CRITICAL: f64 = 2.05;
pub(super) const CONTRACT: &str = "memory.causal-ab-outcomes/v1";
pub(super) const ESTIMAND: &str =
    "intention_to_treat_offer_of_automatic_memory_deliberate_recall_available_to_both_arms";
const KINDS: [&str; 3] = ["correctness", "completion", "rework"];

/// One eligible session of the current revision (causal_ab.sql).
pub(in crate::memory::quality) struct Session {
    pub holdout: bool,
    pub session: Uuid,
    pub assigned: f64,
    pub tokens: Option<f64>,
    pub exploration: Option<f64>,
    /// First task key the session reported and its kind.
    pub task: Option<(Uuid, String)>,
    pub task_count: i64,
}

/// One outcome report, ordered by observation time.
pub(in crate::memory::quality) struct Report {
    pub task: Uuid,
    pub kind: String,
    pub value: String,
    pub observed: f64,
}

struct Cluster {
    holdout: bool,
    first: (f64, Uuid),
    kind: String,
    task: Option<Uuid>,
    arms: (bool, bool),
    sessions: usize,
    tokens: Option<f64>,
    exploration: Option<f64>,
}

fn clusters(sessions: &[Session]) -> Vec<Cluster> {
    let mut map: BTreeMap<(bool, Uuid), Cluster> = BTreeMap::new();
    for s in sessions {
        let key = s.task.as_ref().map_or((false, s.session), |t| (true, t.0));
        let c = map.entry(key).or_insert_with(|| Cluster {
            holdout: s.holdout,
            first: (s.assigned, s.session),
            kind: s.task.as_ref().map_or("unknown".into(), |t| t.1.clone()),
            task: s.task.as_ref().map(|t| t.0),
            arms: (false, false),
            sessions: 0,
            tokens: Some(0.0),
            exploration: Some(0.0),
        });
        // Intention to treat: a task belongs to the arm its first session drew.
        if (s.assigned, s.session) < c.first {
            c.first = (s.assigned, s.session);
            c.holdout = s.holdout;
        }
        if s.holdout {
            c.arms.0 = true;
        } else {
            c.arms.1 = true;
        }
        c.sessions += 1;
        // One incomplete session leaves the whole task's effort missing.
        c.tokens = c.tokens.zip(s.tokens).map(|(a, b)| a + b);
        c.exploration = c.exploration.zip(s.exploration).map(|(a, b)| a + b);
    }
    map.into_values().collect()
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Observed {
    Pass,
    Fail,
    Unknown,
    Missing,
    /// Completed too recently for the rework window to have elapsed.
    Censored,
    /// Rework is defined only for tasks whose completion passed.
    NotApplicable,
}

fn state(value: &str) -> Observed {
    match value {
        "pass" => Observed::Pass,
        "fail" => Observed::Fail,
        _ => Observed::Unknown,
    }
}

#[derive(Default, Clone, Copy)]
struct Tally {
    clusters: usize,
    pass: usize,
    fail: usize,
    unknown: usize,
    missing: usize,
    derived: usize,
    censored: usize,
    not_applicable: usize,
}

impl Tally {
    fn add(&mut self, o: Observed, derived: bool) {
        match o {
            Observed::Censored => self.censored += 1,
            Observed::NotApplicable => self.not_applicable += 1,
            _ => {
                self.clusters += 1;
                match o {
                    Observed::Pass => self.pass += 1,
                    Observed::Fail => self.fail += 1,
                    Observed::Unknown => self.unknown += 1,
                    _ => self.missing += 1,
                }
                self.derived += usize::from(derived);
            }
        }
    }
    fn known(&self) -> usize {
        self.pass + self.fail
    }
    fn missing_share(&self) -> Option<f64> {
        (self.clusters > 0).then(|| (self.unknown + self.missing) as f64 / self.clusters as f64)
    }
    fn json(&self) -> Value {
        json!({"clusters":self.clusters,"pass":self.pass,"fail":self.fail,"unknown":self.unknown,
            "missing":self.missing,"derived":self.derived,"censored":self.censored,
            "not_applicable":self.not_applicable,"known":self.known(),
            "missing_share":self.missing_share(),
            "pass_rate":(self.known()>0).then(|| self.pass as f64/self.known() as f64)})
    }
}

/// Explicit reports win (latest observation); rework is derived only without one.
fn observe(
    c: &Cluster,
    kind: &str,
    latest: &HashMap<(Uuid, &str), (&str, f64)>,
    later: &HashMap<Uuid, Vec<f64>>,
    end: f64,
) -> (Observed, bool) {
    let Some(task) = c.task else {
        return (
            if kind == "rework" {
                Observed::NotApplicable
            } else {
                Observed::Missing
            },
            false,
        );
    };
    if let Some((value, _)) = latest.get(&(task, kind)) {
        return (state(value), false);
    }
    if kind != "rework" {
        return (Observed::Missing, false);
    }
    let window = (REWORK_DAYS * 86_400) as f64;
    match latest.get(&(task, "completion")) {
        Some(("pass", done)) => {
            let reworked = later
                .get(&task)
                .is_some_and(|s| s.iter().any(|t| *t > *done && *t <= done + window));
            if reworked {
                (Observed::Fail, true)
            } else if done + window <= end {
                (Observed::Pass, true)
            } else {
                (Observed::Censored, false)
            }
        }
        _ => (Observed::NotApplicable, false),
    }
}

/// Difference in pass rates (memory minus holdout) over independent task
/// clusters, one outcome per cluster. Agresti-Caffo adds one pass and one fail
/// per arm so a perfect arm cannot produce a zero-width interval.
fn compare(h: &Tally, m: &Tally) -> Value {
    let base = json!({"holdout":h.json(),"memory":m.json(),"difference":null,
        "adjusted_difference":null,"confidence_interval":null});
    let abstain = |reason: &str| {
        let mut v = base.clone();
        v["conclusion"] = json!("insufficient_data");
        v["reason"] = json!(reason);
        v
    };
    if h.clusters < CLUSTERS || m.clusters < CLUSTERS {
        return abstain("thin_sample");
    }
    let (hm, mm) = (h.missing_share().unwrap(), m.missing_share().unwrap());
    if hm > MISSING_LIMIT || mm > MISSING_LIMIT || (hm - mm).abs() > MISSING_GAP {
        return abstain("missing_outcomes");
    }
    if h.known() < CLUSTERS || m.known() < CLUSTERS {
        return abstain("thin_sample");
    }
    let adjusted = |t: &Tally| {
        let n = t.known() as f64 + 2.0;
        let p = (t.pass as f64 + 1.0) / n;
        (p, p * (1.0 - p) / n)
    };
    let (ph, vh) = adjusted(h);
    let (pm, vm) = adjusted(m);
    let d = pm - ph;
    let error = CRITICAL * (vh + vm).sqrt();
    let (lower, upper) = (d - error, d + error);
    let conclusion = if lower > -OUTCOME_MARGIN {
        "non_inferior"
    } else if upper < -OUTCOME_MARGIN {
        "worse"
    } else {
        "inconclusive"
    };
    let mut v = base;
    v["difference"] = json!(m.pass as f64 / m.known() as f64 - h.pass as f64 / h.known() as f64);
    v["adjusted_difference"] = json!(d);
    v["confidence_interval"] = json!({"lower":lower,"upper":upper,"level":0.95});
    v["conclusion"] = json!(conclusion);
    v["reason"] = Value::Null;
    v
}

/// The `outcomes` object of the daily report. `effort_conclusion` is the
/// report's final session-level conclusion (including near-empty overrides).
pub(super) fn report(
    sessions: &[Session],
    reports: &[Report],
    later: &[(Uuid, f64)],
    end: f64,
    effort_conclusion: &str,
) -> Value {
    let clusters = clusters(sessions);
    let mut latest: HashMap<(Uuid, &str), (&str, f64)> = HashMap::new();
    // The latest observation wins; ties keep the recorded (SQL) order.
    let mut ordered: Vec<&Report> = reports.iter().collect();
    ordered.sort_by(|a, b| a.observed.total_cmp(&b.observed));
    for r in ordered {
        if KINDS.contains(&r.kind.as_str()) {
            latest.insert((r.task, r.kind.as_str()), (r.value.as_str(), r.observed));
        }
    }
    let mut starts: HashMap<Uuid, Vec<f64>> = HashMap::new();
    for (task, first) in later {
        starts.entry(*task).or_default().push(*first);
    }
    let arm = |holdout: bool| clusters.iter().filter(move |c| c.holdout == holdout);
    let values = |holdout: bool, f: fn(&Cluster) -> Option<f64>| -> Vec<f64> {
        arm(holdout).filter_map(f).collect()
    };
    let tokens = estimate(&values(true, |c| c.tokens), &values(false, |c| c.tokens));
    let exploration = estimate(
        &values(true, |c| c.exploration),
        &values(false, |c| c.exploration),
    );
    let (primary, measurement) = if !tokens["confidence_interval"].is_null() {
        (&tokens, "tokens")
    } else {
        (&exploration, "exploration")
    };
    let effort = json!({"conclusion":conclude(&primary["confidence_interval"]),
        "primary_measurement":measurement,"confidence_interval":primary["confidence_interval"],
        "tokens":tokens,"exploration":exploration,
        "missing":{"holdout":arm(true).filter(|c| c.tokens.is_none()&&c.exploration.is_none()).count(),
            "memory":arm(false).filter(|c| c.tokens.is_none()&&c.exploration.is_none()).count()}});
    let mut outcomes = serde_json::Map::new();
    let mut strata: BTreeMap<String, Value> = BTreeMap::new();
    for kind in KINDS {
        let (mut h, mut m) = (Tally::default(), Tally::default());
        for c in &clusters {
            let (o, derived) = observe(c, kind, &latest, &starts, end);
            let tally = if c.holdout { &mut h } else { &mut m };
            tally.add(o, derived);
            let stratum = strata.entry(c.kind.clone()).or_insert_with(|| json!({}));
            let arm = if c.holdout { "holdout" } else { "memory" };
            let slot = &mut stratum[arm][kind];
            let label = match o {
                Observed::Pass => "pass",
                Observed::Fail => "fail",
                Observed::Censored | Observed::NotApplicable => "excluded",
                _ => "unresolved",
            };
            slot[label] = json!(slot[label].as_u64().unwrap_or(0) + 1);
        }
        outcomes.insert(kind.into(), compare(&h, &m));
    }
    for c in &clusters {
        let arm = if c.holdout { "holdout" } else { "memory" };
        let stratum = &mut strata.get_mut(&c.kind).expect("stratum")[arm];
        stratum["clusters"] = json!(stratum["clusters"].as_u64().unwrap_or(0) + 1);
        stratum["sessions"] = json!(stratum["sessions"].as_u64().unwrap_or(0) + c.sessions as u64);
    }
    let tasks = clusters.iter().filter(|c| c.task.is_some()).count();
    let contaminated = clusters.iter().filter(|c| c.arms.0 && c.arms.1).count();
    let share = (tasks > 0).then(|| contaminated as f64 / tasks as f64);
    let mut value = json!({"outcomes_contract":CONTRACT,"estimand":ESTIMAND,
        "unit":"task_cluster_or_session_without_task_identity",
        "assignment":"session_level_uniform_random_task_arm_is_first_session_arm",
        "method":"cluster_total_ratio_delta_interval_and_agresti_caffo_difference_in_proportions_t_2.05",
        "clusters":{"holdout":arm(true).count(),"memory":arm(false).count(),"task_clusters":tasks,
            "session_clusters":clusters.len()-tasks,
            "sessions_with_several_tasks":sessions.iter().filter(|s| s.task_count>1).count()},
        "contamination":{"task_clusters_in_both_arms":contaminated,"share":share,
            "limit":CONTAMINATION_LIMIT,"exceeds_limit":share.is_some_and(|s| s>CONTAMINATION_LIMIT)},
        "effort":effort,"outcomes":outcomes,"strata":strata,
        "thresholds":{"minimum_clusters_per_arm":CLUSTERS,"non_inferiority_margin":OUTCOME_MARGIN,
            "missing_limit":MISSING_LIMIT,"missing_gap":MISSING_GAP,"rework_window_days":REWORK_DAYS},
        "limitations":["Assignment is per session; a task whose sessions drew both arms is analyzed in its first session's arm, which dilutes the contrast.",
            "Outcomes are as reported by CI, board, owner or client; unreported outcomes stay missing and never count as passes.",
            "Derived rework means a later tracked session on the task within the window, not all rework; rework is conditional on completion.",
            "Task keys are hashes of low-entropy identifiers: pseudonymous, not anonymous."]});
    let (benefit, reasons) = benefit(effort_conclusion, &value);
    value["benefit"] = json!(benefit);
    value["benefit_reasons"] = json!(reasons);
    value["benefit_summary"] = json!(if benefit == "established" {
        "Automatic memory reduced effort per session and per task, and completion, correctness and every sufficiently observed outcome were non-inferior."
    } else {
        "Benefit is not established: fewer tokens, an insignificant difference or insufficient data do not establish that automatic memory helps."
    });
    value
}

/// "established" only when both effort analyses show savings and completion
/// and correctness each show non-inferiority with sufficient, balanced data.
/// Every other outcome with sufficient data must be non-inferior as well.
fn benefit(session_effort: &str, v: &Value) -> (&'static str, Vec<&'static str>) {
    let mut reasons: Vec<&'static str> = Vec::new();
    let task_effort = v["effort"]["conclusion"]
        .as_str()
        .unwrap_or("insufficient_data");
    let efforts = [session_effort, task_effort];
    let effort_saved = efforts.iter().all(|c| *c == "savings");
    if efforts.contains(&"worse") {
        reasons.push("effort_worse");
    } else if efforts
        .iter()
        .any(|c| *c != "savings" && *c != "no_difference")
    {
        reasons.push("insufficient_data");
    } else if efforts.contains(&"no_difference") {
        reasons.push("no_difference");
    }
    if v["contamination"]["exceeds_limit"] == true {
        reasons.push("contamination");
    }
    let mut outcome_reasons = Vec::new();
    for kind in KINDS {
        let o = &v["outcomes"][kind];
        let required = kind != "rework";
        match (o["conclusion"].as_str(), o["reason"].as_str()) {
            (Some("non_inferior"), _) => {}
            (Some("worse"), _) => outcome_reasons.push("outcome_worse"),
            (Some("inconclusive"), _) => outcome_reasons.push("outcome_inconclusive"),
            (_, Some("missing_outcomes")) if required => outcome_reasons.push("missing_outcomes"),
            _ if required => outcome_reasons.push("insufficient_data"),
            _ => {}
        }
    }
    if effort_saved && !outcome_reasons.is_empty() {
        reasons.push("fewer_tokens_only");
    }
    reasons.extend(outcome_reasons);
    let mut unique = Vec::new();
    for r in reasons {
        if !unique.contains(&r) {
            unique.push(r);
        }
    }
    (
        if unique.is_empty() {
            "established"
        } else {
            "not_established"
        },
        unique,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: f64 = 86_400.0;

    /// `n` single-session tasks per arm; effort values per arm.
    fn tasks(n: usize, holdout_tokens: f64, memory_tokens: f64) -> Vec<Session> {
        (0..2 * n)
            .map(|i| {
                let holdout = i < n;
                Session {
                    holdout,
                    session: Uuid::from_u128(i as u128 + 1),
                    assigned: i as f64,
                    tokens: Some(if holdout {
                        holdout_tokens
                    } else {
                        memory_tokens
                    }),
                    exploration: None,
                    task: Some((Uuid::from_u128(1_000_000 + i as u128), "board_unit".into())),
                    task_count: 1,
                }
            })
            .collect()
    }

    fn outcome(
        sessions: &[Session],
        kind: &str,
        pass: impl Fn(usize, bool) -> Option<&'static str>,
    ) -> Vec<Report> {
        sessions
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                pass(i, s.holdout).map(|value| Report {
                    task: s.task.as_ref().unwrap().0,
                    kind: kind.into(),
                    value: value.into(),
                    observed: 10.0 * DAY,
                })
            })
            .collect()
    }

    fn all(sessions: &[Session], value: &'static str) -> Vec<Report> {
        let mut r = outcome(sessions, "completion", |_, _| Some(value));
        r.extend(outcome(sessions, "correctness", |_, _| Some(value)));
        r
    }

    #[test]
    fn clustered_effort_sums_sessions_per_task_and_uses_first_session_arm() {
        // 40 tasks per arm, each with two sessions of the same arm: the
        // session-level n doubles, the cluster n does not.
        let mut sessions = Vec::new();
        for i in 0..160u128 {
            let task = i / 2;
            let holdout = task < 40;
            sessions.push(Session {
                holdout,
                session: Uuid::from_u128(i + 1),
                assigned: i as f64,
                tokens: Some(if holdout { 100.0 } else { 70.0 } + (i % 2) as f64 * 10.0),
                exploration: None,
                task: Some((Uuid::from_u128(5000 + task), "task".into())),
                task_count: 1,
            });
        }
        let v = report(&sessions, &[], &[], 30.0 * DAY, "savings");
        assert_eq!(v["clusters"]["holdout"], 40);
        assert_eq!(v["clusters"]["memory"], 40);
        assert_eq!(
            v["effort"]["tokens"]["sample_sizes"],
            json!({"holdout":40,"memory":40})
        );
        assert!((v["effort"]["tokens"]["holdout_mean"].as_f64().unwrap() - 210.0).abs() < 1e-9);
        assert!((v["effort"]["tokens"]["memory_mean"].as_f64().unwrap() - 150.0).abs() < 1e-9);
        assert_eq!(v["effort"]["conclusion"], "savings");
        assert_eq!(v["strata"]["task"]["holdout"]["sessions"], 80);
        // One incomplete session makes its whole task's effort missing.
        sessions[0].tokens = None;
        let v = report(&sessions, &[], &[], 30.0 * DAY, "savings");
        assert_eq!(v["effort"]["tokens"]["sample_sizes"]["holdout"], 39);
        assert_eq!(v["effort"]["missing"]["holdout"], 1);
    }

    #[test]
    fn correlated_sessions_widen_the_interval_relative_to_independent_sessions() {
        // Heavy within-task correlation: 30 tasks per arm, 10 identical
        // sessions each. Sessions say n=300; clusters say n=30.
        let mut sessions = Vec::new();
        for task in 0..60u128 {
            let holdout = task < 30;
            let level = if task % 2 == 0 { 50.0 } else { 150.0 };
            for k in 0..10u128 {
                sessions.push(Session {
                    holdout,
                    session: Uuid::from_u128(task * 100 + k + 1),
                    assigned: (task * 100 + k) as f64,
                    tokens: Some(if holdout { level } else { level * 0.85 }),
                    exploration: None,
                    task: Some((Uuid::from_u128(9000 + task), "branch".into())),
                    task_count: 1,
                });
            }
        }
        let flat: Vec<_> = sessions
            .iter()
            .map(|s| (s.holdout, s.tokens, None))
            .collect();
        let independent = super::super::stats::statistics(&flat);
        let clustered = report(&sessions, &[], &[], 30.0 * DAY, "savings");
        let width = |ci: &Value| ci["upper"].as_f64().unwrap() - ci["lower"].as_f64().unwrap();
        assert!(
            width(&clustered["effort"]["confidence_interval"])
                > 2.0 * width(&independent["confidence_interval"])
        );
        assert_eq!(independent["conclusion"], "savings");
        assert_ne!(clustered["effort"]["conclusion"], "savings");
        assert_eq!(clustered["benefit"], "not_established");
        assert!(clustered["benefit_reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("insufficient_data")));
    }

    #[test]
    fn non_inferiority_worse_and_inconclusive_outcomes() {
        let sessions = tasks(400, 100.0, 70.0);
        // Equal 95% pass rates with 400 tasks per arm: non-inferior.
        let equal = outcome(&sessions, "completion", |i, _| {
            Some(if i % 20 == 0 { "fail" } else { "pass" })
        });
        let v = report(&sessions, &equal, &[], 30.0 * DAY, "savings");
        assert_eq!(v["outcomes"]["completion"]["conclusion"], "non_inferior");
        assert!(
            v["outcomes"]["completion"]["confidence_interval"]["lower"]
                .as_f64()
                .unwrap()
                > -OUTCOME_MARGIN
        );
        // Memory arm 25 points worse: worse.
        let worse = outcome(&sessions, "completion", |i, holdout| {
            Some(if !holdout && i % 4 == 0 {
                "fail"
            } else {
                "pass"
            })
        });
        let v = report(&sessions, &worse, &[], 30.0 * DAY, "savings");
        assert_eq!(v["outcomes"]["completion"]["conclusion"], "worse");
        assert!((v["outcomes"]["completion"]["difference"].as_f64().unwrap() + 0.25).abs() < 1e-9);
        // Perfect parity in a thin-but-sufficient sample is still inconclusive.
        let sessions = tasks(32, 100.0, 70.0);
        let v = report(
            &sessions,
            &all(&sessions, "pass"),
            &[],
            30.0 * DAY,
            "savings",
        );
        assert_eq!(v["outcomes"]["completion"]["conclusion"], "inconclusive");
        assert!(
            v["outcomes"]["completion"]["confidence_interval"]["lower"]
                .as_f64()
                .unwrap()
                < 0.0
        );
        assert_eq!(v["benefit"], "not_established");
        let reasons = v["benefit_reasons"].as_array().unwrap();
        assert!(reasons.contains(&json!("fewer_tokens_only")));
        assert!(reasons.contains(&json!("outcome_inconclusive")));
    }

    #[test]
    fn missing_outcomes_abstain_and_never_count_as_passes() {
        let sessions = tasks(100, 100.0, 70.0);
        // 25% of the memory arm unreported: abstain even though reports pass.
        let partial = outcome(&sessions, "completion", |i, holdout| {
            (holdout || i % 4 != 0).then_some("pass")
        });
        let v = report(&sessions, &partial, &[], 30.0 * DAY, "savings");
        let c = &v["outcomes"]["completion"];
        assert_eq!(c["conclusion"], "insufficient_data");
        assert_eq!(c["reason"], "missing_outcomes");
        assert_eq!(c["memory"]["missing"], 25);
        assert_eq!(c["memory"]["pass"], 75);
        assert!(c["confidence_interval"].is_null());
        // Differential missingness above 10 points abstains below the 20% limit.
        let gap = outcome(&sessions, "completion", |i, holdout| {
            (!holdout || i % 100 >= 15).then_some("pass")
        });
        let v = report(&sessions, &gap, &[], 30.0 * DAY, "savings");
        assert_eq!(v["outcomes"]["completion"]["reason"], "missing_outcomes");
        // Explicit unknown is unresolved, not a pass.
        let unknown = outcome(&sessions, "correctness", |_, _| Some("unknown"));
        let v = report(&sessions, &unknown, &[], 30.0 * DAY, "savings");
        assert_eq!(v["outcomes"]["correctness"]["memory"]["unknown"], 100);
        assert_eq!(v["outcomes"]["correctness"]["memory"]["pass"], 0);
        assert_eq!(v["outcomes"]["correctness"]["reason"], "missing_outcomes");
        assert!(v["benefit_reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("missing_outcomes")));
        // Sessions without task identity have no outcome and stay missing.
        let mut anonymous = tasks(40, 100.0, 70.0);
        for s in &mut anonymous {
            s.task = None;
        }
        let v = report(&anonymous, &[], &[], 30.0 * DAY, "savings");
        assert_eq!(v["clusters"]["session_clusters"], 80);
        assert_eq!(v["outcomes"]["completion"]["holdout"]["missing"], 40);
        assert_eq!(v["strata"]["unknown"]["memory"]["clusters"], 40);
    }

    #[test]
    fn fewer_tokens_or_insufficient_data_are_not_benefit() {
        let sessions = tasks(400, 100.0, 70.0);
        let good = all(&sessions, "pass");
        // Everything holds: established.
        let v = report(&sessions, &good, &[], 30.0 * DAY, "savings");
        assert_eq!(v["outcomes"]["completion"]["conclusion"], "non_inferior");
        assert_eq!(v["benefit"], "established", "{}", v["benefit_reasons"]);
        // The same data with a session-level null result is not benefit.
        for (effort, reason) in [
            ("no_difference", "no_difference"),
            ("insufficient_data", "insufficient_data"),
            ("near_empty_injection", "insufficient_data"),
            ("worse", "effort_worse"),
        ] {
            let v = report(&sessions, &good, &[], 30.0 * DAY, effort);
            assert_eq!(v["benefit"], "not_established");
            assert!(
                v["benefit_reasons"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(reason)),
                "{effort}"
            );
        }
        // Fewer tokens without any outcome evidence.
        let v = report(&sessions, &[], &[], 30.0 * DAY, "savings");
        assert_eq!(v["effort"]["conclusion"], "savings");
        assert_eq!(v["benefit"], "not_established");
        let reasons = v["benefit_reasons"].as_array().unwrap();
        assert!(reasons.contains(&json!("fewer_tokens_only")));
        assert!(reasons.contains(&json!("missing_outcomes")));
        // No data at all.
        let v = report(&[], &[], &[], 30.0 * DAY, "insufficient_data");
        assert_eq!(v["benefit"], "not_established");
        assert_eq!(v["outcomes"]["completion"]["reason"], "thin_sample");
        assert_eq!(v["outcomes_contract"], CONTRACT);
        assert_eq!(v["estimand"], ESTIMAND);
        // A worse outcome blocks benefit despite savings.
        let worse = outcome(&sessions, "correctness", |i, holdout| {
            Some(if !holdout && i % 4 == 0 {
                "fail"
            } else {
                "pass"
            })
        });
        let mut reports = outcome(&sessions, "completion", |_, _| Some("pass"));
        reports.extend(worse);
        let v = report(&sessions, &reports, &[], 30.0 * DAY, "savings");
        assert!(v["benefit_reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("outcome_worse")));
    }

    #[test]
    fn contamination_is_reported_and_blocks_benefit() {
        let mut sessions = tasks(400, 100.0, 70.0);
        // 100 holdout tasks also get a later memory-arm session.
        for i in 0..200usize {
            let first = &sessions[i];
            let task = first.task.clone();
            sessions.push(Session {
                holdout: false,
                session: Uuid::from_u128(90_000 + i as u128),
                assigned: 10_000.0 + i as f64,
                tokens: Some(0.0),
                exploration: None,
                task,
                task_count: 1,
            });
        }
        let reports = all(&sessions[..800], "pass");
        let v = report(&sessions, &reports, &[], 30.0 * DAY, "savings");
        assert_eq!(v["contamination"]["task_clusters_in_both_arms"], 200);
        assert_eq!(v["contamination"]["exceeds_limit"], true);
        // The contaminated tasks stay in their first session's (holdout) arm.
        assert_eq!(v["clusters"]["holdout"], 400);
        assert_eq!(v["benefit"], "not_established");
        assert!(v["benefit_reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("contamination")));
    }

    #[test]
    fn rework_is_derived_from_a_later_session_and_censored_near_the_window_end() {
        let sessions = tasks(40, 100.0, 70.0);
        let completed = outcome(&sessions, "completion", |_, _| Some("pass"));
        let task = |i: usize| sessions[i].task.as_ref().unwrap().0;
        // Task 0 resumed two days after completion; task 1 after ten days.
        let later = vec![
            (task(0), 12.0 * DAY),
            (task(1), 20.0 * DAY),
            (task(2), 5.0 * DAY),
        ];
        let v = report(&sessions, &completed, &later, 30.0 * DAY, "savings");
        let r = &v["outcomes"]["rework"];
        assert_eq!(r["holdout"]["fail"], 1);
        assert_eq!(r["holdout"]["pass"], 39);
        assert_eq!(r["holdout"]["derived"], 40);
        // Completion at day 10 and window end at day 15: not yet observable.
        let v = report(&sessions, &completed, &later, 15.0 * DAY, "savings");
        assert_eq!(v["outcomes"]["rework"]["holdout"]["censored"], 39);
        assert_eq!(v["outcomes"]["rework"]["holdout"]["fail"], 1);
        // An explicit report wins over derivation; incomplete tasks are excluded.
        let mut explicit = completed;
        explicit.push(Report {
            task: task(0),
            kind: "rework".into(),
            value: "pass".into(),
            observed: 13.0 * DAY,
        });
        explicit.push(Report {
            task: task(3),
            kind: "completion".into(),
            value: "fail".into(),
            observed: 11.0 * DAY,
        });
        let v = report(&sessions, &explicit, &later, 30.0 * DAY, "savings");
        assert_eq!(v["outcomes"]["rework"]["holdout"]["fail"], 0);
        assert_eq!(v["outcomes"]["rework"]["holdout"]["not_applicable"], 1);
        assert_eq!(v["outcomes"]["completion"]["holdout"]["fail"], 1);
    }
}
