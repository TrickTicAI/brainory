//! Disjoint invented lexical component sets. Frozen baseline code is test-only.
use super::*;
use sha2::{Digest, Sha256};

#[allow(dead_code)]
mod baseline {
    use crate::memory::retrieval::identifiers;
    mod models {
        pub fn space(model: &str) -> Option<super::rank::SpaceCalibration> {
            crate::memory::retrieval::models::space(model).map(|s| super::rank::SpaceCalibration {
                noise_floor: s.noise_floor,
                threshold: s.threshold,
                keep_lexical: s.keep_lexical,
                rerank_order: s.rerank_order,
            })
        }
    }
    pub mod rank {
        include!("fixtures/rank-mem92-baseline.rs");
    }
    pub mod lexical {
        include!("fixtures/lexical-mem92-baseline.rs");
    }
}

#[derive(Serialize)]
struct Case<'a> {
    id: &'a str,
    query: &'a str,
    title: &'a str,
    content: &'a str,
    answer: bool,
}

fn cases(held_out: bool) -> Vec<Case<'static>> {
    // Distinct query/document text and task identities across the partitions.
    if held_out {
        vec![
            Case {
                id: "test-01",
                query: "בדיקת הרשאות",
                title: "בדיקת הרשאות",
                content: "בדיקת הרשאות עבור זיכרון",
                answer: true,
            },
            Case {
                id: "test-02",
                query: "repair poolTimeout",
                title: "pool timeout",
                content: "repair pool timeout admission",
                answer: true,
            },
            Case {
                id: "test-03",
                query: "src/permission.rs EACCES",
                title: "src/permission.rs EACCES",
                content: "Handle permission denied in src/permission.rs",
                answer: true,
            },
            Case {
                id: "test-04",
                query: "connection refused",
                title: "connection refused",
                content: "Socket port admission failure",
                answer: true,
            },
            Case {
                id: "test-05",
                query: "check release",
                title: "release validation gate",
                content: "validate release artifact",
                answer: true,
            },
            Case {
                id: "test-06",
                query: "שלום retryBudget",
                title: "retry budget",
                content: "bounded retry budget",
                answer: true,
            },
            Case {
                id: "test-07",
                query: "neutrino observatory",
                title: "cache invalidation",
                content: "cache invalidation scope",
                answer: false,
            },
            Case {
                id: "test-08",
                query: "project `quasar` weather",
                title: "project Metrix weather",
                content: "Metrix memory context",
                answer: false,
            },
            Case {
                id: "test-09",
                query: "?!",
                title: "metadata",
                content: "nothing to retrieve",
                answer: false,
            },
            Case {
                id: "test-10",
                query: "check lunar weather",
                title: "validation gate",
                content: "validate validation gate",
                answer: false,
            },
        ]
    } else {
        vec![
            Case {
                id: "cal-01",
                query: "תיקון זיכרון",
                title: "תיקון זיכרון",
                content: "תיקון זיכרון לשירות",
                answer: true,
            },
            Case {
                id: "cal-02",
                query: "fix cacheKey",
                title: "cache key",
                content: "fix cache key scoping",
                answer: true,
            },
            Case {
                id: "cal-03",
                query: "crates/cache.rs ENOENT",
                title: "crates/cache.rs ENOENT",
                content: "Missing path in crates/cache.rs",
                answer: true,
            },
            Case {
                id: "cal-04",
                query: "permission denied",
                title: "permission denied",
                content: "Filesystem permission issue",
                answer: true,
            },
            Case {
                id: "cal-05",
                query: "stored facts",
                title: "database durable facts",
                content: "postgresql persistent facts",
                answer: true,
            },
            Case {
                id: "cal-06",
                query: "תיקון authToken",
                title: "auth token",
                content: "auth token invalidation",
                answer: true,
            },
            Case {
                id: "cal-07",
                query: "quantum telescope",
                title: "server shutdown",
                content: "server port shutdown",
                answer: false,
            },
            Case {
                id: "cal-08",
                query: "project `nova` forecast",
                title: "project Tricktic forecast",
                content: "Tricktic memory metadata",
                answer: false,
            },
            Case {
                id: "cal-09",
                query: "!!!",
                title: "operations",
                content: "no query signal",
                answer: false,
            },
            Case {
                id: "cal-10",
                query: "check ocean tides",
                title: "validate gate",
                content: "validation gate ready",
                answer: false,
            },
        ]
    }
}

