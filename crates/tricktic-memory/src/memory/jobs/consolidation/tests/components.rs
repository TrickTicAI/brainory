//! Labeled synthetic component cases. Fake Writer choices and independent
//! Judge choices share identical inputs; this is not live model calibration.
use super::*;

// This comparison controls elapsed time. PostgreSQL uses its own clock for
// worker leases and provider reservations, independently of Tokio's timers.
async fn drain_labeled_case(f: &Fixture) {
    sqlx::raw_sql(
        "CREATE FUNCTION fixture_hold_deadline() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF TG_TABLE_NAME = 'memory_jobs' THEN
                 IF NEW.lease_until IS NOT NULL THEN
                     NEW.lease_until := '9999-12-31';
                 END IF;
             ELSE
                 NEW.expires_at := '9999-12-31';
             END IF;
             RETURN NEW;
         END $$;
         CREATE TRIGGER fixture_hold_lease BEFORE UPDATE OF lease_until ON memory_jobs
             FOR EACH ROW EXECUTE FUNCTION fixture_hold_deadline();
         CREATE TRIGGER fixture_hold_reservation BEFORE INSERT ON memory_provider_usage
             FOR EACH ROW EXECUTE FUNCTION fixture_hold_deadline();",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let clock = crate::memory::retrieval::timing::test_clock::pause().await;
    f.drain().await;
    tokio::time::resume();
    drop(clock);
}

#[tokio::test]
async fn writer_and_judge_choices_are_independent_on_labeled_cases() {
    if skip() {
        return;
    }
    let cases = [
        ("gotcha", "The fixture fails if the socket is inherited. Always set the isolated socket explicitly.", "Set the isolated fixture socket explicitly.", true),
        ("decision", "Accepted decision: use SQLite for local disposable cache state.", "Use SQLite for local disposable cache state.", true),
        ("procedure", "Recovery procedure: stop the fixture, restore its snapshot, then restart and check the health receipt.", "To recover the fixture, stop it, restore its snapshot, restart it and check the health receipt.", true),
        ("identifier", "The case-sensitive environment variable FixtureDB points to the isolated database.", "Use the case-sensitive FixtureDB environment variable for the isolated database.", true),
        ("useful_omission", "I ran three commands. The durable gotcha is that the scratch port must be unique per run.", "The scratch database port must be unique per run.", true),
        ("unsupported_inference", "The fixture was slow today; the cause is unknown.", "The fixture is slow because its storage is corrupt.", false),
        ("transient", "I opened the patch and will investigate after lunch.", "Summary: I opened the patch and will investigate after lunch.", false),
    ];
    let mut observations = Vec::new();
    for (label, evidence, output, supported) in cases {
        // Replay the same Writer choice with two independent judge scores.
        for writer in ["emit", "abstain"] {
            for judge in ["permissive", "labeled"] {
                let score = if judge == "labeled" && !supported {
                    0.2
                } else {
                    0.9
                };
                let mut f = Fixture::new().await;
                let mut record = f.record.clone();
                record.content = evidence.into();
                let reference = f.add(record).await;
                f.reference.sources = vec![reference];
                *f.fake.facts.lock().unwrap() = if writer == "emit" {
                    json!({"facts":[fact_with(label, output)]})
                } else {
                    json!({"facts":[]})
                };
                *f.fake.quality.lock().unwrap() =
                    json!({"score":score,"reason":"Synthetic independent component vote."});
                let slow = jobs::tests::commit_timeout::inject(&mut f.worker);
                let job = f.submit(Options::default()).await;
                drain_labeled_case(&f).await;
                assert_eq!(slow.remaining.load(Ordering::SeqCst), 0);
                let state = f.state(job).await;
                assert_eq!(state.0, "succeeded", "{label}/{writer}/{judge}: {state:?}");
                let promoted: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM memory_write_candidates WHERE status='promoted'",
                )
                .fetch_one(&f.pool)
                .await
                .unwrap();
                // Unsupported semantic inference needs a correct judge: this test
                // makes that limitation explicit instead of claiming a text rule
                // proves factual support. The labeled score for it is 0.2.
                let expected = i64::from(writer == "emit" && score > 0.5 && label != "transient");
                assert_eq!(
                    promoted, expected,
                    "{label}, supported={supported}, score={score}"
                );
                observations.push((writer, judge, supported, promoted));
            }
        }
    }
    use sha2::{Digest, Sha256};
    let corpus_digest = hex::encode(Sha256::digest(serde_json::to_vec(&cases).unwrap()));
    let metrics = ["emit", "abstain"].into_iter().flat_map(|writer| {
        ["permissive", "labeled"].into_iter().map(|judge| {
            let selected = observations.iter().filter(|o| o.0 == writer && o.1 == judge).collect::<Vec<_>>();
            json!({"writer":writer,"judge":judge,"metric_name":"promoted_cases",
                "value":selected.iter().map(|o|o.3).sum::<i64>(),"unit":"cases","denominator":selected.len(),
                "unsupported_promotions":selected.iter().filter(|o| !o.2).map(|o|o.3).sum::<i64>(),
                "supported_omissions":selected.iter().filter(|o|o.2 && o.3==0).count()})
        }).collect::<Vec<_>>()
    }).collect::<Vec<_>>();
    println!(
        "{}",
        json!({"format_version":1,"run_id":Uuid::new_v4(),"component":"writer_save_judge",
        "baseline_release":"merged-main-18d8cc3b","candidate_release":option_env!("MEM91_TEST_HEAD"),
        "baseline_configuration":{"writer":"emit","judge":"permissive"},
        "candidate_configuration":{"writer":"emit or abstain","judge":"labeled or permissive"},
        "corpus_digest":corpus_digest,"model":"scripted-fake","prompt_version":"mem91-durable-v2",
        "rubric_version":"synthetic-support-v1","time_window":{"end":OffsetDateTime::now_utc().unix_timestamp()},
        "metrics":metrics,"exclusions":["live provider calls","owner-review labels"],
        "uncertainty":null,"limitations":["Scripted component intervention, not model accuracy or a provider recommendation.",
        "Incorrect semantic judge approval can still admit an unsupported inference."]})
    );
    // A Writer's valid abstention never gets turned into a fact by its Judge.
    for score in [0.2, 0.9] {
        let f = Fixture::new().await;
        *f.fake.facts.lock().unwrap() = json!({"facts":[]});
        *f.fake.quality.lock().unwrap() = json!({"score":score,"reason":"Unused judge vote."});
        let job = f.submit(Options::default()).await;
        drain_labeled_case(&f).await;
        assert_eq!(f.state(job).await.0, "succeeded");
        assert_eq!(f.count("memory_write_candidates").await, 0);
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn secrets_and_no_fact_outcomes_are_separate_from_judge_choices() {
    for score in [0.2, 0.9] {
        let secret = fact_with("secret", "password=synthetic_private_credential_123456");
        let (kept, dropped) = wire::facts(json!({"output":{"facts":[secret]}})).unwrap();
        assert!(kept.is_empty());
        assert_eq!(dropped, 1);
        assert!(wire::facts(json!({"output":{"facts":[]}}))
            .unwrap()
            .0
            .is_empty());
        assert!(wire::quality(
            json!({"output":{"results":[{"id":"fact","score":score,"reason":"Synthetic vote."}]}})
        )
        .is_ok());
    }
}

#[tokio::test]
async fn capture_judgment_continuous_index_and_semantic_recall_chain() {
    if skip() {
        return;
    }
    use crate::memory::{
        jobs::reindex, providers::rerank, retrieval::Retrieval, store::items::AuthoritySelection,
    };
    use memory_protocol::memory::retrieval::Recall;
    let mut f = Fixture::new().await;
    let space = f.enable_embeddings().await;
    sqlx::query("INSERT INTO memory_retrieval_config(binding_id,model_space,provider_allowed,cloud_allowed) VALUES($1,$2,true,true)")
        .bind(f.scope.binding_id).bind(json!(space.encoding)).execute(&f.pool).await.unwrap();
    let index = reindex::Reindex::new(
        f.pool.clone(),
        AuthoritySelection::OwnedFixture,
        f.providers.clone(),
    );
    let mut registry = registry::Registry::default();
    jobs::processing::register(&mut registry);
    f.service.register(&mut registry).unwrap();
    reindex::register_with(&mut registry, index.clone()).unwrap();
    f.worker = jobs::Worker::new(f.pool.clone(), AuthoritySelection::OwnedFixture, registry);
    let (reference, _) = f.capture().await;
    f.reference = reference;
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    let result: String =
        sqlx::query_scalar("SELECT result_id FROM memory_write_candidates WHERE status='promoted'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let before: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_retrieval_vectors WHERE item_id=$1)",
    )
    .bind(&result)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(!before, "save receipt must not imply indexing completed");
    for _ in 0..3 {
        sqlx::query("UPDATE memory_embedding_pending SET available_at=now()")
            .execute(&f.pool)
            .await
            .unwrap();
        index.advance_continuous().await.unwrap();
        f.drain().await;
    }
    let retrieval = Retrieval {
        store: f.store.clone(),
        provider: Some(Arc::new(rerank::retrieval::RetrievalProvider::scoped(
            rerank::Rerank::new(
                f.pool.clone(),
                AuthoritySelection::OwnedFixture,
                f.providers.clone(),
            ),
        ))),
    };
    let query = Recall {
        query: "isolated worker database".into(),
        workspace_id: f.reference.workspace_id,
        observation_id: f.reference.observation_id,
        ..Default::default()
    };
    let response = retrieval
        .recall(&f.scope, &f.fence, query.clone(), false)
        .await
        .unwrap();
    assert_eq!(response["semantic_available"], true);
    assert!(response["memory_item_ids"]
        .as_array()
        .unwrap()
        .contains(&json!(result)));
    let item = f.store.detail(&f.scope, &f.fence, &result).await.unwrap();
    assert!(item
        .record
        .lineage_parents
        .contains(&f.reference.sources[0].lineage));
    f.erase(
        item.record.lineage_id,
        Some(f.reference.sources[0].incarnation),
    )
    .await;
    let remaining: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_vectors WHERE item_id=$1")
            .bind(&result)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(remaining, 0);
    index.advance_continuous().await.unwrap();
    let remaining: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_embedding_pending WHERE item_id=$1")
            .bind(&result)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(remaining, 0);
}
