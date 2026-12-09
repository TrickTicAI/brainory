use super::*;
#[tokio::test]
async fn empty_worker_output_is_successful_abstention_without_candidate() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    *f.fake.facts.lock().unwrap() = json!({"facts":[]});
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    assert_eq!(f.count("memory_write_candidates").await, 0);
    assert_eq!(f.count("memory_item_versions").await, 1);
    let page = f.service.decisions(&f.scope, &f.fence, None).await.unwrap();
    assert_eq!(page["items"][0]["reason"], "empty_distillation");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn schema_and_provider_timeout_are_failures_not_abstention() {
    if skip() {
        return;
    }
    for failure in ["schema", "json", "timeout"] {
        let timeout = failure == "timeout";
        let f = Fixture::with_provider_timeout(if timeout { 1000 } else { 10_000 }).await;
        if timeout {
            f.fake.behavior.store(1, Ordering::SeqCst);
        } else if failure == "json" {
            *f.fake.facts.lock().unwrap() = json!("{bad JSON");
        } else {
            *f.fake.facts.lock().unwrap() = json!({"facts":"bad"});
        }
        let job = f.submit(Options::default()).await;
        assert!(f.worker.run_one().await.unwrap());
        assert_eq!(f.count("memory_write_candidates").await, 0);
        assert_eq!(f.count("memory_consolidation_runs").await, 0);
        let state = f.state(job).await;
        assert_eq!(
            state.1.as_deref(),
            Some(if timeout {
                "outcome_unknown"
            } else {
                "invalid_output"
            }),
            "failure control {failure}, job state {state:?}"
        );
        assert_eq!(state.0, "failed");
        assert!(!f.worker.run_one().await.unwrap());
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
    }
}
#[tokio::test]
async fn quality_gate_promotes_supported_fact_and_records_source_lineage() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    let (status, id): (String, String) =
        sqlx::query_as("SELECT status,result_id FROM memory_write_candidates")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(status, "promoted");
    let item = f.store.detail(&f.scope, &f.fence, &id).await.unwrap();
    assert_eq!(item.record.trust_tier, "derived_trusted");
    assert_eq!(item.record.applicability, f.record.applicability);
    assert!(item.record.lineage_parents.contains(&f.record.lineage_id));
    assert_eq!(
        item.sources[0].incarnation_id,
        f.reference.sources[0].incarnation
    );
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 2);
    assert_eq!(f.count("memory_consolidation_decisions").await, 1);
}
#[tokio::test]
async fn narration_closes_terminally_and_uncertain_facts_are_decided() {
    if skip() {
        return;
    }
    for direct in [false, true] {
        let f = Fixture::new().await;
        if !direct {
            *f.fake.facts.lock().unwrap() = json!({"facts":[fact_with("Consolidated: Working-set handoff", "Summary: done with a task.")]});
        }
        let job = f
            .submit(Options {
                direct_handoff: direct,
                ..Options::default()
            })
            .await;
        f.drain().await;
        assert_eq!(f.state(job).await.0, "succeeded");
        assert_eq!(f.count("memory_write_candidates").await, 0);
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
    }
    // EX-14: an uncertain fact is decided, never kept for review: an
    // in-between vote goes live at lower confidence, a low one is rejected.
    for (score, status, versions) in [(0.6, "promoted", 2), (0.4, "rejected", 1)] {
        let f = Fixture::new().await;
        *f.fake.quality.lock().unwrap() =
            json!({"score":score,"reason":"Additional evidence required."});
        let job = f.submit(Options::default()).await;
        f.drain().await;
        assert_eq!(f.state(job).await.0, "succeeded");
        assert_eq!(f.count("memory_item_versions").await, versions);
        let (current, result): (String, Option<String>) =
            sqlx::query_as("SELECT status,result_id FROM memory_write_candidates")
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(current, status);
        if let Some(id) = &result {
            let item = f.store.detail(&f.scope, &f.fence, id).await.unwrap();
            assert!(crate::memory::candidates::settle::midband(&item.record));
        }
    }
}
#[tokio::test]
async fn fact_cap_and_duplicate_jobs_keep_decisions_without_corpus_growth() {
    // Wire check: a batched reply must answer every asked fact exactly once.
    let reply = |ids: &[&str]| json!({"output":{"results":ids.iter().map(|id|json!({"id":id,"score":0.8,"reason":"ok"})).collect::<Vec<_>>()}});
    assert_eq!(
        wire::qualities(reply(&["fact-2", "fact-0"]), &[0, 2])
            .unwrap()
            .len(),
        2
    );
    assert!(wire::qualities(reply(&["fact-0", "fact-0"]), &[0, 2]).is_err());
    assert!(wire::qualities(reply(&["fact-0"]), &[0, 2]).is_err());
    assert!(wire::qualities(reply(&["fact-0", "fact-1", "fact-2"]), &[0, 2]).is_err());
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    *f.fake.facts.lock().unwrap() = json!({"facts":[fact(),fact(),fact()]});
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    assert_eq!(f.count("memory_write_candidates").await, 1);
    assert_eq!(f.count("memory_consolidation_decisions").await, 3);
    let dropped: i32 = sqlx::query_scalar("SELECT dropped FROM memory_consolidation_runs")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(dropped, 0);
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    assert_eq!(f.count("memory_write_candidates").await, 1);
    assert_eq!(f.count("memory_item_versions").await, 2);

    // EX-202: every valid fact of an answer is decided, beyond the old three.
    let f = Fixture::new().await;
    *f.fake.facts.lock().unwrap() = json!({"facts":vec![fact(); 5]});
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    assert_eq!(f.count("memory_consolidation_decisions").await, 5);
    let kept: i32 = sqlx::query_scalar("SELECT fact_count FROM memory_consolidation_runs")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(kept, 5);
    // EX-202: one Judge call votes on all five facts.
    let judged: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_provider_usage WHERE surface='memory.distill_quality_judge'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(judged, 1);
    let votes: i64 = sqlx::query_scalar(
        "SELECT jsonb_array_length(qualities)::bigint FROM memory_consolidation_runs",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(votes, 5);

    // EX-202: up to ten facts per Writer call; an eleventh breaks the schema.
    let f = Fixture::new().await;
    *f.fake.facts.lock().unwrap() = json!({"facts":vec![fact(); 11]});
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(
        f.state(job).await,
        ("failed".into(), Some("invalid_output".into()))
    );
    assert_eq!(f.count("memory_consolidation_runs").await, 0);
    assert_eq!(f.count("memory_write_candidates").await, 0);
}
#[tokio::test]
async fn low_score_is_terminal_and_quality_schema_failure_preserves_retry_history() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    *f.fake.quality.lock().unwrap() = json!({"score":0.1,"reason":"Transient task narration."});
    f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM memory_write_candidates")
            .fetch_one(&f.pool)
            .await
            .unwrap(),
        "rejected"
    );
    assert_eq!(f.count("memory_write_reviews").await, 1);
    assert_eq!(f.count("memory_item_versions").await, 1);
    for output in [
        json!({"reason":"Missing score."}),
        json!({"id":"another-fact","score":0.9,"reason":"Substituted candidate."}),
    ] {
        let f = Fixture::new().await;
        *f.fake.quality.lock().unwrap() = output;
        let job = f.submit(Options::default()).await;
        f.drain().await;
        assert_eq!(f.state(job).await.1.as_deref(), Some("invalid_output"));
        assert_eq!(f.count("memory_consolidation_runs").await, 1);
        assert_eq!(f.count("memory_write_candidates").await, 0);
    }
}
#[tokio::test]
async fn another_judge_cannot_bypass_independent_quality_but_owner_review_can() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    f.scope.capabilities.push("memory.judge".into());
    f.reference.scope = f.scope.clone();
    sqlx::query("UPDATE memory_facade_grants SET capabilities=$2 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    *f.fake.quality.lock().unwrap() = json!({"score":0.4,"reason":"Additional evidence required."});
    f.submit(Options::default()).await;
    f.drain().await;
    let c = f.candidate().await;
    let snapshot = f
        .store
        .judgment_snapshot(&f.scope, &f.fence, &c.id)
        .await
        .unwrap();
    assert!(f
        .store
        .apply_judgment(
            &f.scope,
            &f.fence,
            &c.id,
            "other-judge",
            snapshot["digest"].as_str().unwrap(),
            crate::memory::candidates::policy::Verdict::Approve
        )
        .await
        .is_err());
    assert_eq!(f.count("memory_item_versions").await, 1);
    let result = f.restore(&c).await.unwrap();
    let item = f
        .store
        .detail(
            &f.scope,
            &f.fence,
            result["memory_item_id"].as_str().unwrap(),
        )
        .await
        .unwrap();
    assert!(item.record.read_only);
}
#[tokio::test]
async fn identifiers_are_preserved_and_placeholder_or_transient_noise_closes() {
    if skip() {
        return;
    }
    for (content, retained) in [
        (
            "Use port 55432 for EX-CORE-17 fixtures; PR #1264 defines the worker contract.",
            true,
        ),
        ("PR #1264 EX-CORE-17 v1.2.3 2026-09-29", false),
        (
            "Use the source revision to address the tracked work item.",
            false,
        ),
    ] {
        let f = Fixture::new().await;
        *f.fake.facts.lock().unwrap() = json!({"facts":[fact_with("Validation fixture", content)]});
        let job = f.submit(Options::default()).await;
        f.drain().await;
        assert_eq!(f.state(job).await.0, "succeeded");
        assert_eq!(
            f.count("memory_write_candidates").await,
            if retained { 1 } else { 0 }
        );
        if retained {
            assert_eq!(f.candidate().await.proposal.record.content, content);
        }
        assert_eq!(
            f.store
                .detail(&f.scope, &f.fence, &f.record.id)
                .await
                .unwrap()
                .record
                .metadata["retired_label"],
            "implicit.v1"
        );
    }
}

