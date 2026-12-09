//! MEM118 frozen synthetic evidence through the real worker and disposable store.
use super::*;
use crate::memory::store::items::family::Selector;
use memory_protocol::memory::formation::Knowledge;

fn cases() -> Value {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/dev/memory-evaluation/mem118-v1/cases.json"
    )))
    .unwrap()
}
fn knowledge(case: &Value, source: &SourceRef, quote: &str) -> Value {
    json!({"version":"memory.formation.v1","category":case["category"],"state":case["state"],
        "subject":case["subject"],"claim":case["claim"],"reasons":case["reasons"],
        "conditions":case["conditions"],"exceptions":case["exceptions"],"alternatives":[],"steps":[],
        "evidence":[{"source_id":source.id,"quote":quote}]})
}
async fn settle(f: &Fixture) {
    f.drain().await;
    f.worker.dispatch_learning().await.unwrap();
    f.drain().await;
}
async fn capture(f: &mut Fixture, text: &str) -> SourceRef {
    let mut source = f.record.clone();
    source.content = text.into();
    let reference = f.add(source).await;
    f.reference.sources = vec![reference.clone()];
    reference
}

#[tokio::test]
async fn formation_studio_repetitions_converge_and_erasure_follows_all_sources() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    *f.fake.quality.lock().unwrap() =
        json!({"score":0.95,"reason":"Supported","relationship":"equivalent"});
    for case in cases()["cases"].as_array().unwrap() {
        let mut evidence = vec![];
        for variant in case["variants"].as_array().unwrap() {
            let text = variant.as_str().unwrap();
            let source = capture(&mut f, text).await;
            let mut fact = fact_with(case["subject"].as_str().unwrap(), text);
            fact["knowledge"] = knowledge(case, &source, text);
            *f.fake.facts.lock().unwrap() = json!({"facts":[fact]});
            let job = f.submit(Options::default()).await;
            settle(&f).await;
            assert_eq!(f.state(job).await.0, "succeeded");
            evidence.push(source);
        }
        let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM memory_item_versions WHERE is_latest AND payload#>>'{metadata,formation,subject}'=$1")
            .bind(case["subject"].as_str().unwrap()).fetch_all(&f.pool).await.unwrap();
        assert_eq!(ids.len(), 1, "{}", case["id"]);
        let item = f.store.detail(&f.scope, &f.fence, &ids[0]).await.unwrap();
        assert_eq!(
            item.record.revision, 1,
            "corroboration is not a changed fact"
        );
        assert_eq!(item.sources.len(), evidence.len());
        for source in evidence {
            assert!(item
                .sources
                .iter()
                .any(|s| s.incarnation_id == source.incarnation));
            let preview = f
                .store
                .preview_erasure(&f.scope, &f.fence, Selector::Item { id: source.id })
                .await
                .unwrap();
            assert!(preview.impact["lineages"]
                .as_array()
                .unwrap()
                .contains(&json!(item.record.lineage_id)));
        }
    }
}

