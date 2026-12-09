use super::*;
use diagnostics::{Budget, Window, TEST_WINDOW};

async fn learning() -> Fixture {
    let mut f = fixture().await;
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    f
}
fn window(f: &Fixture) -> Window {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    Window {
        start: now - 1,
        end: now + 3600,
        bindings: vec![f.scope.binding_id],
        budget: Budget::Legacy,
    }
}
async fn evidence(f: &Fixture, reply: &Value) -> Option<Value> {
    sqlx::query_scalar("SELECT snapshot#>'{automatic_gate,causal_evidence}' FROM memory_retrieval_receipts WHERE id=$1")
        .bind(serde_json::from_value::<Uuid>(reply["recall_id"].clone()).unwrap()).fetch_one(&f.pool).await.unwrap()
}
#[tokio::test]
async fn mem115_window_cap_survives_cache_restart_and_erasure() {
    let mut f = learning().await;
    let w = window(&f);
    TEST_WINDOW.scope(Some(w), async {
        for n in 1..=12 {
            let reply = f.retrieval.recall(&f.scope,&f.fence,query(),true).await.unwrap();
            assert_eq!(reply["items"].as_array().unwrap().len(),1);
            assert_eq!(evidence(&f,&reply).await.unwrap()["collection"]["slot"],n);
        }
        // Recreate the retrieval object (no process-local budget), then erase
        // the diagnostic payloads. Existing receipt rows still spend slots.
        f.retrieval = Retrieval { store:f.store.clone(), provider:None };
        sqlx::query("UPDATE memory_retrieval_receipts SET invalidated=true,snapshot=NULL,query_text=NULL,recall_request=NULL WHERE binding_id=$1")
            .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
        let reply = f.retrieval.recall(&f.scope,&f.fence,query(),true).await.unwrap();
        assert_eq!(reply["items"].as_array().unwrap().len(),1);
        assert!(evidence(&f,&reply).await.is_none());
    }).await;
}
#[tokio::test]
async fn mem115_window_off_expired_wrong_binding_and_probe_keep_results() {
    let f = learning().await;
    let w = window(&f);
    for config in [
        None,
        Some(Window {
            end: w.start,
            ..w.clone()
        }),
        Some(Window {
            bindings: vec![Uuid::new_v4()],
            ..w.clone()
        }),
    ] {
        TEST_WINDOW
            .scope(config, async {
                let reply = f
                    .retrieval
                    .recall(&f.scope, &f.fence, query(), true)
                    .await
                    .unwrap();
                assert_eq!(reply["items"].as_array().unwrap().len(), 1);
                assert!(evidence(&f, &reply).await.is_none());
            })
            .await;
    }
    TEST_WINDOW
        .scope(Some(w), async {
            let mut q = query();
            q.query_source = Some("probe".into());
            let reply = f
                .retrieval
                .recall(&f.scope, &f.fence, q, true)
                .await
                .unwrap();
            assert!(evidence(&f, &reply).await.is_none());
        })
        .await;
}
#[tokio::test]
async fn mem115_concurrent_final_slot_cannot_exceed_cap() {
    let f = learning().await;
    let w = window(&f);
    TEST_WINDOW
        .scope(Some(w.clone()), async {
            for _ in 0..11 {
                f.retrieval
                    .recall(&f.scope, &f.fence, query(), true)
                    .await
                    .unwrap();
            }
        })
        .await;
    let run = || {
        TEST_WINDOW.scope(Some(w.clone()), async {
            f.retrieval
                .recall(&f.scope, &f.fence, query(), true)
                .await
                .unwrap()
        })
    };
    let (a, b) = tokio::join!(run(), run());
    assert_eq!(a["items"].as_array().unwrap().len(), 1);
    assert_eq!(b["items"].as_array().unwrap().len(), 1);
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1 AND snapshot#>'{automatic_gate,causal_evidence}' IS NOT NULL")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(count, 12);
}

#[tokio::test]
async fn mem123_nonlearning_request_is_not_admitted_to_candidate_diagnostics() {
    let f = learning().await;
    TEST_WINDOW
        .scope(Some(window(&f)), async {
            let mut q = query();
            q.query = "Repair database backup [redacted secret]".into();
            let mut a = f
                .store
                .access(&f.scope, &f.fence, "recall", false)
                .await
                .unwrap();
            assert!(
                !diagnostics::eligible(&mut a, &q).await.unwrap(),
                "non-learning request must not perform diagnostic candidate work"
            );
        })
        .await;
}

