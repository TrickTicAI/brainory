//! Project corrections and rules for a task boundary. Read under the same scope and
//! policy fence as ordinary recall. Failure leaves the original result intact.
use super::*;
use std::collections::{HashMap, HashSet};

pub(super) const ALLOWANCE: usize = 3600;
const HEADER: &str = "Project rulebook (saved corrections and rules):";
const THEME: &str = "project rulebook";
const VERSION: &str = "tricktic.memory.project-rulebook/v1";

struct Rule {
    id: String,
    revision: i64,
    line: String,
    owner: bool,
    area: String,
}

fn area_score(line: &str, terms: &HashSet<String>) -> usize {
    query::tokens(line)
        .iter()
        .filter(|w| terms.contains(*w))
        .count()
}

fn terms(query_text: &str) -> HashSet<String> {
    query::tokens(query_text)
        .into_iter()
        .filter(|w| query::anchored(w, w))
        .collect()
}

fn hint(omitted: usize) -> String {
    format!("{omitted} more project rules. Look them up with recall, theme \"project rulebook\", and the component or path.")
}

fn layout(rules: &[Rule], task: &str, allowance: usize) -> (String, Vec<usize>) {
    if rules.is_empty() {
        return (String::new(), vec![]);
    }
    let area = terms(super::focus::task_text(task));
    let mut order: Vec<_> = rules
        .iter()
        .enumerate()
        .filter_map(|(i, r)| {
            let score = area_score(&r.area, &area);
            (score > 0 || r.owner).then_some((i, score, r.owner))
        })
        .collect();
    order.sort_by_cached_key(|(_, score, owner)| std::cmp::Reverse((*score, *owner)));
    // Keep one owner correction even when several other rules match the task.
    if let Some(index) = order.iter().position(|(_, _, owner)| *owner) {
        order[..=index].rotate_right(1);
    }
    let cost = |i: usize| rules[i].line.chars().count() + 1;
    let mut text = HEADER.to_owned();
    let all_fit = order.len() == rules.len()
        && HEADER.len() + order.iter().map(|(i, _, _)| cost(*i)).sum::<usize>() <= allowance;
    let room = allowance.saturating_sub(
        HEADER.len()
            + if all_fit {
                0
            } else {
                1 + hint(rules.len()).len()
            },
    );
    let mut used = 0;
    let mut selected = Vec::new();
    for (i, _, _) in order {
        if used + cost(i) <= room {
            used += cost(i);
            selected.push(i);
        }
    }
    for &i in &selected {
        text.push('\n');
        text.push_str(&rules[i].line);
    }
    if selected.len() < rules.len() {
        text.push('\n');
        text.push_str(&hint(rules.len() - selected.len()));
    }
    (text, selected)
}

async fn enabled(a: &mut Access) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT project_rulebook_enabled FROM memory_item_store_state WHERE binding_id=$1",
    )
    .bind(a.scope.binding_id)
    .fetch_one(&mut *a.tx)
    .await?)
}

#[cfg(test)]
tokio::task_local! { pub(super) static FAIL_READ: (); }