#[tokio::test]
async fn formation_source_quotes_and_acceptance_are_not_inferred() {
    if skip() {
        return;
    }
    let case = &cases()["cases"][0];
    for invalid in ["missing_source", "invented_quote", "proposed"] {
        // This verifies source semantics, not the one-second provider timeout.
        // Keep real admission/accounting outside that unrelated tight budget.
        let mut f = Fixture::with_provider_timeout(10_000).await;
        // This source-semantics test must not lose its job to the production
        // 30s lease when CI delays the heartbeat during provider admission.
        f.worker = f.worker.with_lease(std::time::Duration::from_secs(3600));
        let text = "Proposal: isolate Studio task work in a separate checkout.";
        let source = capture(&mut f, text).await;
        let mut fact = fact_with("Studio worktree rule", text);
        fact["knowledge"] = knowledge(case, &source, text);
        match invalid {
            "missing_source" => {
                fact["knowledge"]["evidence"][0]["source_id"] = json!("not-admitted")
            }
            "invented_quote" => {
                fact["knowledge"]["evidence"][0]["quote"] = json!("Owner accepted this decision.")
            }
            _ => fact["knowledge"]["state"] = json!("proposed"),
        }
        *f.fake.facts.lock().unwrap() = json!({"facts":[fact, fact_with("Scratch database rule", "Worker validation uses a dedicated scratch database.")]});
        *f.fake.quality.lock().unwrap() = json!({"score":0.95,"reason":"Supported"});
        let job = f.submit(Options::default()).await;
        settle(&f).await;
        // EX-164: a fact with unverifiable evidence is dropped and counted;
        // it never fails the run or the session's other facts.
        assert_eq!(f.state(job).await, ("succeeded".into(), None), "{invalid}");
        let (kept, dropped): (i32, i32) = sqlx::query_as(
            "SELECT fact_count,dropped FROM memory_consolidation_runs WHERE job_id=$1",
        )
        .bind(job)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        let formed: Vec<Value> = sqlx::query_scalar("SELECT payload#>'{metadata,formation}' FROM memory_item_versions WHERE is_latest AND payload#>>'{metadata,formation,subject}' IS NOT NULL")
            .fetch_all(&f.pool).await.unwrap();
        match invalid {
            // An invented quote proves nothing: no knowledge is stored from it.
            "invented_quote" => {
                assert_eq!((kept, dropped), (1, 1));
                assert!(formed.is_empty());
            }
            // The quote is in the one admitted source; a wrong id is rebound to it.
            "missing_source" => {
                assert_eq!((kept, dropped), (2, 0));
                assert_eq!(formed.len(), 1);
                assert_eq!(formed[0]["evidence"][0]["source_id"], json!(source.id));
            }
            // A proposed decision is kept as a candidate, never promoted.
            _ => {
                assert_eq!((kept, dropped), (2, 0));
                assert!(formed.is_empty());
            }
        }
    }
}

/// EX-164 (R-3): a decision stated in a captured session becomes a
/// recallable memory with a specific title. The Writer cites evidence the way
/// live models do: the session's own `source_id` from inside the handoff, and
/// a quote that crosses a line break and a quotation mark.
#[tokio::test]
async fn captured_session_decision_becomes_recallable_memory_with_specific_title() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    let stated =
        "Decision: the nightly export keeps \"gzip\" archives.\nDaniel accepted this on review.";
    let (reference, session_source) = f
        .capture_with(&format!("Reviewed the export job. {stated} Tests pass."))
        .await;
    f.reference = reference;
    let title = "Nightly export keeps gzip archives";
    let mut fact = fact_with(
        title,
        "The nightly export keeps gzip archives; accepted on review.",
    );
    fact["summary"] = json!("Accepted decision: nightly export archives stay gzip.");
    fact["knowledge"] = json!({"version":"memory.formation.v1","category":"decision","state":"accepted",
        "subject":"nightly export archive format","claim":"The nightly export keeps gzip archives.",
        "reasons":["Accepted on review."],"alternatives":[],"conditions":[],"exceptions":[],"steps":[],
        "evidence":[{"source_id":session_source,"quote":stated}]});
    *f.fake.facts.lock().unwrap() = json!({"facts":[fact]});
    *f.fake.quality.lock().unwrap() = json!({"score":0.95,"reason":"Supported decision"});
    let job = f.submit(Options::default()).await;
    settle(&f).await;
    assert_eq!(f.state(job).await, ("succeeded".into(), None));
    let memory: String =
        sqlx::query_scalar("SELECT result_id FROM memory_write_candidates WHERE status='promoted'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let item = f.store.detail(&f.scope, &f.fence, &memory).await.unwrap();
    assert_eq!(item.record.title, title);
    assert_eq!(
        item.record.metadata["formation"]["evidence"][0]["source_id"],
        json!(f.reference.sources[0].id),
        "evidence is bound to the admitted handoff, not the id the Writer copied"
    );
    let recall = crate::memory::retrieval::Retrieval {
        store: f.store.clone(),
        provider: None,
    }
    .recall(
        &f.scope,
        &f.fence,
        memory_protocol::memory::retrieval::Recall {
            query: "nightly export archive format gzip".into(),
            workspace_id: f.reference.workspace_id,
            observation_id: f.reference.observation_id,
            ..Default::default()
        },
        false,
    )
    .await
    .unwrap();
    let found = recall["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == json!(memory))
        .expect("the stated decision is recallable");
    assert_eq!(found["title"], title);
}

#[tokio::test]
async fn formation_resolution_keeps_historical_cause_and_current_qualification() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    let original = "Upload timed out while waiting for readiness; the bounded wait was missing. Implement TTS-382.";
    let mut record = f.record.clone();
    record.kind = "semantic".into();
    record.content = original.into();
    let target = f.add(record).await;
    // Synthetic board/repository snapshot, not an observation of a live service.
    let resolution = "The missing bounded readiness wait caused the historical upload timeout. TTS-382 is merged in the repository and board; do not implement it again. Recheck board and repository state before acting.";
    capture(&mut f, resolution).await;
    *f.fake.facts.lock().unwrap() =
        json!({"facts":[fact_with("Upload timeout resolution", resolution)]});
    *f.fake.quality.lock().unwrap() =
        json!({"score":0.95,"reason":"Supported resolution","relationship":"resolves"});
    f.submit(Options {
        supersedes: Some(Target {
            id: target.id.clone(),
            revision: 1,
        }),
        ..Options::default()
    })
    .await;
    settle(&f).await;
    let old = f
        .store
        .detail(&f.scope, &f.fence, &target.id)
        .await
        .unwrap();
    assert_eq!(old.record.content, original);
    let current = f
        .store
        .detail(&f.scope, &f.fence, old.successor_id.as_ref().unwrap())
        .await
        .unwrap();
    assert_eq!(current.record.content, resolution);
    assert_eq!(current.record.lineage_id, old.record.lineage_id);
    assert_eq!(
        current.record.metadata["formation_transition"]["relationship"],
        "resolves"
    );
    assert_eq!(
        current.record.metadata["formation_transition"]["authority_recheck_required"],
        true
    );
    assert_eq!(
        old.recorded_until.as_deref(),
        Some(current.record.recorded_from.as_str())
    );
    assert!(current.sources.len() >= 2);
}

