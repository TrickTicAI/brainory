//! Automatic injection has a precision operating point independent of recall.
//! Cold start uses a model-independent lexical operating point checked against
//! retained real deliveries (docs/ops/ex-82-automatic-injection.md). Model scores
//! cannot borrow this cutoff; learned thresholds stay in their own score space.
use super::*;
use memory_protocol::Uuid;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

pub const POLICY: &str = "automatic-precision/v3";
pub const TRIGGER_POLICY: &str = "session-task-boundary/v1";
pub const SPACE: &str = "query-token-coverage/v1";
pub const PRECISION_FLOOR: f64 = 0.8;
pub const GLOBAL_PRECISION_FLOOR: f64 = 0.95;
/// EX-161 fixed delivery rule: relevance floors for (project, global)
/// memories, and the most task memories one lookup delivers.
/// From graded live lookups: about half of results at 0.5 and above were
/// useful, against one in five below it.
pub const FIXED_FLOORS: (f32, f32) = (0.5, 0.6);
pub const MAX_ITEMS: usize = 3;
/// EX-170: with a reranking model configured, a task start delivers only
/// memories that model scored. The floors and the limit then apply.
pub const RULE: &str = "reranked-fixed-floor-top-items/v2";
pub(super) mod agreement;

/// What the configured reranking model did for one task-start lookup.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Reranker {
    /// No reranking model is configured or asked for: the fixed floors decide.
    Absent,
    /// It scored the leading candidates; the rest were never judged.
    Scored,
    /// It is configured and gave no scores (timeout, outage, quota, no time left).
    Failed,
}
impl Reranker {
    /// Without the model's score, similarity alone would decide. Measured live
    /// on 15 and 16 November 2026, that admitted about 26 candidates per
    /// lookup and filled every unrelated task start with three of them.
    pub(super) fn rejection(self, scored: bool) -> Option<&'static str> {
        match self {
            Self::Failed => Some("rerank_unavailable"),
            Self::Scored if !scored => Some("not_reranked"),
            _ => None,
        }
    }
    /// EX-203: when the model gave no scores, a candidate of this project
    /// (or global memory) close enough in meaning still reaches the task
    /// start; `FALLBACK_ITEMS` at most, chosen by similarity.
    pub(super) fn fallback(self, global: bool, similarity: Option<f32>, foreign: bool) -> bool {
        let bar = if global {
            FALLBACK_GLOBAL_SIMILARITY
        } else {
            FALLBACK_SIMILARITY
        };
        self == Self::Failed && !foreign && similarity.is_some_and(|v| v.is_finite() && v >= bar)
    }
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Scored => "scored",
            Self::Failed => "failed",
        }
    }
}
/// EX-203: when the reranking model gives no scores (timeout, outage,
/// quota), a task start still receives the memories most similar in meaning
/// to the task, at most `FALLBACK_ITEMS` per task start, and only above a
/// strict similarity bar. Without the bar (15 and 16 November 2026) every
/// unrelated task start filled up with three memories. Chosen on the copy of
/// the 23 November 2026 backup with the model failing: the closest memory of
/// an unrelated task scored at most 0.528 (project) and 0.450 (global); at
/// 0.53 every unrelated task stays silent and 3 of 18 needed memories still
/// arrive (docs/ops/ex-203-task-start-text.md).
pub const FALLBACK_SIMILARITY: f32 = 0.53;
pub const FALLBACK_GLOBAL_SIMILARITY: f32 = 0.55;
pub const FALLBACK_ITEMS: usize = 2;
pub const FALLBACK_RULE: &str = "similarity-fallback-top-items/v1";
/// EX-170 task-start floors on the reranker's score, as shares of its
/// operating point (0.75 for the deployed model, where they are 0.55, 0.49
/// and 0.60). From the 16 November 2026 benchmark copy: the operating point
/// itself delivered the needed memory in 2 of 18 task starts; needed memories
/// scored 0.46 to 0.75 and the best memory of an unrelated task 0.32 to 0.66.
/// A project memory passes at `ACCEPT`, or at `AGREED` when embedding
/// similarity is at least `SIMILARITY` too. Global memory needs `GLOBAL`.
pub const ACCEPT: f32 = 0.55 / 0.75;
pub const AGREED: f32 = 0.49 / 0.75;
/// Legacy project lessons without rule tags stay in ordinary task memory.
/// Require at least the similarity already trusted during a reranker outage
/// and a positive rerank signal. Never lower the cross-project/global bar.
pub const STRONG_AGREEMENT: f32 = 0.40 / 0.75;
pub const GLOBAL: f32 = 0.60 / 0.75;
pub const SIMILARITY: f32 = 0.50;