async fn read(a: &mut Access, q: &Recall) -> Result<Vec<Rule>> {
    #[cfg(test)]
    if FAIL_READ.try_with(|_| ()).is_ok() {
        return Err(Error::Unavailable);
    }
    let sql = format!(include_str!("rulebook/eligible.sql"), visible = VISIBLE);
    let rows: Vec<Value> = sqlx::query_scalar(&sql)
        .bind(a.scope.tenant_id)
        .bind(a.scope.binding_id)
        .bind(&a.scope.sensitivities)
        .fetch_all(&mut *a.tx)
        .await?;
    let at = OffsetDateTime::now_utc();
    let mut rules: Vec<Rule> = Vec::new();
    let mut copies: HashMap<String, usize> = HashMap::new();
    for payload in rows {
        let r: Record = serde_json::from_value(payload)?;
        if a.authorize_record(&r).is_err()
            || !domain::policy::recallable(&r, &selection(q, &a.scope), at)
            || !q.allowed_sensitivities.is_empty()
                && !q.allowed_sensitivities.contains(&r.sensitivity)
        {
            continue;
        }
        // Keep a saved short rule whole. Longer records use their saved summary,
        // with the full item available through scoped recall.
        let body = if !r.content.trim().is_empty() && r.content.chars().count() <= 300 {
            &r.content
        } else if !r.summary.trim().is_empty() {
            &r.summary
        } else {
            &r.content
        };
        if domain::raw_secret_signal(body).is_some() {
            continue;
        }
        let body = shape::text::flat(body);
        if !body.is_empty() {
            // Combine exact copies of the complete lesson, never records whose
            // shortened summaries happen to match. Keep the newest ID.
            let whole = shape::text::flat(&r.content);
            let owner = r.source_authority == "owner"
                || r.tags
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .any(|tag| {
                        matches!(
                            tag.replace('_', "-").as_str(),
                            "owner-rule"
                                | "owner-correction"
                                | "user-correction"
                                | "owner-preference"
                                | "user-preference"
                        )
                    });
            if let Some(&i) = copies.get(&whole) {
                rules[i].owner |= owner;
                continue;
            }
            copies.insert(whole, rules.len());
            rules.push(Rule {
                line: format!("- {} ({})", body, shape::text::handle(&r.id)),
                id: r.id,
                revision: r.revision,
                owner,
                area: format!("{} {}", r.title, body),
            });
        }
    }
    // Existing designated instructions keep their source certification, reasons
    // and conditions. Conflicting claims still travel as atomic standing groups.
    use crate::memory::context::standing;
    let entries = standing::current_entries(a, q, at)
        .await?
        .ok_or(Error::Unavailable)?;
    for e in &entries {
        if e["loaded_instruction_duplicate"] == true
            || entries
                .iter()
                .filter(|other| other["key"] == e["key"])
                .count()
                != 1
        {
            continue;
        }
        rules.push(Rule {
            id: e["id"].as_str().ok_or(Error::Invalid)?.into(),
            revision: e["revision"].as_i64().ok_or(Error::Invalid)?,
            line: standing::instruction_line(e),
            owner: true,
            area: standing::instruction_line(e),
        });
    }
    Ok(rules)
}

impl Retrieval {
    pub(super) async fn attach_project_rulebook(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        hook: bool,
        purpose: Purpose,
        reply: &mut Value,
    ) {
        if scope.scope_type != "project"
            || !matches!(purpose, Purpose::Recall)
            || automatic::trigger(q, hook) != Some("task_boundary")
            || q.standing_only
            || q.valid_at.is_some()
            || q.as_of.is_some()
            || reply["causal_ab_holdout"] == true
        {
            return;
        }
        if let Ok(Ok(Some(book))) = tokio::time::timeout(
            Duration::from_millis(DELIVERY_MS),
            Box::pin(self.project_rulebook(scope, fence, q, reply)),
        )
        .await
        {
            reply["project_rulebook"] = book;
        }
    }

