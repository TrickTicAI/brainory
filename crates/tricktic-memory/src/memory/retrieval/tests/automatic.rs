use super::*;
use crate::memory::retrieval::automatic;

#[tokio::test]
async fn mem110_serving_evidence_counts_empty_and_nonempty_without_private_content() {
    let mut f = empty_fixture().await;
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    let empty = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), true)
        .await
        .unwrap();
    let read = |id: Value| {
        let pool = f.pool.clone();
        async move {
            sqlx::query_scalar::<_, Value>("SELECT snapshot#>'{automatic_gate,causal_evidence}' FROM memory_retrieval_receipts WHERE id=$1")
                .bind(serde_json::from_value::<Uuid>(id).unwrap()).fetch_one(&pool).await.unwrap()
        }
    };
    let evidence = read(empty["recall_id"].clone()).await;
    assert_eq!(evidence["stages"]["authorized"], true);
    assert_eq!(evidence["stages"]["eligible_sql"], 0);
    assert_eq!(evidence["stages"]["union_sql"], 0);
    assert_eq!(evidence["stages"]["automatic_passed"], 0);
    assert!(evidence["stages"]["indexed_sql"].is_null());
    assert_eq!(evidence["serving_fit"]["lexical"]["labels"], 0);
    assert_eq!(evidence["serving_fit"]["lexical"]["state"], "cold");
    assert!(evidence["eligible_semantic_truth"].is_null());
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    let filled = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), true)
        .await
        .unwrap();
    let evidence = read(filled["recall_id"].clone()).await;
    assert_eq!(evidence["stages"]["eligible_sql"], 1);
    assert_eq!(evidence["stages"]["hydrated_eligible_candidates"], 1);
    assert_eq!(evidence["stages"]["fusion"], 1);
    assert_eq!(evidence["stages"]["rerank_scored"], 0);
    assert_eq!(
        evidence["candidates"]["version"],
        "memory.retrieval-candidates/v1"
    );
    assert_eq!(evidence["candidates"]["total"], 1);
    assert_eq!(evidence["candidates"]["truncated"], 0);
    assert_eq!(evidence["candidates"]["rows"][0]["automatic_passed"], true);
    assert!(evidence["candidates"]["rows"][0]["item_sha256"].is_string());
    let encoded = evidence.to_string();
    for private in [&f.record.id, &f.record.title, &f.record.content] {
        assert!(!private.is_empty());
        assert!(!encoded.contains(private));
    }
    assert!(encoded.len() < 4096);
    let mut a = f
        .retrieval
        .selection_gate(&f.scope, &f.fence)
        .await
        .unwrap();
    let plain = f
        .retrieval
        .candidates(&mut a, &query(), None)
        .await
        .unwrap();
    let (observed, _) = f
        .retrieval
        .candidates_with_evidence(&mut a, &query(), None, true)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(plain).unwrap(),
        serde_json::to_value(observed).unwrap()
    );
    a.tx.rollback().await.unwrap();
    // A separate owner switch controls candidate identities. Turning it off
    // cannot reuse a cached detailed trace and cannot change delivered items.
    diagnostics::TEST_CANDIDATES
        .scope(false, async {
            let plain = f
                .retrieval
                .recall(&f.scope, &f.fence, query(), true)
                .await
                .unwrap();
            let without_receipt = |items: &Value| {
                let mut items = items.clone();
                for item in items.as_array_mut().unwrap() {
                    let receipt = item["recall_id"].as_str().unwrap().to_owned();
                    item["injection_text"] = json!(item["injection_text"]
                        .as_str()
                        .unwrap()
                        .replace(&receipt, "RECEIPT"));
                    item.as_object_mut().unwrap().remove("recall_id");
                }
                items
            };
            let actual = without_receipt(&plain["items"]);
            let expected = without_receipt(&filled["items"]);
            assert_eq!(
                actual.as_array().unwrap().len(),
                expected.as_array().unwrap().len()
            );
            for (key, value) in expected[0].as_object().unwrap() {
                assert_eq!(&actual[0][key], value, "delivery field {key}");
            }
            let evidence = read(plain["recall_id"].clone()).await;
            assert!(evidence["candidates"].is_null());
        })
        .await;
    let many = (0..300)
        .map(|i| Ranked {
            id: format!("private-id-{i}"),
            revision: 1,
            candidate: false,
            lexical: 0.3,
            semantic: None,
            rerank: None,
            score: 0.0,
        })
        .collect::<Vec<_>>();
    let bounded =
        diagnostics::CandidateTrace::new(&f.scope, &query(), &many, &[], &[]).finish(&json!({}));
    assert_eq!(bounded["rows"].as_array().unwrap().len(), 256);
    assert_eq!(bounded["truncated"], 44);
    assert!(!bounded.to_string().contains("private-id-"));
}

