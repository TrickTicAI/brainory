use super::*;
use memory_protocol::memory::providers::generation::{Mode as GenerationMode, Request};
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fact {
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge: Option<memory_protocol::memory::formation::Knowledge>,
}
/// The Writer's answer, read fact by fact: one fact that fails a check must
/// not take the session's other facts with it (EX-183).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    facts: Vec<Value>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Quality {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_lesson: Option<copies::Compared>,
    /// EX-214: the offered memory whose value this fact changes. Only a
    /// comparison: the correction judge must confirm it before anything is
    /// replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes_lesson: Option<Target>,
    pub verdict: Verdict,
    pub score: f64,
    #[serde(default)]
    pub reason: String,
    /// EX-228: the lesson is stated in one of the owner's own messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_words: Option<bool>,
    /// EX-228: the Judge's one reason not to save it (Cognee's three), or
    /// None when it found none or gave no answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection: Option<Rejection>,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Rejection {
    AlreadyKnown,
    NotLasting,
    NotSupported,
}
impl Rejection {
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::AlreadyKnown => "judge_rejected_already_known",
            Self::NotLasting => "judge_rejected_not_lasting",
            Self::NotSupported => "judge_rejected_not_supported",
        }
    }
}
impl Quality {
    /// EX-228: the Judge answered the reasons questions. Cognee's rule then
    /// decides: a fact is rejected only for one of the three reasons, with
    /// no score floor. Older votes keep the score rule.
    pub(super) fn reasons(&self) -> bool {
        self.owner_words.is_some() || self.rejection.is_some()
    }
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Verdict {
    Approve,
    Reject,
    Unsure,
}

/// Why one fact of the Writer's answer cannot be kept, as a fixed code, or None.
pub(super) fn problem(fact: &Fact) -> Option<&'static str> {
    if fact.title.trim().is_empty() || fact.title.len() > 500 {
        return Some("title");
    }
    if fact.content.trim().is_empty() || fact.content.len() > 8192 {
        return Some("content");
    }
    if fact.summary.as_ref().is_some_and(|s| s.len() > 2000) {
        return Some("summary");
    }
    if fact.tags.len() > 20 || fact.tags.iter().any(|s| s.len() > 100) {
        return Some("tags");
    }
    if fact
        .kind
        .as_deref()
        .is_some_and(|k| !["semantic", "procedural"].contains(&k))
    {
        return Some("kind");
    }
    if fact.knowledge.as_ref().is_some_and(|k| !k.valid()) {
        return Some("knowledge");
    }
    match serde_json::to_string(fact) {
        Ok(text) if domain::raw_secret_signal(&text).is_none() => None,
        _ => Some("secret"),
    }
}