pub(super) fn reranked_floors(operating_point: Option<f32>) -> Option<[f32; 3]> {
    operating_point.map(|point| [point * ACCEPT, point * AGREED, point * GLOBAL])
}
pub(super) fn reranked_rejection(
    global: bool,
    score: f32,
    similarity: Option<f32>,
    operating_point: f32,
) -> Option<&'static str> {
    if !score.is_finite() {
        return Some(if global {
            "fixed_global_floor"
        } else {
            "fixed_floor"
        });
    }
    if global {
        return (score < operating_point * GLOBAL).then_some("fixed_global_floor");
    }
    let bar = match similarity {
        Some(v) if v >= FALLBACK_SIMILARITY => STRONG_AGREEMENT,
        Some(v) if v >= SIMILARITY => AGREED,
        _ => ACCEPT,
    };
    let floor = operating_point * bar;
    (score < floor).then_some("fixed_floor")
}

/// Place of each candidate when the best by similarity and the best by fusion
/// take turns, similarity first.
pub(super) fn shortlist(
    semantic: &[(String, f32)],
    fusion: &[String],
) -> std::collections::HashMap<String, usize> {
    let mut place = std::collections::HashMap::new();
    for (i, id) in fusion.iter().enumerate() {
        if let Some((similar, _)) = semantic.get(i) {
            let next = place.len();
            place.entry(similar.clone()).or_insert(next);
        }
        let next = place.len();
        place.entry(id.clone()).or_insert(next);
    }
    place
}

/// Candidate order before the lookup's reranking window is applied.
/// A task start's `scores` already
/// alternate similarity and fusion (EX-170). EX-200: an asked lookup did
/// not, and fusion weighs age and use so strongly that the memory most similar
/// to the question sat at fusion place 28 to 76 on the 27 November 2026 copy
/// (3 of 22 saved-but-not-returned cases): never scored, it lost the reranked
/// half of the budget to weaker scored memories. Its window now alternates the
/// same way; exact identifier matches stay first. Which memories are admitted
/// and the deliberate baseline order are unchanged.
pub(super) fn rerank_window(
    scores: &[Ranked],
    semantic: &[(String, f32)],
    relations: &std::collections::HashMap<String, identifiers::MemoryIdentifierMatch>,
    hook: bool,
) -> Vec<(String, i64)> {
    let mut order: Vec<&Ranked> = scores.iter().collect();
    if !hook {
        let fusion: Vec<String> = scores.iter().map(|s| s.id.clone()).collect();
        let place = shortlist(semantic, &fusion);
        order.sort_by_key(|s| {
            (
                std::cmp::Reverse(relations.get(&s.id).copied()),
                place.get(&s.id).copied().unwrap_or(usize::MAX),
            )
        });
    }
    order.iter().map(|s| (s.id.clone(), s.revision)).collect()
}

/// `report` is the reranking report of the lookup, when one was produced.
pub(super) fn reranker_state(expected: bool, report: Option<&Value>, any_scored: bool) -> Reranker {
    if !expected {
        return Reranker::Absent;
    }
    if any_scored {
        return Reranker::Scored;
    }
    // Every attempt says "nothing is configured": an install without a
    // reranking model keeps the fixed floors.
    let unconfigured = report
        .and_then(|v| v["attempts"].as_array())
        .is_some_and(|attempts| {
            !attempts.is_empty()
                && attempts
                    .iter()
                    .all(|v| v["state"] == "optional_or_unavailable")
        });
    if unconfigured {
        Reranker::Absent
    } else {
        Reranker::Failed
    }
}

/// The fallback admits only declared session/task boundaries. Legacy per-prompt
/// and unknown automatic sources get explicit skips; deliberate recall is separate.
pub(in crate::memory) fn skip_reason(q: &Recall, hook: bool) -> Option<&'static str> {
    if !hook {
        return None;
    }
    match q.query_source.as_deref() {
        Some("skip_empty_prompt") => Some("empty_prompt"),
        Some("skip_slash_command") => Some("slash_command"),
        Some("skip_acknowledgement") => Some("acknowledgement"),
        Some("skip_status_question") => Some("status_question"),
        Some("skip_conversation") => Some("conversation"),
        Some("skip_task_unchanged") => Some("task_unchanged"),
        Some("skip_awaiting_task") => Some("awaiting_task"),
        Some("skip_missing_session") => Some("missing_session"),
        Some("skip_state_unavailable") => Some("state_unavailable"),
        Some("prompt" | "work_context") => Some("boundary_only_policy"),
        Some(
            "task_start" | "task_change" | "session_task_start" | "board_unit" | "first_prompt"
            | "git_branch" | "cwd_repo" | "fixed",
        ) => None,
        _ => Some("unsupported_trigger"),
    }
}

