//! Conservative deterministic evidence checks, not a semantic contradiction judge.
use super::*;
use std::collections::HashSet;

/// Server-derived maintenance state, overwritten from SQL at hydration. This
/// withholds current guidance; it does not establish an alternative truth.
/// Historical queries intentionally do not inherit today's maintenance flags.
pub(super) fn contradicted(record: &Record) -> bool {
    record
        .extensions
        .get("staleness_flag")
        .and_then(Value::as_str)
        == Some("contradicted")
}

fn terms(text: &str) -> HashSet<String> {
    super::query::tokens(text)
        .into_iter()
        .filter(|t| {
            ![
                "the",
                "and",
                "for",
                "with",
                "this",
                "that",
                "what",
                "how",
                "does",
                "are",
                "can",
                "our",
                "from",
                "should",
                "please",
                "about",
                "into",
                "when",
                "where",
                "which",
                "have",
                "has",
                "to",
                "of",
                "is",
                "in",
                "on",
                "it",
                "do",
                "we",
                "an",
                "be",
                "check",
                "checks",
                "everything",
                "help",
                "fix",
                "repair",
                "use",
                "uses",
                "getting",
                "get",
                "new",
                "owner",
                "project",
                "want",
                "need",
                "would",
                "was",
            ]
            .contains(&t.as_str())
        })
        .collect()
}
fn content(r: &Record) -> String {
    format!("{} {} {}", r.title, r.summary, r.content)
}

/// A narrow declaration grammar, not natural-language entailment. A mention of
/// "supersedes" (including a denial or quotation) cannot erase another source.
/// Unrecognized or qualified declarations retain the competing evidence.
fn declares_correction(r: &Record) -> bool {
    // A concise title must not override a withdrawal or uncertainty elsewhere
    // in the same record. Only these explicit deployment-only caveats are
    // exempt: they qualify rollout, not the correction assertion. Other prose
    // outside the supported grammar conservatively retains competing sources.
    let ambiguous = [&r.title, &r.summary, &r.content].iter().any(|field| {
        field.to_lowercase().split(['.', '\n']).any(|sentence| {
            let sentence = sentence.trim();
            if matches!(
                sentence,
                "deployment is unverified"
                    | "deployment is unknown"
                    | "deployment remains unverified"
                    | "deployment remains unknown"
                    | "no deployment receipt is supplied"
            ) {
                return false;
            }
            sentence.contains(['?', '"', '\'', '`'])
                || super::query::tokens(sentence).iter().any(|word| {
                    [
                        "no",
                        "not",
                        "neither",
                        "nor",
                        "never",
                        "cannot",
                        "without",
                        "may",
                        "might",
                        "could",
                        "would",
                        "should",
                        "if",
                        "whether",
                        "perhaps",
                        "possible",
                        "possibly",
                        "uncertain",
                        "unconfirmed",
                        "unverified",
                        "pending",
                        "proposed",
                        "draft",
                        "withdrawn",
                        "example",
                        "hypothetical",
                    ]
                    .contains(&word.as_str())
                })
        })
    });
    if ambiguous {
        return false;
    }
    [&r.title, &r.summary, &r.content].iter().any(|field| {
        let field = field.trim().to_lowercase();
        let Some((label, assertion)) = field.split_once(':') else {
            return false;
        };
        if !matches!(label, "correction" | "superseding owner decision")
            || assertion.trim().is_empty()
        {
            return false;
        }
        true
    })
}

/// Can this memory suppress another one by what it says?
pub(super) fn corrects(r: &Record) -> bool {
    // Text alone cannot acquire authority to suppress another fact.
    ["owner", "trusted_system"].contains(&r.source_authority.as_str())
        && r.review_status == "approved"
        && r.instruction_risk == "none"
        && declares_correction(r)
}

