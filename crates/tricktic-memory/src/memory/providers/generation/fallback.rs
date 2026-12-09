//! Accepted deterministic heuristics are opt-in and never independent evidence.
use super::*;
pub(super) fn output(r: &Request, failure: &str) -> Result<Value> {
    if r.fallback != Fallback::Heuristic {
        return Err(Error::Unavailable);
    }
    let mut results = Vec::new();
    for c in batch(&r.evidence, "candidates", BATCH_SIZE)? {
        let text = c["content"].as_str().unwrap_or_default();
        let title = c["title"].as_str().unwrap_or_default();
        let summary = c["summary"].as_str().unwrap_or_default();
        let confidence = c["confidence"].as_str().unwrap_or_default();
        let audit = r.mode == Mode::PromotionAudit;
        let mut score: f64 = if audit { 0.45 } else { 0.5 };
        if text.chars().count() >= 80 {
            score += if audit { 0.25 } else { 0.2 };
        }
        if !title.is_empty() && !summary.is_empty() {
            score += 0.15;
        }
        if matches!(confidence, "likely" | "confirmed") {
            score += if audit { 0.1 } else { 0.15 };
        }
        if audit
            && [
                "temporary",
                "scratch",
                "one-off",
                "right now",
                "today only",
                "todo",
                "wip",
                "maybe",
                "might",
                "probably",
                "just did",
                "current task",
                "this session",
                "transient",
                "draft",
            ]
            .iter()
            .any(|term| {
                format!("{title} {summary} {text}")
                    .to_lowercase()
                    .contains(term)
            })
        {
            score -= 0.45;
        }
        let mut value = json!({"id":c["id"],"score":(score.clamp(0.,1.)*1000.).round()/1000.,"reason":"heuristic fallback (model unavailable)"});
        if audit {
            value["approved"] = json!(false);
        }
        results.push(value);
    }
    let output = json!({"results":results});
    validate::output(r, &output)?;
    Ok(json!({"output":output,"origin":"authorized_heuristic","judged":false,"failure":failure}))
}