pub(in crate::memory) fn trigger(q: &Recall, hook: bool) -> Option<&'static str> {
    if !hook {
        return None;
    }
    if skip_reason(q, hook).is_some() {
        return Some("skip");
    }
    match q.query_source.as_deref() {
        Some("task_start" | "task_change" | "session_task_start") => Some("task_boundary"),
        Some("board_unit" | "first_prompt" | "git_branch" | "cwd_repo" | "fixed") => {
            Some("startup")
        }
        _ => None,
    }
}

fn tokens(value: &str) -> BTreeSet<String> {
    value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| s.len() >= 2)
        .map(str::to_ascii_lowercase)
        .filter(|s| {
            ![
                "the", "and", "for", "with", "this", "that", "what", "how", "does", "are", "can",
                "our", "from", "should", "please", "about", "into", "when", "where", "which",
                "have", "has", "to", "of", "is", "in", "on", "it", "do", "we", "an", "be",
            ]
            .contains(&s.as_str())
        })
        .collect()
}
pub fn score(query: &str, document: &str) -> f32 {
    let q = tokens(query);
    if q.is_empty() {
        return 0.0;
    }
    let d = tokens(document);
    q.intersection(&d).count() as f32 / q.len() as f32
}

/// Highest recall among thresholds meeting the declared precision target.
/// No contrast or no safe operating point means abstention, never a default.
pub fn fit(pairs: &[(f32, bool)], floor: f64) -> Option<f32> {
    if pairs.iter().filter(|p| p.1).count() < 2 || pairs.iter().filter(|p| !p.1).count() < 2 {
        return None;
    }
    let mut ordered = pairs.to_vec();
    ordered.retain(|p| p.0.is_finite() && p.0 > 0.0 && p.0 <= 1.0);
    ordered.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (mut i, mut tp, mut fp, mut best_tp, mut best) = (0, 0, 0, 0, None);
    while i < ordered.len() {
        let threshold = ordered[i].0;
        while i < ordered.len() && ordered[i].0 == threshold {
            if ordered[i].1 {
                tp += 1;
            } else {
                fp += 1;
            }
            i += 1;
        }
        if tp > best_tp && tp as f64 / (tp + fp) as f64 >= floor {
            best_tp = tp;
            best = Some(threshold);
        }
    }
    best
}

// EX-82 real-receipt gate replay: project coverage 0.15 with at least two
// matching tokens; global/foreign cold start retains full query coverage.
// These are bootstrap points, not a statistical guarantee on unlabelled rows.
const CUTOFFS: (f32, f32) = (0.15, 1.0);
pub fn cutoff(strong: bool) -> f32 {
    if strong {
        CUTOFFS.1
    } else {
        CUTOFFS.0
    }
}

/// Current typed applicability is ownership; metadata is historical evidence.
/// Callers must still authorize the record in the current binding before gating.
/// A display project name cannot join bindings or override a repository UUID.
pub fn foreign(record: &Record, q: &Recall, scope: &Scope) -> bool {
    if scope.scope_type != "project" {
        // Preserve the operating point of other negotiated scope families.
        return metadata_foreign(record, q, scope);
    }
    if record.scope_type != "project" || record.scope_id != scope.upstream_project_id {
        return true;
    }
    let repository = match &record.applicability {
        Applicability::Project { repository_id } => Some(*repository_id),
        Applicability::Workspace { observation } => Some(observation.repository_id),
        _ => None,
    };
    if repository.is_none() || repository != scope.repository_id {
        return true;
    }
    // Context can make an authorized lookup stricter, never grant ownership.
    // Exact identities avoid treating unrelated repositories with one basename
    // as the same project. Missing context uses the authorized binding.
    q.project_context.as_deref().is_some_and(|project| {
        project != scope.upstream_project_id
            && repository.is_none_or(|id| project != id.to_string())
    })
}