#[test]
fn formation_conditions_owners_exceptions_and_uncertainty_are_distinct() {
    let case = &cases()["cases"][0];
    let source = SourceRef {
        family: "items".into(),
        id: "source".into(),
        revision: 1,
        lineage: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    let value = knowledge(case, &source, "Owner accepted isolated task checkouts.");
    let original: Knowledge = serde_json::from_value(value.clone()).unwrap();
    assert!(original.valid());
    for (key, value) in [
        ("subject", json!("Another owner's worktree rule")),
        ("state", json!("proposed")),
        ("conditions", json!(["emergency repair"])),
        ("exceptions", json!(["canonical docs editing allowed"])),
    ] {
        let mut changed = serde_json::to_value(&original).unwrap();
        changed[key] = value;
        let changed: Knowledge = serde_json::from_value(changed).unwrap();
        assert!(!original.same_applicability(&changed));
    }
    let mut causal = value;
    causal["category"] = json!("cause_effect");
    causal["state"] = json!("supported");
    causal["conditions"] = json!([]);
    assert!(!serde_json::from_value::<Knowledge>(causal).unwrap().valid());
}

#[tokio::test]
async fn formation_direct_save_does_not_merge_a_token_identical_contradiction() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let old = "Enable cache for reads and disable cache for writes.";
    let new = "Disable cache for reads and enable cache for writes.";
    assert!(reconcile::similarity(old, new) > 0.999);
    let first = super::settle::relay(&f, old, false, json!({}))
        .await
        .unwrap();
    super::settle::judge(&f).await;
    *f.fake.quality.lock().unwrap() =
        json!({"score":0.9,"reason":"Changed policy","relationship":"contradicts"});
    let second = super::settle::relay(&f, new, false, json!({}))
        .await
        .unwrap();
    super::settle::judge(&f).await;
    let a = super::settle::status(&f, first["candidate"]["id"].as_str().unwrap()).await;
    let b = super::settle::status(&f, second["candidate"]["id"].as_str().unwrap()).await;
    assert_eq!(a.0, "promoted");
    assert_eq!(b.0, "promoted");
    assert_ne!(
        a.2, b.2,
        "changed decisions require a correction link, not a duplicate verdict"
    );
    let unchanged = f
        .store
        .detail(&f.scope, &f.fence, a.2.as_ref().unwrap())
        .await
        .unwrap();
    assert_eq!(unchanged.record.content, old);
    // EX-171: the changed decision is that correction link. The new fact
    // continues the old memory's line instead of standing beside it.
    assert_eq!(unchanged.successor_id, b.2);
    let replaced = f
        .store
        .detail(&f.scope, &f.fence, b.2.as_ref().unwrap())
        .await
        .unwrap();
    assert_eq!(replaced.record.content, new);
    assert_eq!(replaced.record.lineage_id, unchanged.record.lineage_id);
}

