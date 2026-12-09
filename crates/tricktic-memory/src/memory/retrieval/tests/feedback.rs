use super::*;

#[tokio::test]
async fn explicit_marks_keep_shown_versions_and_reject_excluded_receipts() {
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
    let session = Uuid::new_v4();
    let mut q = query();
    q.session_id = Some(session);
    let recalled = f
        .retrieval
        .recall(&f.scope, &f.fence, q, true)
        .await
        .unwrap();
    let feedback = Feedback::new(f.store.clone());
    let args =
        json!({"memory_item_id":f.record.id,"recall_id":recalled["recall_id"],"verdict":"useful"});
    let mut replacement = f.record.clone();
    replacement.content = "Updated synthetic durable fact".into();
    f.store
        .edit(
            &f.scope,
            &f.fence,
            &f.record.id,
            Uuid::new_v4(),
            "supersede-before-mark",
            crate::memory::store::items::Edit {
                expected_revision: 1,
                replacement,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
    feedback
        .tool(&f.scope, &f.fence, "shown-historical-version", &args)
        .await
        .unwrap();
    let revision: i64 = sqlx::query_scalar(
        "SELECT item_revision FROM memory_feedback WHERE binding_id=$1 AND source='explicit.v1'",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(revision, 1);
    // Every eligibility guard remains active, even with a known original pair.
    for column in ["withheld", "invalidated"] {
        sqlx::query(&format!(
            "UPDATE memory_retrieval_receipts SET {column}=true WHERE binding_id=$1"
        ))
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
        assert_eq!(
            feedback
                .tool(&f.scope, &f.fence, column, &args)
                .await
                .unwrap_err(),
            Error::Denied
        );
        sqlx::query(&format!(
            "UPDATE memory_retrieval_receipts SET {column}=false WHERE binding_id=$1"
        ))
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    }
    // A late capture exclusion also blocks marks on an earlier startup receipt.
    sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage,excluded) VALUES($1,$2,$3,$4,$1,$1,$5,'{}','codex',$1,$1,true)")
        .bind(Uuid::new_v4()).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(session)
        .bind(f.scope.repository_id).execute(&f.pool).await.unwrap();
    assert_eq!(
        feedback
            .tool(&f.scope, &f.fence, "late-exclusion", &args)
            .await
            .unwrap_err(),
        Error::Denied
    );
    let eligible: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_feedback_eligible WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(eligible, 0);
}
use crate::memory::feedback::{Feedback, Label};
#[tokio::test]
async fn repeated_judged_misses_cool_only_the_current_query_cluster() {
    let mut f = fixture().await;
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    for _ in 0..2 {
        let r = f
            .retrieval
            .recall(&f.scope, &f.fence, query(), false)
            .await
            .unwrap();
        let receipt: Uuid = serde_json::from_value(r["recall_id"].clone()).unwrap();
        sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id) VALUES(gen_random_uuid(),$1,$2,$3,$4,1,'judged.v1','negative',-1,$5)")
            .bind(f.scope.binding_id).bind(f.scope.tenant_id).bind(receipt).bind(&f.record.id).bind(f.scope.actor_id).execute(&f.pool).await.unwrap();
    }
    sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let cooled = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    assert!(cooled["items"].as_array().unwrap().is_empty());
    let mut different = query();
    different.query = "synthetic durable fact query".into();
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, different, false)
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let mut historic = query();
    historic.as_of = Some(crate::memory::store::items::formatted(
        OffsetDateTime::now_utc() - time::Duration::hours(1),
    ));
    assert_eq!(
        f.retrieval
            .recall_for(&f.scope, &f.fence, historic, false, Purpose::RecallTest)
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "historical recall does not consume future feedback"
    );
}
#[tokio::test]
async fn explicit_feedback_is_receipt_bound_replay_safe_and_invalidates_cache() {
    let mut f = fixture().await;
    f.scope.capabilities.push("memory.mark_useful".into());
    sqlx::query("UPDATE memory_facade_grants SET capabilities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    let value = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    let id = value["recall_id"].as_str().unwrap().parse().unwrap();
    let feedback = Feedback::new(f.store.clone());
    let label = Label {
        receipt_id: id,
        item_id: f.record.id.clone(),
        expected_revision: 1,
        signal: "negative".into(),
        score: -1.0,
    };
    feedback
        .explicit(
            &f.scope,
            &f.fence,
            "mixed-first",
            Label {
                signal: "mixed".into(),
                score: 0.25,
                ..label.clone()
            },
        )
        .await
        .unwrap();
    let mixed: (f64, bool) = sqlx::query_as(
        "SELECT score,authoritative FROM memory_feedback_scores WHERE binding_id=$1 AND item_id=$2",
    )
    .bind(f.scope.binding_id)
    .bind(&f.record.id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        mixed,
        (0.25, false),
        "mixed-only labels do not enable the independent relevance gate"
    );
    let saved = feedback
        .explicit(&f.scope, &f.fence, "negative-1", label.clone())
        .await
        .unwrap();
    assert_eq!(
        feedback
            .explicit(&f.scope, &f.fence, "negative-1", label.clone())
            .await
            .unwrap(),
        saved
    );
    let score: f64 = sqlx::query_scalar(
        "SELECT score FROM memory_feedback_scores WHERE binding_id=$1 AND item_id=$2",
    )
    .bind(f.scope.binding_id)
    .bind(&f.record.id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(score, -1.0);
    sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id) VALUES(gen_random_uuid(),$1,$2,$3,$4,1,'judged.v1','positive',1,$5)")
        .bind(f.scope.binding_id).bind(f.scope.tenant_id).bind(id).bind(&f.record.id).bind(f.scope.actor_id).execute(&f.pool).await.unwrap();
    let score: f64 = sqlx::query_scalar(
        "SELECT score FROM memory_feedback_scores WHERE binding_id=$1 AND item_id=$2",
    )
    .bind(f.scope.binding_id)
    .bind(&f.record.id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        score, -1.0,
        "later weaker labels cannot overwrite an explicit verdict"
    );
    let report = crate::memory::quality::Quality::new(f.store.clone())
        .live_eval(&f.scope, &f.fence)
        .await
        .unwrap();
    assert_eq!(report["materialized_cases"], 1);
    assert_eq!(report["unavailable"], 0);
    assert_eq!(report["status"], "insufficient_cases");
    let current = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    assert_eq!(current["cache_hit"], false);
    for purpose in [Purpose::RecallTest, Purpose::Setup, Purpose::Internal] {
        let excluded = f
            .retrieval
            .recall_for(&f.scope, &f.fence, query(), false, purpose)
            .await
            .unwrap();
        let mut bad = label.clone();
        bad.receipt_id = excluded["recall_id"].as_str().unwrap().parse().unwrap();
        assert_eq!(
            feedback
                .explicit(&f.scope, &f.fence, "excluded", bad)
                .await
                .unwrap_err(),
            Error::Denied
        );
    }
    for (text, source) in [
        ("synthetic", "probe"),
        (
            "You are the memory usefulness judge: synthetic",
            "first_prompt",
        ),
    ] {
        let excluded = f
            .retrieval
            .recall(
                &f.scope,
                &f.fence,
                Recall {
                    query: text.into(),
                    query_source: Some(source.into()),
                    ..query()
                },
                false,
            )
            .await
            .unwrap();
        let receipt: Uuid = serde_json::from_value(excluded["recall_id"].clone()).unwrap();
        let state: (bool, String, Option<String>) = sqlx::query_as(
            "SELECT learning_allowed,purpose,query_text FROM memory_retrieval_receipts WHERE id=$1",
        )
        .bind(receipt)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(state, (false, "internal".into(), None));
    }
    let mut invalid = label;
    invalid.receipt_id = Uuid::new_v4();
    assert_eq!(
        feedback
            .explicit(&f.scope, &f.fence, "invented", invalid)
            .await
            .unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        feedback
            .calibration(&f.scope, &f.fence, false)
            .await
            .unwrap()["status"],
        "insufficient_contrast"
    );
}

#[tokio::test]
async fn judged_archival_is_reversible_history_and_erasure_is_not() {
    let mut f = empty_fixture().await;
    f.record.read_only = false;
    f.record.pinned = false;
    f.record.trust_tier = "derived_trusted".into();
    f.record.source_authority = "agent".into();
    f.record.created_by_actor_type = "agent".into();
    f.record.confidence = "likely".into();
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    for _ in 0..5 {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,created_at,learning_allowed) VALUES($1,$2,$3,'recall',1,$4,clock_timestamp()-interval '31 days',true)")
            .bind(id).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(json!([{"id":f.record.id,"revision":1}])).execute(&f.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id) VALUES(gen_random_uuid(),$1,$2,$3,$4,1,'judged.v1','negative',-1,$5)")
            .bind(f.scope.binding_id).bind(f.scope.tenant_id).bind(id).bind(&f.record.id).bind(f.scope.actor_id).execute(&f.pool).await.unwrap();
    }
    let feedback = Feedback::new(f.store.clone());
    assert_eq!(
        feedback.maintain(&f.scope, &f.fence).await.unwrap()["archived"],
        1
    );
    let old = f
        .store
        .detail(&f.scope, &f.fence, &f.record.id)
        .await
        .unwrap();
    let archived = old.successor_id.unwrap();
    assert_eq!(
        f.store
            .detail(&f.scope, &f.fence, &archived)
            .await
            .unwrap()
            .record
            .status,
        "archived"
    );
    let restored = feedback
        .restore_archive(&f.scope, &f.fence, &archived, 2, "restore")
        .await
        .unwrap();
    assert_eq!(restored["revision"], 3);
    assert_eq!(
        feedback
            .restore_archive(&f.scope, &f.fence, &archived, 2, "restore")
            .await
            .unwrap(),
        restored
    );
    assert_eq!(
        feedback.maintain(&f.scope, &f.fence).await.unwrap()["archived"],
        0
    );
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,1,$4)")
        .bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(Uuid::new_v4()).bind(f.record.lineage_id).execute(&f.pool).await.unwrap();
    assert!(feedback
        .restore_archive(&f.scope, &f.fence, &archived, 2, "restore")
        .await
        .is_err());
}