#[tokio::test]
async fn automatic_abstains_suppresses_instructions_and_keeps_deliberate_recall() {
    let mut f = empty_fixture().await;
    f.scope
        .capabilities
        .extend(["memory.mark_useful".into(), "memory.manage_cases".into()]);
    sqlx::query("UPDATE memory_facade_grants SET capabilities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    f.record.title = "Database backup".into();
    f.record.summary = "Keep database backups encrypted with managed keys.".into();
    f.record.content = f.record.summary.clone();
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    let mut q = query();
    q.query = "database tea budget allocations".into();
    let before = f
        .retrieval
        .recall(&f.scope, &f.fence, q.clone(), false)
        .await
        .unwrap();
    assert!(!before["items"].as_array().unwrap().is_empty());
    let after = f
        .retrieval
        .recall(&f.scope, &f.fence, q.clone(), true)
        .await
        .unwrap();
    assert!(after["items"].as_array().unwrap().is_empty());
    q.query = "database backup".into();
    let shown = f
        .retrieval
        .recall(&f.scope, &f.fence, q.clone(), true)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_retrieval_receipts SET confirmed_at=now(),emitted_positions=ARRAY[1] WHERE id=$1::uuid")
        .bind(shown["recall_id"].as_str().unwrap()).execute(&f.pool).await.unwrap();
    assert_eq!(shown["items"].as_array().unwrap().len(), 1);
    assert!(shown["items"][0]["recall_id"].is_string());
    assert!(shown["items"][0]["injection_text"]
        .as_str()
        .unwrap()
        .ends_with(&format!(
            "({})",
            crate::memory::retrieval::shape::text::handle(&f.record.id)
        )));
    q.instruction_fingerprints = vec![automatic::fingerprint(&f.record.summary).unwrap()];
    let hidden = f
        .retrieval
        .recall(&f.scope, &f.fence, q.clone(), true)
        .await
        .unwrap();
    assert!(hidden["items"].as_array().unwrap().is_empty());
    assert_eq!(
        hidden["omissions"][0]["reason"],
        "loaded_instruction_duplicate"
    );
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, q, false)
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let id: Uuid = serde_json::from_value(hidden["recall_id"].clone()).unwrap();
    let bytes: i64 =
        sqlx::query_scalar("SELECT injection_bytes FROM memory_retrieval_receipts WHERE id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(bytes, 0);
    let gate: Value = sqlx::query_scalar(
        "SELECT snapshot->'automatic_gate' FROM memory_retrieval_receipts WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(gate["duplicate_suppression"], 1);
    assert_eq!(gate["considered"], 1);
    assert_eq!(gate["accepted"], 1);
    let now = OffsetDateTime::now_utc();
    let inputs: Value = sqlx::query_scalar(include_str!("../../quality/inputs.sql"))
        .bind(f.scope.binding_id)
        .bind(now - time::Duration::days(1))
        .bind(now + time::Duration::seconds(1))
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let stats = &inputs["live_quality"]["daily"]["automatic"];
    assert_eq!(stats["lookups"], 3);
    assert_eq!(stats["confirmed"], 1);
    assert_eq!(stats["unknown"], 2);
    assert_eq!(stats["empty_share"], 0.0);
    assert_eq!(stats["average_items"], 1.0);
    assert_eq!(stats["global_share"], 0.0);
    assert!(stats["average_bytes"].as_f64().unwrap() > 0.0);
    assert_eq!(inputs["injection_7d"]["injected"], 1);
    let quality = |inputs: &Value| {
        crate::memory::quality::scorecard::injection(&crate::memory::quality::scorecard::evidence(
            inputs,
        ))
    };
    // Unchecked is not a miss: no verdict leaves precision unknown.
    assert!(quality(&inputs)["assessed_precision"].is_null());
    assert_eq!(quality(&inputs)["coverage"], 0.0);
    let feedback = crate::memory::feedback::Feedback::new(f.store.clone());
    for (verdict, expected) in [("not_useful", 0.0), ("useful", 1.0)] {
        feedback.tool(&f.scope,&f.fence,verdict,&json!({"memory_item_id":f.record.id,"recall_id":shown["recall_id"],"verdict":verdict})).await.unwrap();
        let inputs: Value = sqlx::query_scalar(include_str!("../../quality/inputs.sql"))
            .bind(f.scope.binding_id)
            .bind(now - time::Duration::days(1))
            .bind(OffsetDateTime::now_utc() + time::Duration::seconds(1))
            .fetch_one(&f.pool)
            .await
            .unwrap();
        let stats = quality(&inputs);
        assert_eq!(stats["decided"], 1.0);
        assert_eq!(stats["assessed_precision"], expected);
        assert_eq!(stats["coverage"], 1.0);
        crate::memory::quality::Quality::new(f.store.clone())
            .tick(&f.scope, &f.fence)
            .await
            .unwrap();
        let alarm: bool=sqlx::query_scalar("SELECT active FROM memory_quality_alarms WHERE binding_id=$1 AND code='injection_low_precision'").bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
        assert_eq!(alarm, expected < automatic::PRECISION_FLOOR);
    }
}

#[test]
fn synthetic_precision_holdout_and_global_demotion() {
    // Held out from the calibration corpus: content is invented, labels fixed
    // by task usefulness. The old degraded selector admits any lexical hit.
    let examples = [
        (
            "queue retry exponential backoff",
            "Queue retry exponential backoff uses jitter.",
            true,
        ),
        (
            "queue retry exponential backoff",
            "Queue status widget is orange.",
            false,
        ),
        (
            "release signature checksum",
            "Release signature checksum must match before activation.",
            true,
        ),
        (
            "release signature checksum",
            "Release meeting agenda is in the calendar.",
            false,
        ),
        (
            "vector dimension migration",
            "Vector dimension migration builds a fresh index.",
            true,
        ),
        (
            "vector dimension migration",
            "Vector art assets are exported as SVG.",
            false,
        ),
        (
            "socket reconnect timeout",
            "Socket reconnect timeout is bounded at the client.",
            true,
        ),
        (
            "socket reconnect timeout",
            "Socket example screenshots use a dark theme.",
            false,
        ),
        (
            "session lineage capture",
            "Session lineage capture survives process restarts.",
            true,
        ),
        (
            "session lineage capture",
            "Session name colors are customizable.",
            false,
        ),
        (
            "compiler incremental cache",
            "Compiler incremental cache needs a version key.",
            true,
        ),
        (
            "compiler incremental cache",
            "Compiler logo is on the landing page.",
            false,
        ),
        (
            "configuration permission audit",
            "Configuration permission audit records each access decision.",
            true,
        ),
        (
            "stream checkpoint recovery",
            "Stream checkpoint recovery resumes after the last committed offset.",
            true,
        ),
        (
            "tenant secret rotation",
            "Tenant secret rotation invalidates old client credentials.",
            true,
        ),
        (
            "transaction deadlock retry",
            "Transaction deadlock retry uses a bounded retry loop.",
            true,
        ),
        // Real paraphrase: deliberately exposes the cold-start lexical limit.
        (
            "release recovery verification",
            "Release rollback validates signed artifacts before activation.",
            true,
        ),
        // Hard negatives retain the vocabulary; lexical confidence is not truth.
        (
            "queue retry exponential backoff",
            "Queue retry exponential backoff is an obsolete demo using unbounded retries.",
            false,
        ),
        (
            "release signature checksum",
            "Release signature checksum is a marketing headline with dummy examples.",
            false,
        ),
    ];
    let (mut old_good, mut old_bad, mut new_good, mut new_bad) = (0, 0, 0, 0);
    for (query, document, helpful) in examples {
        let old = rank::normalize_memory_text_relevance_score(rank::memory_text_relevance_score(
            query, document, "", "",
        )) >= rank::DEGRADED_LEXICAL_RELEVANCE_THRESHOLD;
        let new = old
            && automatic::cold_matches(query, document)
            && automatic::score(query, document) >= automatic::cutoff(false);
        if helpful {
            old_good += usize::from(old);
            new_good += usize::from(new);
        } else {
            old_bad += usize::from(old);
            new_bad += usize::from(new);
        }
    }
    println!("EX-74 heldout precision: before helpful={old_good} irrelevant={old_bad}; after helpful={new_good} irrelevant={new_bad}; relevant loss budget=10%");
    assert!(new_bad < old_bad);
    assert!(new_good as f64 >= old_good as f64 * 0.9);
    let partial = automatic::score(
        "socket reconnect timeout jitter",
        "Socket reconnect timeout is bounded.",
    );
    assert!(partial >= automatic::cutoff(false));
    assert!(partial < automatic::cutoff(true));
}

#[tokio::test]
async fn frozen_recall_benchmark_compares_injection_policies_without_writes() {
    let mut f = empty_fixture().await;
    f.scope
        .capabilities
        .extend(["memory.mark_useful".into(), "memory.manage_cases".into()]);
    sqlx::query("UPDATE memory_facade_grants SET capabilities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    f.record.title = "Queue retry exponential backoff".into();
    f.record.summary = "Queue retry exponential backoff uses jitter.".into();
    f.record.content = f.record.summary.clone();
    let mut noise = f.record.clone();
    noise.id = format!("mem_{}", Uuid::new_v4());
    noise.lineage_id = Uuid::new_v4();
    noise.aliases.clear();
    noise.title = "Queue dashboard".into();
    noise.summary = "Queue dashboard uses orange badges.".into();
    noise.content = noise.summary.clone();
    import(&f, vec![version(f.record.clone()), version(noise.clone())])
        .await
        .unwrap();
    let mut q = query();
    q.query = "queue retry exponential backoff".into();
    let recalled = f
        .retrieval
        .recall(&f.scope, &f.fence, q, false)
        .await
        .unwrap();
    assert_eq!(recalled["items"].as_array().unwrap().len(), 2);
    let feedback = crate::memory::feedback::Feedback::new(f.store.clone());
    for (record, verdict) in [(&f.record, "useful"), (&noise, "not_useful")] {
        feedback.tool(&f.scope,&f.fence,verdict,&json!({"memory_item_id":record.id,"recall_id":recalled["recall_id"],"verdict":verdict})).await.unwrap();
    }
    let quality = crate::memory::quality::Quality::new(f.store.clone());
    let set = Uuid::new_v4();
    assert_eq!(
        quality
            .freeze_benchmark(&f.scope, &f.fence, set)
            .await
            .unwrap()["cases"],
        1
    );
    let before = quality
        .replay_benchmark(&f.scope, &f.fence, set, Uuid::new_v4(), "lexical_v1")
        .await
        .unwrap();
    let after = quality
        .replay_benchmark(
            &f.scope,
            &f.fence,
            set,
            Uuid::new_v4(),
            "automatic_precision_v1",
        )
        .await
        .unwrap();
    println!(
        "EX-74 frozen benchmark before={} after={}",
        before["metrics"], after["metrics"]
    );
    assert_eq!(before["metrics"]["negative_at_3"], 1);
    assert_eq!(after["metrics"]["negative_at_3"], 0);
    assert_eq!(
        after["metrics"]["positive_at_3"],
        before["metrics"]["positive_at_3"]
    );
}

#[tokio::test]
async fn feedback_follows_enrolled_client_credential_history_only() {
    let mut f = fixture().await;
    f.scope.actor_kind = ActorKind::Agent;
    f.scope.capabilities.push("memory.mark_useful".into());
    sqlx::query("UPDATE memory_facade_grants SET actor_kind='agent',token_hash=id::text,capabilities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    let recalled = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), true)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_retrieval_receipts SET confirmed_at=now(),emitted_positions=ARRAY[1] WHERE id=$1::uuid")
        .bind(recalled["recall_id"].as_str().unwrap()).execute(&f.pool).await.unwrap();
    let args = json!({"memory_item_id":f.record.id,"recall_id":recalled["recall_id"],"verdict":"not_useful"});
    let old = f.grant;
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=now() WHERE id=$1")
        .bind(old)
        .execute(&f.pool)
        .await
        .unwrap();
    f.grant = Uuid::new_v4();
    f.scope.actor_id = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'agent',$1::text,$1,$4,$5,false,now()+interval '1 hour')")
        .bind(f.grant).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(&f.scope.capabilities).bind(&f.scope.sensitivities).execute(&f.pool).await.unwrap();
    let feedback = crate::memory::feedback::Feedback::new(f.store.clone());
    assert!(feedback
        .tool(&f.scope, &f.fence, "unrelated", &args)
        .await
        .is_err());
    let client = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_clients(id,binding_id,host_id,daemon_id,owner_actor,origin,credential_id) VALUES($1,$2,$1,$1,$3,'https://synthetic.invalid',$4)")
        .bind(client).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(f.grant).execute(&f.pool).await.unwrap();
    for grant in [old, f.grant] {
        sqlx::query("INSERT INTO memory_client_credentials(client_id,grant_id) VALUES($1,$2)")
            .bind(client)
            .bind(grant)
            .execute(&f.pool)
            .await
            .unwrap();
    }
    assert_eq!(
        feedback
            .tool(&f.scope, &f.fence, "rotated", &args)
            .await
            .unwrap()["mark_useful"]["helpful_signal"],
        "negative"
    );
    sqlx::query("UPDATE memory_clients SET erased=true WHERE id=$1")
        .bind(client)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(feedback
        .tool(&f.scope, &f.fence, "erased", &args)
        .await
        .is_err());
}

#[tokio::test]
async fn current_ownership_overrides_historical_provenance_only() {
    let mut f = fixture().await;
    f.record.title = "Socket reconnect timeout".into();
    f.record.summary = "".into();
    f.record.content = "".into();
    let mut q = query();
    q.query = "socket reconnect timeout jitter".into();
    let cutoffs = (automatic::cutoff(false), automatic::cutoff(true));
    assert!(automatic::accepts(&f.record, &q, &f.scope, cutoffs));
    f.record.metadata = json!({"repository":"github.com/fixture-owner/fixture-project.git"});
    assert!(automatic::accepts(&f.record, &q, &f.scope, cutoffs));
    f.record.metadata = json!({"provenance":{"topic":{"project":"another-project"}}});
    assert!(automatic::accepts(&f.record, &q, &f.scope, cutoffs));
    q.project_context = Some("another-project".into());
    assert!(!automatic::accepts(&f.record, &q, &f.scope, cutoffs));
    q.query = "socket reconnect timeout".into();
    assert!(automatic::accepts(&f.record, &q, &f.scope, cutoffs));
    f.record.metadata = Value::Null;
    q.query = "socket reconnect timeout jitter".into();
    f.scope.scope_type = "global_user".into();
    assert!(!automatic::accepts(&f.record, &q, &f.scope, cutoffs));
}

#[tokio::test]
async fn grader_labels_never_lock_automatic_delivery() {
    let f = fixture().await;
    let space = automatic::retrieval_space(&None, true, None);
    // EX-161 regression: 120 graded deliveries, three in four negative at
    // every score. No score reaches the old 80% precision target, which used
    // to turn the learned threshold into "reject everything".
    sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,learning_allowed) SELECT gen_random_uuid(),$1,$2,'recall',1,jsonb_build_array(jsonb_build_object('id',$3::text,'revision',$4::bigint,'score_space',$5::jsonb,'relevance_score',0.4+(n%6)*0.1)),true FROM generate_series(1,120) n")
        .bind(f.scope.binding_id).bind(f.scope.actor_id).bind(&f.record.id).bind(f.record.revision).bind(&space).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id) SELECT gen_random_uuid(),binding_id,$2,id,$3,$4,'explicit.v1',CASE WHEN n%4=0 THEN 'positive' ELSE 'negative' END,CASE WHEN n%4=0 THEN 1 ELSE -1 END,actor_id FROM (SELECT *,row_number() OVER (ORDER BY id) n FROM memory_retrieval_receipts WHERE binding_id=$1) r")
        .bind(f.scope.binding_id).bind(f.scope.tenant_id).bind(&f.record.id).bind(f.record.revision).execute(&f.pool).await.unwrap();
    let mut a = f.retrieval.gate(&f.scope, &f.fence).await.unwrap();
    let calibrated = automatic::calibrated(&mut a, &None, &space).await.unwrap();
    let mut q = query();
    // A long task text sharing no words with the memory: relevance decides.
    q.query = "unrelated vocabulary ".repeat(50);
    assert!(calibrated.accepts(&f.record, &q, &f.scope, 0.55));
    assert_eq!(
        calibrated.rejection(&f.record, &q, &f.scope, 0.45),
        Some("fixed_floor")
    );
    assert!(!calibrated.accepts(&f.record, &q, &f.scope, f32::NAN));
    let mut global = f.scope.clone();
    global.scope_type = "global_user".into();
    assert!(calibrated.accepts(&f.record, &q, &global, 0.65));
    assert_eq!(
        calibrated.rejection(&f.record, &q, &global, 0.55),
        Some("fixed_global_floor")
    );
    a.commit().await.unwrap();
}

