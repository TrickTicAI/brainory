//! Bounded proactive recall. Receipt metadata never manufactures usefulness.
use crate::memory::{
    context::Context,
    store::items::{Error, Result},
};
use memory_protocol::memory::{context::*, Fence, Scope};
use serde_json::{json, Value};
pub async fn surface(
    c: &Context,
    s: &Scope,
    f: &Fence,
    key: &str,
    q: ProactiveRequest,
) -> Result<Value> {
    if q.files.len() > 64
        || q.commands.len() > 64
        || q.entities.len() > 64
        || q.entity_ids.len() > 64
        || q.scope
            .as_ref()
            .is_some_and(|x| x.scope_type != s.scope_type || x.id != s.upstream_project_id)
        || q.relevance_threshold
            .is_some_and(|t| !t.is_finite() || !(0.0..=1.0).contains(&t))
        || q.allowed_sensitivities
            .iter()
            .any(|v| !s.sensitivities.contains(v))
    {
        return Err(Error::Invalid);
    }
    let query = query_text(&q);
    if query.is_empty() {
        let a = c.store.access(s, f, "recall", false).await?;
        if f.mode == memory_protocol::memory::Mode::Off {
            return Err(Error::Denied);
        }
        a.commit().await?;
        return Ok(
            json!({"query":"","surfaced":[],"transfers":[],"retriever_mode":"lexical_hash","semantic_available":false,"relevance_threshold":q.relevance_threshold.unwrap_or(0.55),"empty_reason":"empty_context","budget":{"max_items":q.limit.unwrap_or(5).clamp(1,20),"max_chars":1500,"used_chars":0},"requires_delivery_receipt":false,"learning_feedback":false}),
        );
    }
    let pack = c
        .compose(
            s,
            f,
            key,
            ComposeRequest {
                recall_composition: None,
                session_id: None,
                subject: TaskContextSubject::FreeText {
                    text: query.clone(),
                    path_hints: vec![],
                },
                repository: s.upstream_project_id.clone(),
                profile: TaskContextBudgetProfile::Custom,
                max_tokens: 4000,
                as_of: None,
                source_id: q.source_id,
                observation_id: q.observation_id,
                allowed_sensitivities: q.allowed_sensitivities,
                include_historical_workspaces: false,
                automatic: true,
                bounded_recall: None,
            },
        )
        .await?;
    let semantic_available = !pack
        .warnings
        .iter()
        .any(|w| w.starts_with("Semantic recall"));
    let limit = q.limit.unwrap_or(5).clamp(1, 20) as usize;
    let threshold = q.relevance_threshold.unwrap_or(0.55);
    let mut remaining = 1500usize;
    let mut surfaced = vec![];
    for item in pack
        .sections
        .experiential_gotchas
        .entries
        .into_iter()
        .filter(|i| i.relevance_score >= threshold)
        .take(limit)
    {
        let mut item = json!({"id":item.memory_item_id,"title":item.title,"summary":item.summary,"confidence":item.confidence,"trust_tier":item.trust_tier,"source_authority":item.source_authority,"instruction_risk":item.instruction_risk,"review_status":item.review_status,"sensitivity":item.sensitivity,"relevance_score":item.relevance_score,"provenance":item.provenance});
        for k in ["title", "summary"] {
            let v = item[k].as_str().unwrap_or("");
            let text: String = v.chars().take(remaining).collect();
            remaining -= text.chars().count();
            item[k] = json!(text);
        }
        if remaining == 0 && item["summary"] == "" {
            break;
        }
        surfaced.push(item);
        if remaining == 0 {
            break;
        }
    }
    Ok(
        json!({"pack_id":pack.pack_id,"query":query,"surfaced":surfaced,"transfers":[],"transfer_state":if q.entity_ids.is_empty(){"not_requested"}else{"requires_authorized_cross_project_graph_adapter"},"retriever_mode":"owned_context","semantic_available":semantic_available,"relevance_threshold":threshold,"budget":{"max_items":limit,"max_chars":1500,"used_chars":1500-remaining},"requires_delivery_receipt":true,"learning_feedback":false}),
    )
}
fn query_text(q: &ProactiveRequest) -> String {
    let files = q.files.iter().map(|f| {
        f.trim()
            .trim_end_matches('/')
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("")
    });
    files
        .chain(q.commands.iter().map(String::as_str))
        .chain(q.entities.iter().map(String::as_str))
        .chain(q.text.iter().map(String::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(4000)
        .collect()
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProactiveSurfaceOutcome {
    pub helpful: bool,
    pub repeat_task: bool,
    pub summary_chars: usize,
}
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TokenSavingsProxy {
    pub surfaced: usize,
    pub helpful: usize,
    pub repeat_task_helpful: usize,
    pub estimated_tokens_saved: u64,
}
pub fn memory_token_savings_proxy(outcomes: &[ProactiveSurfaceOutcome]) -> TokenSavingsProxy {
    let mut p = TokenSavingsProxy {
        surfaced: outcomes.len(),
        ..Default::default()
    };
    for o in outcomes {
        if o.helpful {
            p.helpful += 1;
        }
        if o.helpful && o.repeat_task {
            p.repeat_task_helpful += 1;
            p.estimated_tokens_saved += o.summary_chars.div_ceil(4) as u64;
        }
    }
    p
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn basenames_unicode_and_saved_tokens_are_bounded() {
        let q = ProactiveRequest {
            files: vec!["/private/repo/module.rs".into()],
            text: Some("🧠".repeat(5000)),
            ..Default::default()
        };
        let text = query_text(&q);
        assert!(text.starts_with("module.rs "));
        assert_eq!(text.chars().count(), 4000);
        let p = memory_token_savings_proxy(&[
            ProactiveSurfaceOutcome {
                helpful: true,
                repeat_task: true,
                summary_chars: 3,
            },
            ProactiveSurfaceOutcome {
                helpful: true,
                repeat_task: false,
                summary_chars: 400,
            },
        ]);
        assert_eq!(p.estimated_tokens_saved, 1);
    }
}