#[tokio::test]
async fn reflection_requires_distinct_accepted_items_for_automatic_promotion() {
    if skip() {
        return;
    }
    for duplicate in [false, true] {
        let mut f = Fixture::new().await;
        let mut accepted = f.record.clone();
        accepted.kind = "semantic".into();
        f.reference.sources = vec![f.add(accepted).await];
        if duplicate {
            f.reference.sources.push(f.reference.sources[0].clone());
        }
        let job = f
            .worker
            .submit(memory_protocol::memory::jobs::Submission {
                version: 1,
                kind: "memory.reflect".into(),
                reference: f.reference.clone(),
                payload: json!(Options::default()),
                idempotency_key: Uuid::new_v4(),
            })
            .await
            .unwrap()
            .id;
        f.drain().await;
        assert_eq!(f.count("memory_item_versions").await, 2);
        if duplicate {
            assert_eq!(f.state(job).await.1.as_deref(), Some("permanent"));
            assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0);
            assert_eq!(f.count("memory_write_candidates").await, 0);
        } else {
            assert_eq!(f.state(job).await.0, "succeeded");
            assert_eq!(f.candidate().await.status, "pending");
            assert_eq!(f.fake.calls.load(Ordering::SeqCst), 2);
        }
    }
}

/// Real recorded EX-121 writer outputs; review is deliberately a fixed fake.
/// This establishes native worker compatibility, not real judge/promotion quality.
#[tokio::test]
async fn mem121_recorded_formation_replays_native_worker() {
    if skip() {
        return;
    }
    let cases: Value = serde_json::from_str(include_str!(
        "../../../../../../../scripts/dev/memory-evaluation/mem121-native-cases.json"
    ))
    .unwrap();
    let mut observations = Vec::new();
    for case in cases.as_array().unwrap() {
        let mut f = Fixture::new().await;
        // Import a new source through the supported fixture interface. Existing
        // immutable source versions must never be rewritten, even in tests.
        let mut record = f.record.clone();
        record.content = case["history"].as_str().unwrap().into();
        let reference = f.add(record).await;
        let source_id = reference.id.clone();
        f.reference.sources = vec![reference];
        *f.fake.facts.lock().unwrap() = case["writer_output"].clone();
        let job = f.submit(Options::default()).await;
        // Replay checks formation semantics, not the host's five-second commit
        // speed. Prevent virtual-time auto-advance during real PostgreSQL I/O.
        let clock = crate::memory::retrieval::timing::test_clock::pause().await;
        f.drain().await;
        tokio::time::resume();
        drop(clock);
        let state = f.state(job).await;
        assert_eq!(state.0, "succeeded", "{}: {:?}", case["id"], state);
        let statuses: Vec<String> =
            sqlx::query_scalar("SELECT status FROM memory_write_candidates ORDER BY id")
                .fetch_all(&f.pool)
                .await
                .unwrap();
        let source: Value = sqlx::query_scalar(
            "SELECT payload->'content' FROM memory_item_versions WHERE id=$1 AND is_latest",
        )
        .bind(&source_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(source, case["history"]);
        observations.push(json!({"case_id":case["id"],"state":state.0,
            "review":"fixed_fake_score_0.9_not_model_quality","statuses":statuses,
            "source_preserved":true,"writer_fact_count":case["writer_output"]["facts"].as_array().unwrap().len()}));
    }
    if let Ok(path) = std::env::var("MEM121_NATIVE_OUTPUT") {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .unwrap();
        file.write_all(
            serde_json::to_string_pretty(&observations)
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    }
}
#[tokio::test]
async fn full_conversation_part_reaches_the_writer_and_judge() {
    if skip() {
        return;
    }
    // EX-202: a handoff holding a whole 32,000-byte conversation part (with
    // the quotes and line breaks that grow when encoded) is distilled and
    // judged; the old 16 KiB source limit refused it before the Writer.
    let mut f = Fixture::new().await;
    let turn = "Earlier user: keep the \"gzip\" archives\nEarlier assistant: Done; the \"nightly\" export keeps them.\n";
    let mut summary = String::from("Result: export settled.\n");
    while summary.len() + turn.len() <= 32_000 {
        summary.push_str(turn);
    }
    let (reference, _) = f.capture_with(&summary).await;
    f.reference = reference;
    *f.fake.facts.lock().unwrap() = json!({"facts":vec![fact(); 10]});
    let job = f.submit(Options::default()).await;
    f.drain().await;
    let usage_all: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT surface,state,count(*) FROM memory_provider_usage GROUP BY 1,2 ORDER BY 1,2",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        f.state(job).await,
        ("succeeded".into(), None),
        "{usage_all:?}"
    );
    let usage: Vec<(String, i64)> = sqlx::query_as(
        "SELECT surface,count(*) FROM memory_provider_usage WHERE state='succeeded' GROUP BY 1 ORDER BY 1",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        usage,
        vec![
            ("memory.distill".into(), 1),
            ("memory.distill_quality_judge".into(), 1)
        ]
    );
}
/// EX-228: the second source reads each owner message on its own; what
/// it finds goes to the same Judge and decisions, tagged so it can be
/// counted. It also runs when the Writer found nothing.
#[tokio::test]
async fn owner_guidance_adds_its_facts_to_the_same_saving_route() {
    if skip() {
        return;
    }
    for writer in [true, false] {
        let f = Fixture::new().await;
        if !writer {
            *f.fake.facts.lock().unwrap() = json!({"facts":[]});
        }
        *f.fake.guidance.lock().unwrap() = json!({"facts":[fact_with(
            "Scratch database rule",
            "Run worker checks against a scratch database, never the shared one."
        )]});
        let job = f
            .submit(Options {
                guidance: true,
                ..Options::default()
            })
            .await;
        f.drain().await;
        assert_eq!(f.state(job).await.0, "succeeded");
        let tagged: Vec<(String, bool)> = sqlx::query_as("SELECT status,payload::text LIKE '%owner-guidance%' FROM memory_write_candidates ORDER BY created_at")
            .fetch_all(&f.pool)
            .await
            .unwrap();
        assert_eq!(tagged.len(), if writer { 2 } else { 1 });
        assert_eq!(tagged.iter().filter(|(_, g)| *g).count(), 1);
        assert!(tagged.iter().all(|(s, _)| s == "promoted"));
        let calls = f.fake.calls.load(Ordering::SeqCst);
        assert_eq!(calls, 3, "Writer, second source and one Judge call");
    }
    // Off by default: no second call.
    let f = Fixture::new().await;
    *f.fake.facts.lock().unwrap() = json!({"facts":[]});
    *f.fake.guidance.lock().unwrap() = json!({"facts":[fact()]});
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn owner_guidance_fills_only_the_room_the_writer_left() {
    // EX-228 Run 3: a Writer answer of ten facts plus the second source's
    // went past the run's ten-fact limit and the save job failed.
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let lesson = |n: usize| {
        fact_with(
            &format!("Worker rule {n}"),
            &format!("Worker rule number {n} applies to every scratch database run."),
        )
    };
    *f.fake.facts.lock().unwrap() = json!({"facts":(0..9).map(lesson).collect::<Vec<_>>()});
    *f.fake.guidance.lock().unwrap() = json!({"facts":(20..23).map(lesson).collect::<Vec<_>>()});
    let job = f
        .submit(Options {
            guidance: true,
            ..Options::default()
        })
        .await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    let (count, dropped): (i32, i32) =
        sqlx::query_as("SELECT fact_count,dropped FROM memory_consolidation_runs WHERE job_id=$1")
            .bind(job)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!((count, dropped), (10, 2));
    let guided: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_write_candidates WHERE payload::text LIKE '%owner-guidance%'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(guided, 1);
}
/// EX-228: Cognee's rule rejects a fact only for a named reason, but keeps
/// the midband floor the store enforces. Without it, a low-score fact with no
/// named reason was refused by the store and the save job retried until it
/// failed (14 of 86 jobs in the second Run 3).
#[tokio::test]
async fn a_reasons_vote_keeps_the_midband_floor() {
    if skip() {
        return;
    }
    for (score, rejection, expected) in [
        (0.6, "", "promoted"),
        (0.4, "", "rejected"),
        (0.9, "not_lasting", "rejected"),
    ] {
        let f = Fixture::new().await;
        *f.fake.quality.lock().unwrap() = json!({"score":score,"reason":"Fixture vote.",
            "owner_words":false,"rejection":rejection});
        let job = f.submit(Options::default()).await;
        f.drain().await;
        assert_eq!(f.state(job).await.0, "succeeded", "{score} {rejection}");
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT status FROM memory_write_candidates")
                .fetch_one(&f.pool)
                .await
                .unwrap(),
            expected,
            "{score} {rejection}"
        );
    }
}