/// A statement explicitly recording a correction is kept with its provenance.
/// Competing same-authority statements sharing its topic are withheld, not
/// relabeled, archived or promoted. No new truth is inferred from graph edges.
pub(super) fn superseded(
    selected: &[Ranked],
    records: &[(Record, Option<f32>)],
) -> HashSet<String> {
    let mut excluded = HashSet::new();
    for s in selected {
        let Some((new, _)) = records.iter().find(|(r, _)| r.id == s.id) else {
            continue;
        };
        if !corrects(new) {
            continue;
        }
        let text = content(new).to_lowercase();
        let nt = terms(&text);
        for other in selected.iter().filter(|o| o.id != s.id) {
            let Some((old, _)) = records.iter().find(|(r, _)| r.id == other.id) else {
                continue;
            };
            if old.trust_tier != new.trust_tier
                || old.source_authority != new.source_authority
                || old.applicability != new.applicability
                || old.created_by_actor_id != new.created_by_actor_id
            {
                continue;
            }
            // Topic overlap cannot order two competing corrections. Keep both
            // rather than allow mutual exclusion to erase the whole conflict.
            if declares_correction(old) {
                continue;
            }
            let ot = terms(&content(old));
            let shared = ot.intersection(&nt).count();
            if ot.len() >= 4 && shared >= 3 && shared * 3 >= ot.len() {
                excluded.insert(old.id.clone());
            }
        }
    }
    excluded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranked(r: &Record) -> Ranked {
        Ranked {
            id: r.id.clone(),
            revision: r.revision,
            candidate: false,
            lexical: 1.0,
            semantic: None,
            rerank: None,
            score: 1.0,
        }
    }

    #[test]
    fn correction_cannot_cross_authority_or_applicability() {
        let mut old = crate::memory::domain::tests::record();
        old.title = "Northwind backups are retained for thirty days".into();
        old.summary.clear();
        old.content.clear();
        let mut new = old.clone();
        new.id = "correction".into();
        new.title =
            "Superseding owner decision: Northwind backups are retained for seven days".into();
        let selected = vec![ranked(&old), ranked(&new)];
        let excluded = |new: Record| superseded(&selected, &[(old.clone(), None), (new, None)]);
        assert!(excluded(new.clone()).contains(&old.id));
        new.source_authority = "external".into();
        assert!(excluded(new.clone()).is_empty());
        new.source_authority = old.source_authority.clone();
        new.applicability = Applicability::OwnerPreference;
        assert!(excluded(new.clone()).is_empty());
        new.applicability = old.applicability.clone();
        new.created_by_actor_id = Some("another-owner".into());
        assert!(excluded(new).is_empty());
    }

    #[test]
    fn ambiguous_correction_mentions_cannot_suppress_evidence() {
        let mut old = crate::memory::domain::tests::record();
        old.title = "Northwind backups are retained for thirty days".into();
        old.summary.clear();
        old.content.clear();
        for prefix in [
            "Neither supersedes the other:",
            "No evidence this supersedes the other:",
            "Whether this supersedes the other:",
            "Not a correction:",
            "Example correction:",
            "\"Correction:",
            "Correction: perhaps",
            "Correction: may",
            "Correction: not",
            "Correction: is it true that",
        ] {
            let mut other = old.clone();
            other.id = "other".into();
            let question = if prefix.ends_with("that") { "?" } else { "." };
            other.summary =
                format!("{prefix} Northwind backups are retained for seven days{question}");
            let selected = vec![ranked(&old), ranked(&other)];
            assert!(
                superseded(&selected, &[(old.clone(), None), (other, None)]).is_empty(),
                "{prefix}"
            );
        }
    }

    #[test]
    fn competing_correction_declarations_cannot_erase_each_other() {
        let mut first = crate::memory::domain::tests::record();
        first.title = "Correction: Northwind backups are retained for thirty days.".into();
        first.summary.clear();
        first.content.clear();
        let mut second = first.clone();
        second.id = "second".into();
        second.title = "Correction: Northwind backups are retained for seven days.".into();
        let selected = vec![ranked(&first), ranked(&second)];
        assert!(superseded(&selected, &[(first, None), (second, None)]).is_empty());
    }

    #[test]
    fn correction_qualification_in_another_field_is_not_lost() {
        let mut r = crate::memory::domain::tests::record();
        r.title = "Correction: Northwind backups are retained for seven days.".into();
        r.content.clear();
        for qualification in [
            "This is only a proposed correction; owner approval is pending.",
            "This correction is unconfirmed.",
            "The correction was withdrawn.",
            "This is not an accepted correction.",
        ] {
            r.summary = qualification.into();
            assert!(!declares_correction(&r), "{qualification}");
            r.content = r.summary.clone();
            r.summary.clear();
            assert!(!declares_correction(&r), "{qualification}");
            r.content.clear();
        }
        r.summary = "Deployment is unverified.".into();
        assert!(declares_correction(&r));
    }
}
