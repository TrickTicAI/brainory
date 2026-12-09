//! EX-187: one defined outcome when the reranker gives no scores, the same
//! for a task start and an asked recall, stated in the reply and counted.
//!
//! The reranker is asked once more after a refusal (provider quota or rate
//! limit, or no free call slot) when time is left (providers/rerank/rank.rs).
//! When it still gives no scores:
//! - a task start delivers no ranked memory (EX-170: similarity alone filled
//!   unrelated task starts); standing instructions and owner rules still come;
//! - an asked recall returns its candidates in similarity order under the
//!   usual similarity floor.
//!
//! Both replies carry `reranker_unavailable` with the class (`timeout`,
//! `quota`, `failed`) and the behaviour, and the lookup's observation keeps
//! the class and its cause, so the reliability reading and the health line
//! count it.
use serde_json::{json, Value};

pub(super) const TASK_START: &str = "no_ranked_memory";
pub(super) const ASKED: &str = "similarity_order";

/// What the reranker did in one lookup: `scored`, `absent` (none configured
/// or asked for) or `failed` with a class.
pub(super) fn reranker(reply: &Value) -> (&'static str, Option<&'static str>, usize) {
    let report = &reply["reranking"];
    let attempts = report["attempts"].as_array().cloned().unwrap_or_default();
    let incumbent = attempts
        .iter()
        .filter(|a| a["surface"] == "memory.rerank" && a["state"] != "optional_or_unavailable")
        .count();
    let retried = incumbent.saturating_sub(1);
    if report["applied"] == true {
        return ("scored", None, retried);
    }
    let degradation = &reply["degradation"];
    let rerank_degraded = degradation["stage"] == "rerank";
    let configured = attempts
        .iter()
        .any(|a| a["state"] != "optional_or_unavailable");
    if report.is_null() && !rerank_degraded || !report.is_null() && !configured && !rerank_degraded
    {
        return ("absent", None, 0);
    }
    let class = attempts
        .iter()
        .rev()
        .find_map(|a| a["failure"]["class"].as_str())
        .or_else(|| {
            rerank_degraded
                .then(|| degradation["reason"].as_str())
                .flatten()
        });
    let class = match class {
        Some("timeout" | "latency_budget_exceeded") | None => "timeout",
        Some("quota" | "rate_limited" | "busy") => "quota",
        Some(_) => "failed",
    };
    ("failed", Some(class), retried)
}

/// The fixed cause of a lookup that answered degraded, for the observation.
/// A failed reranker comes first: it decides what a task start delivers.
pub(super) fn cause(reply: &Value) -> Option<&'static str> {
    let (state, class, _) = reranker(reply);
    let degradation = &reply["degradation"];
    match (state, class) {
        ("failed", Some("quota")) => Some("provider_quota"),
        ("failed", Some("timeout")) => Some("reranker_timeout"),
        ("failed", Some(_)) => Some("reranker_failed"),
        _ if degradation["stage"] == "embedding" => Some(match degradation["reason"].as_str() {
            Some("rate_limited" | "busy" | "quota") => "provider_quota",
            _ => "embedding_failure",
        }),
        _ if reply["degraded"] == true => Some("other"),
        _ => None,
    }
}

/// Adds the stated outcome to a reply and returns the observation's record.
pub(super) fn apply(reply: &mut Value, hook: bool) -> Value {
    let (state, class, retried) = reranker(reply);
    if state == "failed" {
        reply["reranker_unavailable"] = json!({"class":class,
            "behaviour":if hook {TASK_START} else {ASKED}});
    }
    json!({"reranker":state,"class":class,"retried":retried,"cause":cause(reply)})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attempt(state: &str, class: Option<&str>) -> Value {
        json!({"surface":"memory.rerank","state":state,
            "failure":class.map(|c| json!({"class":c}))})
    }

    #[test]
    fn a_reranker_answer_and_no_reranker_are_not_failures() {
        let scored = json!({"reranking":{"applied":true,"attempts":[attempt("fallback",Some("quota")),attempt("succeeded",None)]}});
        assert_eq!(reranker(&scored), ("scored", None, 1));
        assert_eq!(cause(&scored), None);
        let none = json!({"reranking":{"applied":false,"attempts":[{"surface":"memory.rerank","state":"optional_or_unavailable"}]}});
        assert_eq!(reranker(&none).0, "absent");
        assert_eq!(reranker(&json!({})).0, "absent");
    }

    #[test]
    fn task_start_and_asked_recall_state_the_same_class_and_cause() {
        for (failure, class, cause_name) in [
            (Some("quota"), "quota", "provider_quota"),
            (Some("busy"), "quota", "provider_quota"),
            (Some("timeout"), "timeout", "reranker_timeout"),
            (Some("unavailable"), "failed", "reranker_failed"),
        ] {
            for hook in [true, false] {
                let mut reply = json!({"degraded":true,"degradation":{"stage":"rerank","reason":"x"},
                    "reranking":{"applied":false,"attempts":[attempt("fallback",failure),attempt("fallback",failure)]}});
                let record = apply(&mut reply, hook);
                assert_eq!(reply["reranker_unavailable"]["class"], class);
                assert_eq!(
                    reply["reranker_unavailable"]["behaviour"],
                    if hook { TASK_START } else { ASKED }
                );
                assert_eq!(record["cause"], cause_name);
                assert_eq!(record["retried"], 1);
            }
        }
        // No time was left for the reranker: no attempt at all.
        let starved = json!({"degraded":true,"degradation":{"stage":"rerank","reason":"latency_budget_exceeded"}});
        assert_eq!(reranker(&starved), ("failed", Some("timeout"), 0));
    }

    #[test]
    fn an_embedding_failure_is_its_own_cause() {
        let reply = json!({"degraded":true,"degradation":{"stage":"embedding","reason":"latency_budget_exceeded"}});
        assert_eq!(cause(&reply), Some("embedding_failure"));
        let refused =
            json!({"degraded":true,"degradation":{"stage":"embedding","reason":"rate_limited"}});
        assert_eq!(cause(&refused), Some("provider_quota"));
        // Both failed: the reranker decides what a task start delivers.
        let both = json!({"degraded":true,"degradation":{"stage":"embedding","reason":"backend_unavailable"},
            "reranking":{"applied":false,"attempts":[attempt("fallback",Some("timeout"))]}});
        assert_eq!(cause(&both), Some("reranker_timeout"));
    }
}