#[tokio::test]
async fn long_prompt_cold_start_recovers_without_single_word_noise() {
    let mut f = empty_fixture().await;
    f.record.title = "Database backup".into();
    f.record.summary = "Keep database backups encrypted with managed keys.".into();
    f.record.content = f.record.summary.clone();
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    let mut q = query();
    q.query = "Please investigate database backup failures during maintenance and explain worker changes before proposing a fix".into();
    let shown = f
        .retrieval
        .recall(&f.scope, &f.fence, q, true)
        .await
        .unwrap();
    assert_eq!(shown["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn explicit_negatives_accumulate_without_changing_the_fixed_floor() {
    let mut f = fixture().await;
    f.scope.capabilities.push("memory.mark_useful".into());
    sqlx::query("UPDATE memory_facade_grants SET capabilities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    // Same lexical signal recorded under the old policy and another embedder.
    let old_space = json!({"signal":automatic::SPACE,"policy":"automatic-precision/v1","model_space":{"model":"previous"}});
    let receipts: Vec<Uuid> = sqlx::query_scalar("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,learning_allowed) SELECT gen_random_uuid(),$1,$2,'recall',1,jsonb_build_array(jsonb_build_object('id',$3::text,'revision',$4::bigint,'automatic_score_space',$5::jsonb,'automatic_score',0.12)),true FROM generate_series(1,100) RETURNING id")
        .bind(f.scope.binding_id).bind(f.scope.actor_id).bind(&f.record.id).bind(f.record.revision).bind(old_space).fetch_all(&f.pool).await.unwrap();
    let feedback = crate::memory::feedback::Feedback::new(f.store.clone());
    for (n, receipt) in receipts.iter().enumerate() {
        if n >= 80 {
            sqlx::query("UPDATE memory_retrieval_receipts SET selection=jsonb_set(selection,'{0,automatic_score}','0.05') WHERE id=$1")
                .bind(receipt).execute(&f.pool).await.unwrap();
        }
        feedback.tool(&f.scope, &f.fence, &format!("calibration-{n}"), &json!({"memory_item_id":f.record.id,"recall_id":receipt,"verdict":if n<80 {"useful"} else {"not_useful"}})).await.unwrap();
    }
    let negatives: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_feedback_eligible WHERE binding_id=$1 AND source='explicit.v1' AND signal='negative'")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(negatives, 20);
    let mut a = f.retrieval.gate(&f.scope, &f.fence).await.unwrap();
    let c = automatic::calibrated(
        &mut a,
        &None,
        &automatic::retrieval_space(&None, true, None),
    )
    .await
    .unwrap();
    let mut record = f.record.clone();
    record.title = "alpha beta".into();
    record.summary.clear();
    record.content.clear();
    record.metadata = Value::Null;
    let mut q = query();
    q.query =
        "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron".into();
    // EX-161: labels are kept for reporting but word coverage and learned
    // cut-offs no longer decide; only the fixed relevance floor does.
    assert!(!c.accepts(&record, &q, &f.scope, 0.0));
    assert!(c.accepts(&record, &q, &f.scope, automatic::FIXED_FLOORS.0));
    a.commit().await.unwrap();
}

#[tokio::test]
async fn imported_project_ownership_preserves_provenance_and_trust_with_fake_provider() {
    let mut f = empty_fixture().await;
    f.record.title = "Database backup".into();
    f.record.summary = "Database backup uses encrypted storage".into();
    f.record.content = f.record.summary.clone();
    f.record.metadata = json!({
        "source_project":"metrix", "copied_from_scope":"old-binding",
        "provenance":{"repository_id":Uuid::new_v4(), "topic":{"project":"old-project"}}
    });
    let original = version(f.record.clone());
    let mut pending = f.record.clone();
    pending.id = format!("mem_{}", Uuid::new_v4());
    pending.lineage_id = Uuid::new_v4();
    pending.aliases.clear();
    pending.review_status = "pending".into();
    pending.provenance_completeness = Completeness::Verified;
    import(&f, vec![original.clone(), version(pending)])
        .await
        .unwrap();
    super::races::provider(&mut f, false, false).await;
    let mut q = query();
    q.query =
        "Investigate database backup failures during nightly maintenance before proposing changes"
            .into();
    q.project_context = Some(f.scope.upstream_project_id.clone());
    let shown = f
        .retrieval
        .recall(&f.scope, &f.fence, q.clone(), true)
        .await
        .unwrap();
    assert_eq!(shown["semantic_available"], true);
    assert_eq!(shown["memory_item_ids"], json!([f.record.id]));
    let stored: Value = sqlx::query_scalar(
        "SELECT payload FROM memory_item_versions WHERE binding_id=$1 AND id=$2",
    )
    .bind(f.scope.binding_id)
    .bind(&f.record.id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let unchanged: Record = serde_json::from_value(stored).unwrap();
    assert_eq!(unchanged, original.record);
    q.project_context = Some("different-current-project".into());
    assert!(f
        .retrieval
        .recall(&f.scope, &f.fence, q, true)
        .await
        .unwrap()["items"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn duplicate_project_context_never_unions_bindings_or_relaxes_global_items() {
    let mut f = empty_fixture().await;
    f.record.title = "Database backup".into();
    f.record.summary.clear();
    f.record.content = f.record.title.clone();
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    super::races::provider(&mut f, false, false).await;
    let mut other = empty_fixture_with_pool(f.pool.clone()).await;
    // Same account, distinct binding/repository; a display context is no alias.
    other.scope.tenant_id = f.scope.tenant_id;
    other.scope.authority_id = f.scope.authority_id;
    other.scope.installation_id = f.scope.installation_id;
    other.scope.upstream_project_id = "duplicate-binding".into();
    other.record.scope_id = other.scope.upstream_project_id.clone();
    other.record.aliases.clear();
    other.record.title = f.record.title.clone();
    other.record.summary.clear();
    other.record.content = other.record.title.clone();
    other.record.metadata = json!({"project":"fixture-project"});
    sqlx::query(
        "UPDATE memory_facade_bindings SET account_id=$2,upstream_project_id=$3 WHERE id=$1",
    )
    .bind(other.scope.binding_id)
    .bind(f.scope.tenant_id)
    .bind(&other.scope.upstream_project_id)
    .execute(&f.pool)
    .await
    .unwrap();
    import(&other, vec![version(other.record.clone())])
        .await
        .unwrap();
    super::races::provider(&mut other, false, false).await;
    let mut q = query();
    q.query = "database backup maintenance failures".into();
    q.project_context = Some("fixture-project".into());
    let shown = f
        .retrieval
        .recall(&f.scope, &f.fence, q.clone(), true)
        .await
        .unwrap();
    assert_eq!(shown["memory_item_ids"], json!([f.record.id]));
    let hidden = other
        .retrieval
        .recall(&other.scope, &other.fence, q.clone(), true)
        .await
        .unwrap();
    assert!(hidden["items"].as_array().unwrap().is_empty());
    let deliberate = other
        .retrieval
        .recall(&other.scope, &other.fence, q.clone(), false)
        .await
        .unwrap();
    assert_eq!(deliberate["memory_item_ids"], json!([other.record.id]));
    // Full lexical match is still allowed; neither binding can return the other's item.
    q.query = "database backup".into();
    let shown = other
        .retrieval
        .recall(&other.scope, &other.fence, q.clone(), true)
        .await
        .unwrap();
    assert_eq!(shown["memory_item_ids"], json!([other.record.id]));
    let mut global = empty_fixture_with_pool(f.pool.clone()).await;
    global.scope.tenant_id = f.scope.tenant_id;
    global.scope.authority_id = f.scope.authority_id;
    global.scope.installation_id = f.scope.installation_id;
    global.record.aliases.clear();
    global.scope.scope_type = "global_user".into();
    global.scope.repository_id = None;
    global.record.scope_type = "global_user".into();
    global.record.applicability = Applicability::OwnerPreference;
    global.record.title = f.record.title.clone();
    global.record.summary.clear();
    global.record.content = global.record.title.clone();
    global.record.metadata = json!({"project":"fixture-project"});
    sqlx::query(
        "UPDATE memory_facade_bindings SET scope_type='global_user',repository_id=NULL,account_id=$2 WHERE id=$1",
    )
    .bind(global.scope.binding_id)
    .bind(f.scope.tenant_id)
    .execute(&f.pool)
    .await
    .unwrap();
    import(&global, vec![version(global.record.clone())])
        .await
        .unwrap();
    super::races::provider(&mut global, false, false).await;
    // EX-161: a relevant global memory no longer needs every query word.
    q.query = "database backup maintenance failures".into();
    assert_eq!(
        global
            .retrieval
            .recall(&global.scope, &global.fence, q.clone(), true)
            .await
            .unwrap()["memory_item_ids"],
        json!([global.record.id])
    );
    q.query = "database backup".into();
    assert_eq!(
        global
            .retrieval
            .recall(&global.scope, &global.fence, q, true)
            .await
            .unwrap()["memory_item_ids"],
        json!([global.record.id])
    );
}

#[tokio::test]
async fn cold_start_reason_counts_matches_not_prompt_length() {
    let f = fixture().await;
    let mut a = f.retrieval.gate(&f.scope, &f.fence).await.unwrap();
    let c = automatic::calibrated(&mut a, &None, &json!({}))
        .await
        .unwrap();
    let mut r = f.record.clone();
    r.title = "alpha beta".into();
    r.summary.clear();
    r.content.clear();
    let mut q = query();
    for (text, expected) in [
        ("alpha beta gamma delta epsilon zeta eta theta", None),
        (
            "alpha gamma delta epsilon zeta eta theta",
            Some("cold_start_single_token"),
        ),
        (
            "gamma delta epsilon zeta eta theta",
            Some("cold_start_single_token"),
        ),
        ("alpha alpha gamma delta", Some("cold_start_single_token")),
        ("alpha", None),
        ("please the and", Some("cold_start_single_token")),
        (
            "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron",
            Some("cold_start_coverage"),
        ),
    ] {
        q.query = text.into();
        assert_eq!(c.rejection(&r, &q, &f.scope, 1.0), expected, "{text}");
    }
    // The payload's exact repository identity wins over matching display metadata.
    r.applicability = Applicability::Project {
        repository_id: Uuid::new_v4(),
    };
    r.metadata = json!({"project":"fixture-project"});
    q.query = "alpha beta gamma delta".into();
    assert_eq!(
        c.rejection(&r, &q, &f.scope, 1.0),
        Some("global_foreign_coverage")
    );
    a.commit().await.unwrap();
}

#[tokio::test]
async fn fixed_floor_ignores_prompt_length_and_word_coverage() {
    let f = fixture().await;
    let mut a = f.retrieval.gate(&f.scope, &f.fence).await.unwrap();
    let c = automatic::calibrated(
        &mut a,
        &None,
        &automatic::retrieval_space(&None, true, None),
    )
    .await
    .unwrap();
    let mut r = f.record.clone();
    r.title = "alpha beta".into();
    r.summary.clear();
    r.content.clear();
    let mut q = query();
    for text in [
        "alpha beta gamma delta epsilon zeta eta theta",
        "gamma delta epsilon zeta eta theta",
        "please the and",
        "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron",
    ] {
        q.query = text.into();
        assert_eq!(c.rejection(&r, &q, &f.scope, 0.5), None, "{text}");
        assert_eq!(
            c.rejection(&r, &q, &f.scope, 0.49),
            Some("fixed_floor"),
            "{text}"
        );
    }
    // Another project's memory keeps the strict word rule whatever its score.
    r.applicability = Applicability::Project {
        repository_id: Uuid::new_v4(),
    };
    r.metadata = json!({"project":"fixture-project"});
    q.query = "alpha beta gamma delta".into();
    assert_eq!(
        c.rejection(&r, &q, &f.scope, 1.0),
        Some("global_foreign_coverage")
    );
    a.commit().await.unwrap();
}

#[tokio::test]
async fn boundary_policy_blocks_legacy_and_unclassified_hooks_but_not_deliberate_recall() {
    let f = fixture().await;
    for (source, reason) in [
        (Some("prompt"), "boundary_only_policy"),
        (Some("work_context"), "boundary_only_policy"),
        (Some("skip_task_unchanged"), "task_unchanged"),
        (Some("skip_state_unavailable"), "state_unavailable"),
        (None, "unsupported_trigger"),
    ] {
        let mut q = query();
        q.query_source = source.map(str::to_owned);
        let reply = f
            .retrieval
            .recall(&f.scope, &f.fence, q.clone(), true)
            .await
            .unwrap();
        assert_eq!(reply["skip_reason"], reason);
        assert_eq!(reply["items"], json!([]));
        assert_eq!(
            reply["automatic_trigger_policy"],
            "session-task-boundary/v1"
        );
        let deliberate = f
            .retrieval
            .recall(&f.scope, &f.fence, q, false)
            .await
            .unwrap();
        assert!(deliberate["skip_reason"].is_null());
        assert!(!deliberate["items"].as_array().unwrap().is_empty());
    }
    let (eligible, _, skipped): (i64, i64, i64) =
        sqlx::query_as(include_str!("../../quality/automatic.sql"))
            .bind(f.scope.binding_id)
            .bind(OffsetDateTime::now_utc() + time::Duration::seconds(1))
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!((eligible, skipped), (0, 5));
}

#[tokio::test]
async fn conversational_skips_are_receipted_without_search_or_alarm_denominators() {
    let f = fixture().await; // Read only: do not depend on retained query/snapshot.
    let mut q = query();
    q.query = "database backup".into();
    q.query_source = Some("skip_status_question".into());
    for _ in 0..25 {
        let reply = f
            .retrieval
            .recall(&f.scope, &f.fence, q.clone(), true)
            .await
            .unwrap();
        assert_eq!(reply["skip_reason"], "status_question");
        assert_eq!(reply["empty_reason"], "automatic_skipped");
        assert_eq!(reply["items"], json!([]));
        assert_eq!(reply["degraded"], false);
    }
    let (skips, retained, learning): (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*),count(query_text),count(*) FILTER(WHERE learning_allowed) FROM memory_retrieval_receipts WHERE binding_id=$1 AND automatic_skip_reason='status_question'")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!((skips, retained, learning), (25, 0, 0));
    let observations: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_recall_observations WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(observations, 0);
    let now = OffsetDateTime::now_utc() + time::Duration::seconds(1);
    let health: (i64, i64, i64) = sqlx::query_as(include_str!("../../quality/automatic.sql"))
        .bind(f.scope.binding_id)
        .bind(now)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(health, (0, 0, 25));
    let deliberate = f
        .retrieval
        .recall(&f.scope, &f.fence, q.clone(), false)
        .await
        .unwrap();
    assert!(deliberate["skip_reason"].is_null());
    q.query_source = Some("task_start".into());
    q.automatic_event_id = Some(Uuid::new_v4());
    f.retrieval
        .recall(&f.scope, &f.fence, q.clone(), true)
        .await
        .unwrap();
    let now = OffsetDateTime::now_utc() + time::Duration::seconds(1);
    let health: (i64, i64, i64) = sqlx::query_as(include_str!("../../quality/automatic.sql"))
        .bind(f.scope.binding_id)
        .bind(now)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(health.0, 1);
    assert_eq!(health.2, 25);
    let inputs: Value = sqlx::query_scalar(include_str!("../../quality/inputs.sql"))
        .bind(f.scope.binding_id)
        .bind(now - time::Duration::days(1))
        .bind(now)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(inputs["live_quality"]["daily"]["automatic"]["lookups"], 1);
    assert_eq!(inputs["live_quality"]["daily"]["automatic"]["skipped"], 25);
    // A repeated leg of the same hook does not turn one prompt into two.
    f.retrieval
        .recall(&f.scope, &f.fence, q, true)
        .await
        .unwrap();
    // A failed request still belongs in the task-bearing denominator.
    sqlx::query("INSERT INTO memory_recall_observations(id,binding_id,automatic,deadline_at,finished_at,outcome,automatic_event_id,automatic_trigger,actor_id) VALUES($1,$2,true,now(),now(),'failed',$1,'task_boundary',$3)")
        .bind(Uuid::new_v4()).bind(f.scope.binding_id).bind(f.scope.actor_id).execute(&f.pool).await.unwrap();
    let prompts: Value = sqlx::query_scalar(include_str!("../../quality/automatic_tasks.sql"))
        .bind(f.scope.binding_id)
        .bind(OffsetDateTime::now_utc() + time::Duration::seconds(1))
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(prompts["boundary_events"], 2);
    assert!(prompts["boundary_nonempty"].as_i64().unwrap() <= 1);
    // Invalidated receipts cannot re-enter the denominator through observations.
    sqlx::query("UPDATE memory_retrieval_receipts SET invalidated=true WHERE binding_id=$1 AND automatic_trigger='task_boundary'")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let prompts: Value = sqlx::query_scalar(include_str!("../../quality/automatic_tasks.sql"))
        .bind(f.scope.binding_id)
        .bind(OffsetDateTime::now_utc() + time::Duration::seconds(1))
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(prompts["boundary_events"], 1);
    assert_eq!(prompts["boundary_nonempty"], 0);
}

#[test]
fn hook_event_identity_does_not_change_selection_identity() {
    let mut q = query();
    let original = super::super::replay::query_digest(&q).unwrap();
    q.automatic_event_id = Some(Uuid::new_v4());
    assert_eq!(original, super::super::replay::query_digest(&q).unwrap());
    q.automatic_event_id = Some(Uuid::new_v4());
    assert_eq!(original, super::super::replay::query_digest(&q).unwrap());
    q.query = "A different work query".into();
    assert_ne!(original, super::super::replay::query_digest(&q).unwrap());
}