#[tokio::test]
async fn mem123_eligible_budget_preserves_nonlearning_and_erase_evidence() {
    for budget in [Budget::Legacy, Budget::Eligible] {
        let f = learning().await;
        let w = Window {
            budget,
            ..window(&f)
        };
        TEST_WINDOW.scope(Some(w), async {
            for _ in 0..12 {
                let mut q = query();
                q.query = "Repair database backup [redacted secret]".into();
                let reply = f.retrieval.recall(&f.scope, &f.fence, q, true).await.unwrap();
                assert!(evidence(&f, &reply).await.is_none());
            }
            let reply = f.retrieval.recall(&f.scope, &f.fence, query(), true).await.unwrap();
            assert_eq!(evidence(&f, &reply).await.is_some(), budget == Budget::Eligible);
            if budget == Budget::Eligible {
                assert_eq!(evidence(&f, &reply).await.unwrap()["collection"]["slot"], 1);
                for _ in 1..12 {
                    f.retrieval.recall(&f.scope, &f.fence, query(), true).await.unwrap();
                }
                sqlx::query("UPDATE memory_retrieval_receipts SET invalidated=true,learning_allowed=false,snapshot=NULL,query_text=NULL,recall_request=NULL WHERE binding_id=$1")
                    .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
                let reply = f.retrieval.recall(&f.scope, &f.fence, query(), true).await.unwrap();
                assert!(evidence(&f, &reply).await.is_none());
                let reserved: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1 AND diagnostic_admission='reserved'")
                    .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
                assert_eq!(reserved, 12);
            }
        }).await;
    }
}

#[tokio::test]
async fn mem123_duplicate_and_concurrent_reservations() {
    let f = learning().await;
    let w = Window {
        budget: Budget::Eligible,
        ..window(&f)
    };
    let event = Uuid::new_v4();
    TEST_WINDOW.scope(Some(w.clone()), async {
        for _ in 0..2 {
            let mut q = query(); q.automatic_event_id = Some(event);
            f.retrieval.recall(&f.scope, &f.fence, q, true).await.unwrap();
        }
        let counts: (i64, i64) = sqlx::query_as("SELECT count(*) FILTER(WHERE diagnostic_admission='reserved'), count(*) FILTER(WHERE diagnostic_admission='duplicate') FROM memory_retrieval_receipts WHERE binding_id=$1")
            .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
        assert_eq!(counts, (1, 1));
        for _ in 1..11 { f.retrieval.recall(&f.scope, &f.fence, query(), true).await.unwrap(); }
    }).await;
    let run = || {
        TEST_WINDOW.scope(Some(w.clone()), async {
            f.retrieval
                .recall(&f.scope, &f.fence, query(), true)
                .await
                .unwrap()
        })
    };
    tokio::join!(run(), run());
    let reserved: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1 AND diagnostic_admission='reserved'")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(reserved, 12);
}

#[tokio::test]
async fn mem123_read_only_and_excluded_source_never_collect() {
    let f = learning().await;
    let w = Window {
        budget: Budget::Eligible,
        ..window(&f)
    };
    let session = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage,excluded) VALUES($1,$2,$3,$4,$1,$1,$5,'{}','codex',$1,$1,true)")
        .bind(Uuid::new_v4()).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(session).bind(f.scope.repository_id)
        .execute(&f.pool).await.unwrap();
    TEST_WINDOW
        .scope(Some(w), async {
            let mut q = query();
            q.session_id = Some(session);
            let mut a = f
                .store
                .access(&f.scope, &f.fence, "recall", false)
                .await
                .unwrap();
            assert!(!diagnostics::eligible(&mut a, &q).await.unwrap());
            drop(a);
            let reply = f
                .retrieval
                .recall(&f.scope, &f.fence, q, true)
                .await
                .unwrap();
            assert!(evidence(&f, &reply).await.is_none());
            sqlx::query("UPDATE memory_item_store_state SET mode='read_only',policy_epochs=ARRAY[3,1,1] WHERE binding_id=$1")
                .bind(f.scope.binding_id)
                .execute(&f.pool)
                .await
                .unwrap();
            let fence = Fence {
                mode: Mode::ReadOnly,
            policy_epochs: vec![3, 1, 1],
                ..f.fence.clone()
            };
            let reply = f
                .retrieval
                .recall(&f.scope, &fence, query(), true)
                .await
                .unwrap();
            assert!(evidence(&f, &reply).await.is_none());
            let marker: Option<String> = sqlx::query_scalar(
                "SELECT diagnostic_admission FROM memory_retrieval_receipts WHERE id=$1",
            )
            .bind(serde_json::from_value::<Uuid>(reply["recall_id"].clone()).unwrap())
            .fetch_one(&f.pool)
            .await
            .unwrap();
            assert!(marker.is_none());
        })
        .await;
}

#[tokio::test]
async fn mem185_benchmark_budget_records_every_lookup_of_a_run() {
    let f = learning().await;
    let w = Window {
        budget: Budget::Benchmark,
        ..window(&f)
    };
    TEST_WINDOW
        .scope(Some(w), async {
            for n in 1..=14 {
                let reply = f
                    .retrieval
                    .recall(&f.scope, &f.fence, query(), true)
                    .await
                    .unwrap();
                assert_eq!(reply["items"].as_array().unwrap().len(), 1);
                let e = evidence(&f, &reply)
                    .await
                    .expect("past the twelve-slot cap");
                assert_eq!(e["collection"]["slot"], n);
                assert_eq!(e["collection"]["cap"], diagnostics::BENCHMARK_SLOTS);
                assert_eq!(e["collection"]["budget"], "benchmark_copy_reservations/v1");
            }
        })
        .await;
    let reserved: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1 AND diagnostic_admission='reserved'")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(reserved, 14);
}