    async fn project_rulebook(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        reply: &Value,
    ) -> Result<Option<Value>> {
        let mut a = self.gate(scope, fence).await?;
        if !enabled(&mut a).await?
            || reply["committed_source_revision"].as_i64() != Some(a.snapshot)
            || crate::memory::quality::causal_ab::suppress(&mut a, q.session_id).await?
        {
            return Ok(None);
        }
        let mut rules = read(&mut a, q).await?;
        let total = rules.len();
        let total_chars: usize = rules.iter().map(|r| r.line.chars().count() + 1).sum();
        let standing = &reply["standing_brief"];
        let standing_chars = standing["text"].as_str().map_or(0, |s| s.chars().count());
        let supplied: HashSet<_> = reply["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|i| i.get("standing").is_some())
            .filter_map(|i| i["id"].as_str())
            .collect();
        rules.retain(|r| !supplied.contains(r.id.as_str()));
        let room = ALLOWANCE
            .saturating_sub(standing_chars.saturating_add(usize::from(standing_chars > 0)));
        if room < HEADER.len() + hint(total).len() + 2 && !rules.is_empty() {
            return Ok(None);
        }
        // Keep space in the former rulebook allowance for file links and excerpts.
        let (text, indices) = layout(&rules, &q.query, room.min(1200));
        let items: Vec<_> = indices
            .iter()
            .map(|&i| (rules[i].id.clone(), rules[i].revision))
            .collect();
        let receipt = reply["recall_id"]
            .as_str()
            .and_then(|v| v.parse().ok())
            .ok_or(Error::Invalid)?;
        if fence.mode == Mode::Learn
            && !scope.read_only
            && !fence.paused
            && !super::rules::add_to_receipt(&mut a, receipt, &items).await?
        {
            return Ok(None);
        }
        a.commit().await?;
        Ok(Some(
            json!({"version":VERSION,"text":text,"total":total,"total_chars":total_chars,
            "standing_count":total-rules.len(),"omitted":rules.len()-indices.len(),
            "items":items.into_iter().map(|(id,revision)|json!({"id":id,"revision":revision})).collect::<Vec<_>>() }),
        ))
    }

    pub(super) async fn lookup_rulebook(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        purpose: Purpose,
    ) -> Result<Value> {
        let mut a = self.query_gate(scope, fence, q, false, purpose).await?;
        let mut rules = if enabled(&mut a).await? {
            read(&mut a, q).await?
        } else {
            vec![]
        };
        let area = terms(&q.query);
        rules.sort_by_cached_key(|r| std::cmp::Reverse(area_score(&r.line, &area)));
        let (space, _, _, config) = self.config(&mut a).await?;
        let snapshot = Snapshot {
            scope: scope.clone(),
            query_digest: replay::query_digest(q)?,
            configuration_revision: config,
            source_revision: a.snapshot,
            build: BUILD.into(),
            model_space: space,
            policy: fence.clone(),
        };
        let selection = SelectionResult {
            selected: rules
                .into_iter()
                .map(|r| Ranked {
                    id: r.id,
                    revision: r.revision,
                    candidate: false,
                    lexical: 0.0,
                    semantic: None,
                    rerank: None,
                    score: 0.0,
                })
                .take(q.budget.max_items.unwrap_or(8))
                .collect(),
            omitted: vec![],
            semantic: false,
            degradation: None,
            reranking: None,
            automatic_gate: None,
            deliberate_evidence: None,
            jev: None,
            snapshot,
        };
        self.deliver(a, q, selection, false, false, purpose).await
    }
}

pub(super) fn lookup(scope: &Scope, q: &Recall, hook: bool, purpose: Purpose) -> bool {
    !hook
        && matches!(purpose, Purpose::Recall)
        && scope.scope_type == "project"
        && q.theme.as_deref() == Some(THEME)
        && q.as_of.is_none()
        && q.valid_at.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn owner_and_area_only_even_when_the_whole_book_would_fit() {
        let rules: Vec<_> = ["billing", "storage", "hooks", "approval"]
            .iter()
            .enumerate()
            .map(|(i, area)| Rule {
                id: i.to_string(),
                revision: 1,
                line: format!("- {} {area}", "א".repeat(40)),
                owner: i == 3,
                area: area.to_string(),
            })
            .collect();
        let (text, shown) = layout(&rules, "fix hooks\nRepository: billing", ALLOWANCE);
        assert_eq!(shown, [3, 2]);
        assert!(text.ends_with(&hint(2)));
        let room = text.chars().count() - 1;
        let (text, shown) = layout(&rules, "hooks", room);
        assert_eq!(shown, [3]);
        assert!(text.chars().count() <= room);
        assert!(text.ends_with(&hint(3)));
    }
}