/// The Writer's facts that pass every check and how many of the returned
/// facts were not kept. Since EX-202 every valid fact is kept: the Writer
/// reads whole conversations and was losing lessons to a cap of three. Until EX-183 one fact that failed a
/// check refused the whole answer and failed the capture job permanently, so
/// every other fact of the session was lost. A fact that fails is now dropped
/// and counted, like a fact whose quote is not in the source. An answer that
/// is not a list of facts, or holds more than 32, is still refused.
pub(super) fn facts(reply: Value) -> jobs::Result<(Vec<Fact>, usize)> {
    // The provider envelope is checked by its adapter; this leaf owns the mode.
    let output: Output =
        serde_json::from_value(reply.get("output").cloned().ok_or(jobs::Error::Invalid)?)?;
    if output.facts.len() > 32 {
        return Err(jobs::Error::Invalid);
    }
    let returned = output.facts.len();
    let kept: Vec<Fact> = output
        .facts
        .into_iter()
        .filter_map(|value| serde_json::from_value::<Fact>(value).ok())
        .filter(|fact| problem(fact).is_none())
        .collect();
    let dropped = returned - kept.len();
    Ok((kept, dropped))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Score {
    id: String,
    score: f64,
    reason: String,
    #[serde(default)]
    owner_words: Option<bool>,
    #[serde(default)]
    rejection: Option<String>,
}
fn scores(reply: Value) -> jobs::Result<Vec<Score>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Output {
        results: Vec<Score>,
    }
    let output: Output =
        serde_json::from_value(reply.get("output").cloned().ok_or(jobs::Error::Invalid)?)?;
    Ok(output.results)
}
fn vote(q: &Score) -> jobs::Result<Quality> {
    if !q.score.is_finite()
        || !(0.0..=1.0).contains(&q.score)
        || q.reason.chars().count() > 200
        || domain::raw_secret_signal(&q.reason).is_some()
    {
        return Err(jobs::Error::Invalid);
    }
    Ok(Quality {
        same_lesson: None,
        changes_lesson: None,
        verdict: if q.score >= 0.70 {
            Verdict::Approve
        } else if q.score < 0.30 {
            Verdict::Reject
        } else {
            Verdict::Unsure
        },
        score: q.score,
        reason: q.reason.clone(),
        owner_words: q.owner_words,
        rejection: match q.rejection.as_deref() {
            None | Some("") => None,
            Some("already_known") => Some(Rejection::AlreadyKnown),
            Some("not_lasting") => Some(Rejection::NotLasting),
            Some("not_supported") => Some(Rejection::NotSupported),
            Some(_) => return Err(jobs::Error::Invalid),
        },
    })
}
/// One vote on the single candidate "fact" (the agent-write judge).
pub(super) fn quality(reply: Value) -> jobs::Result<Quality> {
    let results = scores(reply)?;
    let [q] = results.as_slice() else {
        return Err(jobs::Error::Invalid);
    };
    if q.id != "fact" {
        return Err(jobs::Error::Invalid);
    }
    vote(q)
}
/// EX-202: one vote for each of a Writer run's facts, from one Judge call.
/// `ordinals` are the facts the call scored, as ids "fact-<ordinal>"; every
/// one must be answered exactly once and nothing else.
pub(super) fn qualities(reply: Value, ordinals: &[usize]) -> jobs::Result<Vec<(usize, Quality)>> {
    let results = scores(reply)?;
    if results.len() != ordinals.len() {
        return Err(jobs::Error::Invalid);
    }
    ordinals
        .iter()
        .map(|&ordinal| {
            let id = candidate_id(ordinal);
            let mut found = results.iter().filter(|q| q.id == id);
            match (found.next(), found.next()) {
                (Some(q), None) => Ok((ordinal, vote(q)?)),
                _ => Err(jobs::Error::Invalid),
            }
        })
        .collect()
}
pub(super) fn candidate_id(ordinal: usize) -> String {
    format!("fact-{ordinal}")
}
/// EX-14: the correction judge's vote on one replacement.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Correction {
    pub relationship: String,
    pub score: f64,
    #[serde(default)]
    pub reason: String,
}
/// The request id of the `index`-th of `count` compared memories. One
/// comparison keeps the id every earlier request used.
pub(super) fn correction_id(index: usize, count: usize) -> String {
    if count == 1 {
        "fact".into()
    } else {
        format!("fact-{index}")
    }
}
/// One vote per compared memory, in request order.
pub(super) fn corrections(reply: Value, count: usize) -> jobs::Result<Vec<Correction>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Output {
        results: Vec<Score>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Score {
        id: String,
        score: f64,
        reason: String,
        relationship: String,
    }
    let output: Output =
        serde_json::from_value(reply.get("output").cloned().ok_or(jobs::Error::Invalid)?)?;
    if count == 0 || output.results.len() != count {
        return Err(jobs::Error::Invalid);
    }
    let mut votes = vec![];
    for index in 0..count {
        let id = correction_id(index, count);
        let mut found = output.results.iter().filter(|c| c.id == id);
        let (Some(c), None) = (found.next(), found.next()) else {
            return Err(jobs::Error::Invalid);
        };
        if !c.score.is_finite()
            || !(0.0..=1.0).contains(&c.score)
            || ![
                "contradicts",
                "refines",
                "equivalent",
                "resolves",
                "supersedes",
                "unrelated",
                "unsure",
            ]
            .contains(&c.relationship.as_str())
            || c.reason.chars().count() > 200
            || domain::raw_secret_signal(&c.reason).is_some()
        {
            return Err(jobs::Error::Invalid);
        }
        votes.push(Correction {
            relationship: c.relationship.clone(),
            score: c.score,
            reason: c.reason.clone(),
        });
    }
    Ok(votes)
}
pub(super) fn prompt(snapshot: &source::Snapshot, reflection: bool) -> Value {
    let (mode, evidence) = if reflection {
        (
            GenerationMode::Reflection,
            json!({"items":snapshot.evidence.iter().map(|e|json!({
                "id":e.reference.id,"source":e.reference,"title":e.title,"content":e.content
            })).collect::<Vec<_>>(),"applicability":snapshot.applicability,"sensitivity":snapshot.sensitivity}),
        )
    } else {
        (GenerationMode::Distill, json!(snapshot))
    };
    json!(Request::new(mode, evidence))
}
/// EX-228: the second source reads the same conversation part, one owner
/// message at a time. Its facts carry this tag so they can be told apart.
pub(super) const GUIDANCE_TAG: &str = "owner-guidance";
pub(super) fn guidance_prompt(snapshot: &source::Snapshot) -> Value {
    json!(Request::new(GenerationMode::Guidance, json!(snapshot)))
}
/// EX-202: one Judge request for every fact of a Writer run that needs a
/// vote. The session evidence is sent once, beside the candidates, instead
/// of once per fact.
pub(super) fn quality_prompt(
    snapshot: &source::Snapshot,
    facts: &[(usize, &Fact)],
    reflection: bool,
) -> Value {
    let mode = if reflection {
        GenerationMode::ReflectionQuality
    } else {
        GenerationMode::Quality
    };
    let candidates: Vec<Value> = facts
        .iter()
        .map(|(ordinal, fact)| {
            let mut candidate = json!(fact);
            candidate["id"] = json!(candidate_id(*ordinal));
            candidate
        })
        .collect();
    json!(Request::new(
        mode,
        json!({"candidates":candidates,"source_evidence":snapshot,"counterexamples":crate::memory::quality::criteria::memory_audit_negative_examples(),"rejection_rules":crate::memory::quality::criteria::MEMORY_AUDIT_REJECTION_RULES})
    ))
}
pub(super) fn narration(f: &Fact) -> bool {
    f.title
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("consolidated: working-set handoff")
        || f.content
            .trim_start()
            .to_ascii_lowercase()
            .starts_with("summary:")
}