#[tokio::test]
async fn disjoint_lexical_component_comparison() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let all = [cases(false), cases(true)];
    let digests = all
        .iter()
        .map(|set| hex::encode(Sha256::digest(serde_json::to_vec(set).unwrap())))
        .collect::<Vec<_>>();
    assert_ne!(digests[0], digests[1]);
    let mut reports = Vec::new();
    for (partition, set) in all.iter().enumerate() {
        let mut counts = [(0, 0, 0); 2]; // hits, delivered, no-answer false deliveries
        for case in set {
            let old_terms = baseline::rank::expanded_memory_query_text(case.query)
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|s| s.len() >= 2)
                .collect::<Vec<_>>()
                .join(" | ");
            for (variant, terms) in [old_terms, super::super::query::tsquery(case.query)]
                .iter()
                .enumerate()
            {
                // Real simple-dictionary parsing; no hand-coded substitute for
                // the SQL candidate matcher. Distractors include injected words.
                let corpus = [
                    ("answer", case.title, case.content),
                    (
                        "distractor",
                        "Metrix memory context",
                        "Metrix memory context unrelated",
                    ),
                    (
                        "wrong-file",
                        "src/other.rs crates/other.rs",
                        "Different coding task",
                    ),
                ];
                let mut candidates = Vec::new();
                for (id, title, content) in corpus {
                    let fts:Option<f32> = sqlx::query_scalar("SELECT CASE WHEN d @@ to_tsquery('simple',$1) THEN ts_rank_cd(d,to_tsquery('simple',$1)) END FROM (SELECT to_tsvector('simple',$2) d) s")
                        .bind(terms).bind(format!("{title} {content}")).fetch_one(&pool).await.unwrap();
                    candidates.push(lexical::Candidate {
                        id,
                        revision: 1,
                        title,
                        summary: "",
                        content,
                        fts_rank: fts,
                        authoritative_feedback: None,
                        policy_multiplier: 1.0,
                    });
                }
                let selected = if variant == 0 {
                    let old = candidates
                        .iter()
                        .map(|c| baseline::lexical::Candidate {
                            id: c.id,
                            revision: c.revision,
                            title: c.title,
                            summary: c.summary,
                            content: c.content,
                            fts_rank: c.fts_rank,
                            authoritative_feedback: None,
                            policy_multiplier: 1.0,
                        })
                        .collect::<Vec<_>>();
                    baseline::lexical::select(case.query, &old, false)
                        .first()
                        .map(|s| s.id.to_owned())
                } else {
                    lexical::select(case.query, &candidates, false)
                        .first()
                        .map(|s| s.id.to_owned())
                };
                counts[variant].0 +=
                    usize::from(case.answer && selected.as_deref() == Some("answer"));
                counts[variant].1 += usize::from(selected.is_some());
                counts[variant].2 += usize::from(!case.answer && selected.is_some());
            }
        }
        let positives = set.iter().filter(|c| c.answer).count();
        assert!(
            counts[1].0 > counts[0].0,
            "coding/Unicode recall must improve"
        );
        assert_eq!(counts[1].2, 0, "no-answer false delivery");
        reports.push(json!({"partition":if partition==0{"calibration"}else{"held_out"},"digest":digests[partition],
            "cases":set.len(),"positives":positives,"baseline":{"hits":counts[0].0,"delivered":counts[0].1,"no_answer_false_deliveries":counts[0].2},
            "candidate":{"hits":counts[1].0,"delivered":counts[1].1,"no_answer_false_deliveries":counts[1].2}}));
    }
    eprintln!(
        "MEM92_LEXICAL_AGGREGATE {}",
        json!({"baseline":"18d8cc3b","candidate_build":BUILD,"rubric":"invented-top1/v1","partitions":reports,"limitations":["synthetic component, not live precision","no model outputs or semantic paraphrase claim","automatic gate measured separately"]})
    );
}