#[tokio::test]
async fn formation_resolution_rechecks_source_revision_after_distillation() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    let mut target = f.record.clone();
    target.kind = "semantic".into();
    target.content = "Upload readiness needs a bounded wait.".into();
    let target = f.add(target).await;
    let resolution =
        "Synthetic board and repository snapshot: TTS-382 merged, bounded wait implemented.";
    let evidence = capture(&mut f, resolution).await;
    *f.fake.facts.lock().unwrap() = json!({"facts":[fact_with("Upload resolved", resolution)]});
    *f.fake.quality.lock().unwrap() =
        json!({"score":0.95,"reason":"Supported","relationship":"resolves"});
    f.submit(Options {
        supersedes: Some(Target {
            id: target.id.clone(),
            revision: 1,
        }),
        ..Options::default()
    })
    .await;
    f.drain().await;
    let before = f
        .store
        .detail(&f.scope, &f.fence, &evidence.id)
        .await
        .unwrap();
    let mut replacement = before.record.clone();
    replacement.content =
        "The authoritative snapshot changed; resolution is no longer established.".into();
    f.store
        .edit(
            &f.scope,
            &f.fence,
            &evidence.id,
            Uuid::new_v4(),
            "source-changed",
            crate::memory::store::items::Edit {
                expected_revision: 1,
                replacement,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
    super::settle::judge(&f).await;
    let old = f
        .store
        .detail(&f.scope, &f.fence, &target.id)
        .await
        .unwrap();
    assert!(old.successor_id.is_none());
    let promoted: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_write_candidates WHERE status='promoted'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(promoted, 0);
}

#[test]
fn formation_recorded_decision_wire() {
    let row: Value = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/dev/memory-evaluation/mem118-structured-v1/captures.jsonl"
    ))
    .lines()
    .map(|line| serde_json::from_str::<Value>(line).unwrap())
    .find(|row| row["call_id"] == "structured-candidate-accepted-decision-writer")
    .unwrap();
    let reply = json!({"output":row["result"]["output"]});
    let request = memory_protocol::memory::providers::generation::Request::new(
        memory_protocol::memory::providers::generation::Mode::Distill,
        json!({"evidence":[]}),
    );
    crate::memory::providers::generation::response(&json!(request), &reply).unwrap();
    wire::facts(reply).unwrap();
}

#[test]
fn formation_recorded_cause_with_accepted_state_is_rejected_before_worker() {
    let row: Value = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/dev/memory-evaluation/mem118-structured-v1/captures.jsonl"
    ))
    .lines()
    .map(|line| serde_json::from_str::<Value>(line).unwrap())
    .find(|row| row["call_id"] == "structured-candidate-resolution-writer")
    .unwrap();
    let reply = json!({"output":row["result"]["output"]});
    let request = memory_protocol::memory::providers::generation::Request::new(
        memory_protocol::memory::providers::generation::Mode::Distill,
        json!({"evidence":[]}),
    );
    assert!(crate::memory::providers::generation::response(&json!(request), &reply).is_err());
    // The fact with an impossible state is dropped, never kept (EX-183: no
    // longer by refusing the whole answer).
    let returned = reply["output"]["facts"].as_array().unwrap().len();
    let (kept, dropped) = wire::facts(reply.clone()).unwrap();
    assert!(dropped >= 1);
    assert_eq!(kept.len() + dropped, returned);
    let invalid = |f: &Value| {
        serde_json::from_value::<wire::Fact>(f.clone())
            .map(|f| wire::problem(&f).is_some())
            .unwrap_or(true)
    };
    assert!(reply["output"]["facts"]
        .as_array()
        .unwrap()
        .iter()
        .any(invalid));
    for fact in &kept {
        assert!(wire::problem(fact).is_none());
    }
}