fn metadata_foreign(record: &Record, q: &Recall, scope: &Scope) -> bool {
    fn project_key(value: &str) -> String {
        value
            .trim_end_matches('/')
            .rsplit(['/', ':'])
            .next()
            .unwrap_or(value)
            .trim_end_matches(".git")
            .to_ascii_lowercase()
    }
    fn mismatched(value: &Value, project: &str, repository: Option<Uuid>, depth: usize) -> bool {
        if depth > 8 {
            return false;
        }
        match value {
            Value::Object(fields) => fields.iter().any(|(key, value)| {
                ([
                    "repository",
                    "repository_id",
                    "project",
                    "project_id",
                    "topic_project",
                    "source_repository",
                    "source_project",
                ]
                .contains(&key.as_str())
                    && value.as_str().is_some_and(|v| {
                        !v.is_empty()
                            && project_key(v) != project_key(project)
                            && repository.is_none_or(|id| id.to_string() != v)
                    }))
                    || mismatched(value, project, repository, depth + 1)
            }),
            Value::Array(values) => values
                .iter()
                .any(|v| mismatched(v, project, repository, depth + 1)),
            _ => false,
        }
    }
    mismatched(
        &record.metadata,
        q.project_context
            .as_deref()
            .unwrap_or(&scope.upstream_project_id),
        scope.repository_id,
        0,
    )
}

