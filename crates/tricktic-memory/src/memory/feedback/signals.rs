use super::*;
use std::collections::BTreeSet;

/// The synthetic caller class a request named, as stored on its receipt.
pub(super) fn traffic(source: Option<&str>) -> Option<&'static str> {
    match source? {
        "probe" => Some("probe"),
        "internal" => Some("internal"),
        "setup" => Some("setup"),
        "replay" | "recall_test" => Some("replay"),
        _ => None,
    }
}
/// Metrix's internal-prompt detector, including callers without a captured
/// session. Caller-supplied traffic labels can only exclude learning.
pub(super) fn excluded_query(query: &str, source: Option<&str>) -> bool {
    if source
        .is_some_and(|s| matches!(s, "internal" | "probe" | "setup" | "replay" | "recall_test"))
    {
        return true;
    }
    let query = query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    [
        "you are a strict quality judge for an ai agent's long-term memory",
        "you are an independent audit judge for memory items",
        "you are the entity extraction pass for an ai agent's long-term memory",
        "you are the sleep-time memory reflection pass",
        "you are the memory usefulness judge",
        "you distill an ai agent's episodic working-set handoff",
        "emitting each fact ask: \"would a future agent search for this?\"",
        "summarize this crm call transcript",
    ]
    .iter()
    .any(|prefix| query.starts_with(prefix))
}

/// Metrix implicit-v2: only evidence produced after injection, never the recall
/// query or the injected text. Zero means no observed lexical evidence.
pub fn implicit_score(title: &str, summary: &str, content: &str, evidence: &str) -> f64 {
    fn normalize(s: &str) -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    ' '
                }
            })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }
    const STOP: &[&str] = &[
        "about", "after", "also", "because", "before", "being", "could", "from", "have", "into",
        "memory", "should", "that", "their", "there", "these", "this", "when", "where", "with",
        "would", "your",
    ];
    let e = normalize(evidence);
    let title = normalize(title);
    if title.len() >= 8 && e.contains(&title) {
        return 0.35;
    }
    let mut terms = BTreeSet::new();
    for text in [&title, summary, content] {
        for term in normalize(text)
            .split_whitespace()
            .filter(|v| v.len() >= 4 && !STOP.contains(v))
        {
            if terms.len() < 40 {
                terms.insert(term.to_owned());
            }
        }
    }
    if terms.iter().filter(|v| e.contains(v.as_str())).count() >= 2 {
        0.25
    } else {
        0.0
    }
}

/// Why an observation has no judge request although grading is on: another grade
/// covers the memory. `quality/missing_grades.sql` reads this reason.
const NOT_DUE: &str = "grade_not_due";