#[derive(Clone)]
pub(super) struct Calibration {
    /// A semantic or reranker score exists; otherwise only word overlap does.
    semantic: bool,
    /// Learned operating points are evidence for reports only (EX-161).
    pub(super) evidence: Option<Value>,
}
impl Calibration {
    #[cfg(test)]
    pub(super) fn accepts(
        &self,
        record: &Record,
        q: &Recall,
        scope: &Scope,
        relevance: f32,
    ) -> bool {
        self.rejection(record, q, scope, relevance).is_none()
    }
    pub(super) fn rejection(
        &self,
        record: &Record,
        q: &Recall,
        scope: &Scope,
        relevance: f32,
    ) -> Option<&'static str> {
        // EX-161: grader labels report quality but never decide delivery. A
        // learned operating point could become "reject everything" once a
        // project had enough negative grades, and full query-word coverage
        // could never match a long task text.
        let other_project = foreign(record, q, scope);
        let strong = scope.scope_type == "global_user" || other_project;
        // Another project's memory keeps its unchanged strict word rule below.
        if self.semantic && !other_project {
            let floor = if strong {
                FIXED_FLOORS.1
            } else {
                FIXED_FLOORS.0
            };
            return (!relevance.is_finite() || relevance < floor).then_some(if strong {
                "fixed_global_floor"
            } else {
                "fixed_floor"
            });
        }
        // Word overlap only (no embedding or reranker answered): the score is
        // on another scale, so keep the fixed bootstrap coverage rule.
        if !cold_matches(
            &q.query,
            &format!("{} {} {}", record.title, record.summary, record.content),
        ) {
            return Some("cold_start_single_token");
        }
        (!accepts(record, q, scope, CUTOFFS)).then_some(if strong {
            "global_foreign_coverage"
        } else {
            "cold_start_coverage"
        })
    }
}
/// Keeps the `MAX_ITEMS` best admitted candidates, preserving their order;
/// returns the rest.
pub(super) fn cap<T>(kept: &mut Vec<T>, score: impl Fn(&T) -> f32) -> Vec<T> {
    cap_to(kept, MAX_ITEMS, score)
}
/// Keeps the `limit` best, preserving their order; returns the rest.
pub(super) fn cap_to<T>(kept: &mut Vec<T>, limit: usize, score: impl Fn(&T) -> f32) -> Vec<T> {
    if kept.len() <= limit {
        return vec![];
    }
    let mut order = (0..kept.len()).collect::<Vec<_>>();
    order.sort_by(|a, b| score(&kept[*b]).total_cmp(&score(&kept[*a])));
    let keep = order[..limit].iter().copied().collect::<BTreeSet<_>>();
    let (mut best, mut rest) = (vec![], vec![]);
    for (i, value) in std::mem::take(kept).into_iter().enumerate() {
        if keep.contains(&i) {
            best.push(value)
        } else {
            rest.push(value)
        }
    }
    *kept = best;
    rest
}
pub fn retrieval_space(
    model_space: &Option<ModelSpace>,
    semantic: bool,
    reranking: Option<&Value>,
) -> Value {
    json!({"policy":"relevance/v2-coding-queries","semantic":semantic,"embedding_space":model_space,
        "rerank_active":reranking.map(|v| &v["active"]),
        "models":reranking.and_then(|v| v["attempts"].as_array()).map(|attempts|
            attempts.iter().filter(|v| v["state"]=="succeeded").map(|v|
                json!({"surface":v["surface"],"model":v["model"],"revision":v["model_revision"],"assignment":v["assignment_revision"]})).collect::<Vec<_>>())})
}
fn learned(pairs: &[(f32, bool)]) -> Option<(f32, f32)> {
    if pairs.len() < 100
        || pairs.iter().filter(|p| p.1).count() < 20
        || pairs.iter().filter(|p| !p.1).count() < 20
    {
        return None;
    }
    let project = fit(pairs, PRECISION_FLOOR).unwrap_or(f32::INFINITY);
    let global = fit(pairs, GLOBAL_PRECISION_FLOOR)
        .map(|v| v.max(project))
        .unwrap_or(f32::INFINITY);
    Some((project, global))
}
#[cfg(test)]
pub(super) async fn calibrated(
    a: &mut Access,
    _model_space: &Option<ModelSpace>,
    relevance_space: &Value,
) -> Result<Calibration> {
    calibrated_with_evidence(a, _model_space, relevance_space, diagnostics::enabled()).await
}
pub(super) async fn calibrated_with_evidence(
    a: &mut Access,
    _model_space: &Option<ModelSpace>,
    relevance_space: &Value,
    evidence_enabled: bool,
) -> Result<Calibration> {
    // EX-161 fixed the serving floors. The 30-day label fits are only
    // consumed by the optional evidence receipt.
    if !evidence_enabled {
        return Ok(Calibration {
            semantic: relevance_space["semantic"] == true,
            evidence: None,
        });
    }
    // Lexical coverage is model-independent; retain v1 observations of this
    // unchanged signal across provider changes. Relevance still requires the
    // FULL score space. Explicit votes win; implicit labels never calibrate.
    let rows: Vec<diagnostics::Label> = sqlx::query_as(
        "SELECT (item->>'automatic_score')::real, vote.signal='positive', jsonb_build_object('receipt',r.id,'at',r.created_at,'vote',vote.id,'recorded_at',vote.recorded_at,'source',vote.source,'model',vote.model_identity,'signal',vote.signal,'score',item->'automatic_score') FROM memory_retrieval_receipts r \
         CROSS JOIN LATERAL jsonb_array_elements(r.selection) item \
         JOIN LATERAL (SELECT f.signal,f.id,f.recorded_at,f.source,f.model_identity FROM memory_feedback_eligible f WHERE f.receipt_id=r.id AND f.item_id=item->>'id' \
         AND f.source IN ('explicit.v1','judged.v1') \
         ORDER BY (f.source='explicit.v1') DESC,f.recorded_at DESC,f.id DESC LIMIT 1) vote ON true \
         WHERE r.binding_id=$1 AND vote.signal IN ('positive','negative') AND item#>>'{automatic_score_space,signal}'=$2 AND r.created_at>now()-interval '30 days' \
         AND jsonb_typeof(item->'automatic_score')='number' ORDER BY r.created_at DESC LIMIT 10000")
        .bind(a.scope.binding_id).bind(SPACE).fetch_all(&mut *a.tx).await?;
    let pairs = rows.iter().map(|r| (r.0, r.1)).collect::<Vec<_>>();
    let learned_lexical = learned(&pairs);
    let relevance_rows: Vec<diagnostics::Label> = sqlx::query_as(
        "SELECT (item->>'relevance_score')::real,vote.signal='positive', jsonb_build_object('receipt',r.id,'at',r.created_at,'vote',vote.id,'recorded_at',vote.recorded_at,'source',vote.source,'model',vote.model_identity,'signal',vote.signal,'score',item->'relevance_score') FROM memory_retrieval_receipts r \
         CROSS JOIN LATERAL jsonb_array_elements(r.selection) item \
         JOIN LATERAL (SELECT f.signal,f.id,f.recorded_at,f.source,f.model_identity FROM memory_feedback_eligible f WHERE f.receipt_id=r.id AND f.item_id=item->>'id' \
         AND f.source IN ('explicit.v1','judged.v1') \
         ORDER BY (f.source='explicit.v1') DESC,f.recorded_at DESC,f.id DESC LIMIT 1) vote ON true \
         WHERE r.binding_id=$1 AND vote.signal IN ('positive','negative') AND item->'score_space'=$2 AND r.created_at>now()-interval '30 days' \
         AND jsonb_typeof(item->'relevance_score')='number' ORDER BY r.created_at DESC LIMIT 10000")
        .bind(a.scope.binding_id).bind(relevance_space).fetch_all(&mut *a.tx).await?;
    let relevance_pairs = relevance_rows
        .iter()
        .map(|r| (r.0, r.1))
        .collect::<Vec<_>>();
    let relevance = learned(&relevance_pairs);
    let cutoff: String = sqlx::query_scalar("SELECT now()::text")
        .fetch_one(&mut *a.tx)
        .await?;
    let evidence = json!({"label_cutoff":cutoff,"label_cutoff_semantics":"transaction_window_anchor_not_feedback_as_of",
            "feedback_as_of_cutoff":null,"window_days":30,"limit":10000,
            "active_signal":if relevance.is_some(){"relevance"}else{"lexical"},
            "lexical":diagnostics::fit_evidence(&rows,learned_lexical,&json!({"signal":SPACE,"policy":POLICY})),
            "relevance":diagnostics::fit_evidence(&relevance_rows,relevance,relevance_space),
            "cold_cutoffs":[CUTOFFS.0,CUTOFFS.1],"precision_targets":[PRECISION_FLOOR,GLOBAL_PRECISION_FLOOR]});
    Ok(Calibration {
        semantic: relevance_space["semantic"] == true,
        evidence: Some(evidence),
    })
}