pub(in crate::memory) async fn handoff(
    a: &mut Access,
    handoff: Uuid,
    session: Option<Uuid>,
) -> Result<()> {
    let Some(session) = session else {
        return Ok(());
    };
    a.learning()?;
    let evidence:Option<Value>=sqlx::query_scalar("SELECT h.payload->'handoff' FROM memory_capture_handoffs h JOIN memory_capture_sources s ON s.id=h.source_id WHERE h.id=$1 AND s.binding_id=$2 AND s.actor_id=$3 AND s.session_id=$4 AND h.phase='final' AND h.payload IS NOT NULL AND NOT s.erased AND NOT s.excluded AND NOT s.internal AND NOT EXISTS(SELECT 1 FROM memory_capture_sources other WHERE other.binding_id=s.binding_id AND other.session_id=s.session_id AND (other.erased OR other.excluded OR other.internal))")
        .bind(handoff).bind(a.scope.binding_id).bind(a.scope.actor_id).bind(session).fetch_optional(&mut *a.tx).await?;
    let Some(evidence) = evidence else {
        return Ok(());
    };
    let text = format!(
        "{} {} {}",
        outcome_summary(evidence["summary"].as_str().unwrap_or("")),
        evidence["files_touched"],
        evidence["commands_run"]
    );
    // Serialize the cap across project/global final spans for the same actor.
    let locked: bool =
        sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1,540054))")
            .bind(format!(
                "{}:{}:{}",
                a.scope.tenant_id, a.scope.actor_id, session
            ))
            .fetch_one(&mut *a.tx)
            .await?;
    if !locked {
        return Err(Error::Conflict);
    }
    // Access also holds the project binding's write lock.
    // Choose one exact receipt per memory, including across Stop/teardown spans;
    // the cap applies to the whole session rather than each handoff separately.
    let grade = super::admit_automatic_grading(&mut a.tx).await?;
    let observed: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_feedback q JOIN memory_capture_handoffs h ON h.id=q.handoff_id JOIN memory_capture_sources s ON s.id=h.source_id JOIN memory_facade_bindings b ON b.id=s.binding_id WHERE q.source='implicit.v2' AND b.account_id=$1 AND s.actor_id=$2 AND s.session_id=$3")
        .bind(a.scope.tenant_id).bind(a.scope.actor_id).bind(session).fetch_one(&mut *a.tx).await?;
    let remaining = (200 - observed).max(0);
    // The session's own deliveries, and the global ones composed with them: a
    // host session has another id in the global scope (EX-300). Those only
    // join while grading is on and their grade is due, after the session's own.
    let rows: Vec<(Uuid, String, i64, Uuid, bool, bool)> = sqlx::query_as(
        "WITH own AS MATERIALIZED (
           SELECT id,composition_id FROM memory_retrieval_receipts WHERE binding_id=$2 AND actor_id=$3 AND session_id=$4
         ), delivered AS (
           SELECT r.id,false AS linked FROM memory_retrieval_receipts r WHERE r.actor_id=$3 AND r.session_id=$4
            AND (r.binding_id=$2 OR EXISTS(SELECT 1 FROM memory_facade_bindings g JOIN memory_facade_bindings p ON p.id=$2
              WHERE g.id=r.binding_id AND p.scope_type='project' AND g.account_id=p.account_id AND g.scope_type='global_user'))
           UNION ALL
           SELECT DISTINCT r.id,true FROM own JOIN memory_retrieval_receipts r ON r.composition_id=own.composition_id
            WHERE $6 AND r.binding_id<>$2 AND r.actor_id=$3 AND r.session_id IS DISTINCT FROM $4
             AND $4 IN (SELECT x.session_id FROM memory_receipt_sessions(r) x)
         ), picked AS (
           SELECT DISTINCT ON (x->>'id') r.id,r.binding_id,x->>'id' AS item,(x->>'revision')::bigint AS revision,r.created_at,d.linked
           FROM delivered d JOIN memory_retrieval_receipts r ON r.id=d.id
           CROSS JOIN LATERAL jsonb_array_elements(memory_output_items(r)) x
           JOIN memory_capture_handoffs h ON h.id=$1
           WHERE r.purpose='recall' AND r.learning_allowed AND NOT r.withheld AND NOT r.invalidated
            AND r.created_at<h.created_at AND coalesce((x->>'candidate')::boolean,false)=false
            AND NOT EXISTS(SELECT 1 FROM memory_feedback q
              JOIN memory_capture_handoffs prior ON prior.id=q.handoff_id
              JOIN memory_capture_sources src ON src.id=prior.source_id
              JOIN memory_retrieval_receipts prior_receipt ON prior_receipt.id=q.receipt_id
              WHERE q.source='implicit.v2' AND prior_receipt.binding_id=r.binding_id AND src.actor_id=r.actor_id
               AND src.session_id=$4 AND q.item_id=x->>'id')
           ORDER BY x->>'id',d.linked,r.created_at DESC,r.id
         ), graded AS (
           SELECT picked.*,$6 AND memory_grade_due($7,item,revision) AS due FROM picked
         )
         SELECT id,item,revision,binding_id,due,linked FROM graded WHERE due OR NOT linked
         ORDER BY linked,created_at DESC,id,item LIMIT $5",
    )
    .bind(handoff)
    .bind(a.scope.binding_id)
    .bind(a.scope.actor_id)
    .bind(session)
    .bind(remaining)
    .bind(grade)
    .bind(a.scope.tenant_id)
    .fetch_all(&mut *a.tx)
    .await?;
    let mut changed = BTreeSet::new();
    for (receipt, item, revision, binding, mut due, linked) in rows {
        let record: Record = if binding != a.scope.binding_id {
            match super::global::item(&mut a.tx, &a.scope, receipt, &item, revision).await {
                Ok((_, v)) => {
                    // Another project may have asked for this grade since the
                    // query above. The global binding is locked from here on, so
                    // a new statement sees every committed request.
                    if grade {
                        due = sqlx::query_scalar("SELECT memory_grade_due($1,$2,$3)")
                            .bind(a.scope.tenant_id)
                            .bind(&item)
                            .bind(revision)
                            .fetch_one(&mut *a.tx)
                            .await?;
                    }
                    if linked && !due {
                        continue;
                    }
                    v.record
                }
                Err(Error::Denied | Error::NotFound | Error::Conflict) => continue,
                Err(e) => return Err(e),
            }
        } else {
            let row = match a.stored(&item).await {
                Ok(v) => v,
                Err(Error::NotFound) => continue,
                Err(e) => return Err(e),
            };
            if row.revision != revision || row.recorded_until.is_some() {
                continue;
            }
            let record: Record = serde_json::from_value(row.payload)?;
            a.authorize_record(&record)?;
            record
        };
        let score = implicit_score(&record.title, &record.summary, &record.content, &text);
        sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id,handoff_id,reason) VALUES($1,$2,$3,$4,$5,$6,'implicit.v2',$7,$8,$9,$10,$11) ON CONFLICT DO NOTHING")
            .bind(Uuid::new_v4()).bind(binding).bind(a.scope.tenant_id).bind(receipt).bind(&item).bind(revision).bind(if score>0.0{"positive"}else{"unknown"}).bind(score).bind(a.scope.actor_id).bind(handoff).bind((grade && !due).then_some(NOT_DUE)).execute(&mut *a.tx).await?;
        if due {
            sqlx::query("INSERT INTO memory_feedback_judge_queue(handoff_id,receipt_id,item_id,item_revision,binding_id) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING")
                .bind(handoff).bind(receipt).bind(item).bind(revision).bind(a.scope.binding_id).execute(&mut *a.tx).await?;
        }
        if binding != a.scope.binding_id {
            changed.insert(binding);
        }
    }
    if !changed.is_empty() {
        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=ANY($1)")
            .bind(changed.into_iter().collect::<Vec<_>>()).execute(&mut *a.tx).await?;
    }
    Ok(())
}