pub fn score_space(_model_space: &Option<ModelSpace>) -> Value {
    json!({"signal":SPACE,"policy":POLICY})
}
pub fn cold_matches(query: &str, document: &str) -> bool {
    let q = tokens(query);
    !q.is_empty() && q.intersection(&tokens(document)).count() >= q.len().min(2)
}

pub fn accepts(record: &Record, q: &Recall, scope: &Scope, cutoffs: (f32, f32)) -> bool {
    let value = score(
        &q.query,
        &format!("{} {} {}", record.title, record.summary, record.content),
    );
    value
        >= if scope.scope_type == "global_user" || foreign(record, q, scope) {
            cutoffs.1
        } else {
            cutoffs.0
        }
}

/// Versioned ASCII token normalization shared with the client. Hashes are
/// exact chunk comparisons, not semantic summaries or recoverable text.
pub fn fingerprint(text: &str) -> Option<String> {
    let normalized = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ");
    (normalized.len() >= 24).then(|| {
        format!(
            "{:x}",
            Sha256::digest(format!("instruction-chunk/v1:{normalized}"))
        )
    })
}
pub fn duplicate(record: &Record, hashes: &[String]) -> bool {
    [&record.summary, &record.content]
        .into_iter()
        .any(|text| fingerprint(text).is_some_and(|h| hashes.contains(&h)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn admission_boundaries_and_distribution_shift_do_not_lower_precision_targets() {
        let mut pairs = vec![(0.9, true); 80];
        pairs.extend(vec![(0.2, false); 19]);
        assert!(learned(&pairs).is_none(), "99 observations are still cold");
        pairs.push((0.2, false));
        assert_eq!(learned(&pairs), Some((0.9, 0.9)));
        for positives in [19, 81] {
            let pairs = (0..100)
                .map(|n| {
                    if n < positives {
                        (0.9, true)
                    } else {
                        (0.2, false)
                    }
                })
                .collect::<Vec<_>>();
            assert!(learned(&pairs).is_none(), "both label classes need 20");
        }
        let shifted = (0..100).map(|n| (0.9, n < 20)).collect::<Vec<_>>();
        assert_eq!(learned(&shifted), Some((f32::INFINITY, f32::INFINITY)));
        // Repeated equal scores cannot separate positive and negative facts.
        let repeated = [(0.8, true), (0.8, false)].repeat(50);
        assert_eq!(learned(&repeated), Some((f32::INFINITY, f32::INFINITY)));
        assert!(fit(
            &[
                (f32::NAN, true),
                (f32::INFINITY, true),
                (0.9, false),
                (0.9, false)
            ],
            PRECISION_FLOOR
        )
        .is_none());
    }
    #[test]
    fn task_start_trusts_only_the_configured_reranker() {
        let unconfigured = json!({"applied":false,"attempts":[
            {"surface":"learned_rerank","state":"optional_or_unavailable"},
            {"surface":"rerank","state":"optional_or_unavailable"}]});
        let timed_out = json!({"applied":false,"attempts":[
            {"surface":"learned_rerank","state":"optional_or_unavailable"},
            {"surface":"rerank","state":"fallback","failure":{"class":"timeout"}}]});
        let unavailable = json!({"applied":false,"active":"deterministic"});
        // No reranking model: the fixed floors keep deciding.
        assert_eq!(reranker_state(false, None, false), Reranker::Absent);
        assert_eq!(
            reranker_state(true, Some(&unconfigured), false),
            Reranker::Absent
        );
        assert_eq!(Reranker::Absent.rejection(false), None);
        // It answered: only what it scored may be delivered.
        let scored = reranker_state(true, Some(&json!({"applied":true})), true);
        assert_eq!(scored, Reranker::Scored);
        assert_eq!(scored.rejection(true), None);
        assert_eq!(scored.rejection(false), Some("not_reranked"));
        // It is configured and silent: a timeout, an outage, or no time left
        // (no report at all). Nothing is delivered on similarity alone.
        for report in [Some(&timed_out), Some(&unavailable), None] {
            let failed = reranker_state(true, report, false);
            assert_eq!(failed, Reranker::Failed);
            assert_eq!(failed.rejection(false), Some("rerank_unavailable"));
        }
    }
    #[test]
    fn without_scores_only_close_matches_of_this_project_or_global_pass() {
        let failed = Reranker::Failed;
        assert!(failed.fallback(false, Some(FALLBACK_SIMILARITY), false));
        assert!(!failed.fallback(false, Some(FALLBACK_SIMILARITY - 0.01), false));
        assert!(
            !failed.fallback(false, Some(0.99), true),
            "another project's memory"
        );
        assert!(!failed.fallback(false, None, false), "no similarity");
        assert!(!failed.fallback(false, Some(f32::NAN), false));
        assert!(!failed.fallback(true, Some(FALLBACK_SIMILARITY), false));
        assert!(failed.fallback(true, Some(FALLBACK_GLOBAL_SIMILARITY), false));
        for other in [Reranker::Absent, Reranker::Scored] {
            assert!(!other.fallback(false, Some(0.99), false));
        }
        let mut kept = vec![0.7_f32, 0.9, 0.65, 0.8];
        let rest = cap_to(&mut kept, FALLBACK_ITEMS, |v| *v);
        assert_eq!((kept, rest), (vec![0.9, 0.8], vec![0.7, 0.65]));
    }

    #[test]
    fn reranked_task_start_floors_follow_the_operating_point() {
        let point = 0.75;
        // Project memory: 0.55 alone, 0.49 when similarity agrees.
        assert_eq!(reranked_rejection(false, 0.56, None, point), None);
        assert_eq!(
            reranked_rejection(false, 0.54, Some(0.49), point),
            Some("fixed_floor")
        );
        assert_eq!(reranked_rejection(false, 0.50, Some(0.50), point), None);
        assert_eq!(
            reranked_rejection(false, 0.48, Some(0.52), point),
            Some("fixed_floor")
        );
        assert_eq!(reranked_rejection(false, 0.41, Some(0.54), point), None);
        assert_eq!(
            reranked_rejection(false, 0.39, Some(0.90), point),
            Some("fixed_floor")
        );
        // Global memory: 0.60, and similarity does not lower it.
        assert_eq!(reranked_rejection(true, 0.61, None, point), None);
        assert_eq!(
            reranked_rejection(true, 0.59, Some(0.9), point),
            Some("fixed_global_floor")
        );
        assert_eq!(
            reranked_rejection(false, f32::NAN, Some(0.9), point),
            Some("fixed_floor")
        );
        // Another model's scale moves the floors with its operating point.
        assert_eq!(
            reranked_rejection(false, 0.56, None, 0.9),
            Some("fixed_floor")
        );
        let floors = reranked_floors(Some(point)).unwrap();
        assert!((floors[0] - 0.55).abs() < 1e-6 && (floors[1] - 0.49).abs() < 1e-6);
        assert!((floors[2] - 0.60).abs() < 1e-6);
        assert_eq!(reranked_floors(None), None);
    }
    #[test]
    fn shortlist_alternates_similarity_and_fusion() {
        let semantic = vec![
            ("s1".to_string(), 0.9),
            ("f2".to_string(), 0.8),
            ("s3".to_string(), 0.7),
        ];
        let fusion = ["f1", "f2", "f3", "s1", "s3"].map(String::from);
        let place = shortlist(&semantic, &fusion);
        let mut order = fusion.to_vec();
        order.sort_by_key(|id| place[id]);
        assert_eq!(order, ["s1", "f1", "f2", "s3", "f3"]);
    }
    #[test]
    fn asked_rerank_window_alternates_similarity_and_fusion() {
        use identifiers::MemoryIdentifierMatch::{Exact, Neutral};
        let ranked = |id: &str| Ranked {
            id: id.into(),
            revision: 1,
            candidate: false,
            lexical: 0.0,
            semantic: None,
            rerank: None,
            score: 0.0,
        };
        // Fusion order (identifier matches already first): x, f1..f3, then the
        // most similar memory s1 far behind.
        let scores: Vec<_> = ["x", "f1", "f2", "f3", "s1"].map(ranked).into();
        let semantic = vec![("s1".to_string(), 0.9), ("f3".to_string(), 0.8)];
        let mut relations: std::collections::HashMap<_, _> =
            scores.iter().map(|s| (s.id.clone(), Neutral)).collect();
        relations.insert("x".into(), Exact);
        let ids = |hook| -> Vec<String> {
            rerank_window(&scores, &semantic, &relations, hook)
                .into_iter()
                .map(|(id, _)| id)
                .collect()
        };
        assert_eq!(ids(false), ["x", "s1", "f3", "f1", "f2"]);
        // A task start's scores are already in window order.
        assert_eq!(ids(true), ["x", "f1", "f2", "f3", "s1"]);
        // Every candidate appears once, with its revision.
        let window = rerank_window(&scores, &semantic, &relations, false);
        assert_eq!(window.len(), scores.len());
        assert!(window.iter().all(|(_, r)| *r == 1));
    }
    #[test]
    fn cap_keeps_the_best_three_in_their_original_order() {
        let mut kept = vec![0.6, 0.9, 0.5, 0.8, 0.7];
        let rest = cap(&mut kept, |v| *v);
        assert_eq!(kept, vec![0.9, 0.8, 0.7]);
        assert_eq!(rest, vec![0.6, 0.5]);
        let mut few = vec![0.5, 0.9];
        assert!(cap(&mut few, |v| *v).is_empty());
        assert_eq!(few, vec![0.5, 0.9]);
    }

    #[test]
    fn steady_state_abstains_when_no_score_separates_relevance() {
        let mut pairs = vec![(0.9, true); 20];
        pairs.extend(vec![(0.9, false); 79]);
        assert!(learned(&pairs).is_none());
        pairs.push((0.9, false));
        let fitted = learned(&pairs).expect("100 labels including both classes");
        assert_eq!(fitted, (f32::INFINITY, f32::INFINITY));
        assert_eq!(PRECISION_FLOOR, 0.8);
        assert_eq!(GLOBAL_PRECISION_FLOOR, 0.95);
        // Context-enriched queries must not silently reset this to cold start.
        let q = Recall {
            query_source: Some("work_context".into()),
            ..Default::default()
        };
        assert_eq!(trigger(&q, true), Some("skip"));
        assert_eq!(skip_reason(&q, true), Some("boundary_only_policy"));
        assert!(skip_reason(&q, false).is_none());
    }

    #[test]
    fn independently_labelled_model_space_preserves_semantic_matches() {
        let mut pairs = vec![(0.95, true); 40];
        pairs.extend(vec![(0.8, true); 40]);
        pairs.extend(vec![(0.85, false); 20]);
        assert_eq!(learned(&pairs), Some((0.8, 0.95)));
        assert!(learned(&pairs[..60]).is_none());
        let first = ModelSpace {
            model: "fixture".into(),
            revision: "v1".into(),
            dimensions: 3,
            normalization: "unit".into(),
            query_encoding: "query".into(),
            document_encoding: "document".into(),
            assignment_revision: 1,
        };
        let mut next = first.clone();
        next.assignment_revision += 1;
        assert_ne!(
            retrieval_space(&Some(first), true, None),
            retrieval_space(&Some(next), true, None)
        );
        assert_ne!(
            retrieval_space(&None, true, None),
            retrieval_space(&None, false, None)
        );
    }
    #[test]
    fn calibrated_precision_and_global_operating_points() {
        assert!(cutoff(false).is_finite());
        assert!(cutoff(true).is_finite() && cutoff(true) > cutoff(false));
        assert!(fit(&[(1.0, true); 4], 0.8).is_none());
        assert!(fit(&[(1.0, true), (1.0, true), (1.0, false), (1.0, false)], 0.8).is_none());
        assert_eq!(
            fingerprint("Keep database backups encrypted."),
            fingerprint("KEEP database backups encrypted")
        );
    }
}