/// Older collectors appended the initiating prompt. Never count that suffix as
/// an observed outcome, including multiline prompt text.
pub(in crate::memory) fn outcome_summary(summary: &str) -> &str {
    let mut outcome = summary;
    for (prefix, boundary) in [
        ("Asked:", "\nAsked:"),
        ("Earlier user:", "\nEarlier user:"),
        ("Earlier assistant:", "\nEarlier assistant:"),
    ] {
        if outcome.starts_with(prefix) {
            return "";
        }
        if let Some((before, _)) = outcome.split_once(boundary) {
            outcome = before;
        }
    }
    outcome
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prompts_cannot_supply_implicit_evidence() {
        assert!(excluded_query(
            "  You are the memory   usefulness judge: synthetic",
            None
        ));
        assert!(excluded_query("synthetic", Some("probe")));
        assert!(!excluded_query(
            "Repair the memory usefulness judge",
            Some("first_prompt")
        ));
        let echo = "Result: Ran tests.\nAsked: exact fixture lesson\nuse isolated hosts";
        assert_eq!(
            implicit_score("exact fixture lesson", "", "", outcome_summary(echo)),
            0.0
        );
        assert_eq!(outcome_summary("Asked: fixture lesson"), "");
        assert_eq!(outcome_summary("Earlier assistant: stale finding"), "");
        assert_eq!(
            outcome_summary("Result: Done.\nEarlier assistant: prior finding\nAsked: request"),
            "Result: Done."
        );
        assert_eq!(
            implicit_score(
                "exact fixture lesson",
                "",
                "",
                outcome_summary("Result: Applied exact fixture lesson.")
            ),
            0.35
        );
    }
}
