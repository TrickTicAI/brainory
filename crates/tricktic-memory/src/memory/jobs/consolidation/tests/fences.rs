use super::*;
use jobs::family::Family;
#[tokio::test]
async fn pause_between_checkpoints_revokes_output_and_never_resumes_it() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let job = f.submit(Options::default()).await;
    f.worker.run_one().await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET paused=true,policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert_eq!(f.state(job).await.0, "cancelled");
    assert!(sqlx::query_scalar::<_,bool>("SELECT snapshot IS NULL AND facts IS NULL AND reference IS NULL FROM memory_consolidation_runs").fetch_one(&f.pool).await.unwrap());
    sqlx::query("UPDATE memory_item_store_state SET paused=false,policy_epochs=ARRAY[3,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert!(!f.worker.run_one().await.unwrap());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
    assert_eq!(f.count("memory_write_candidates").await, 0);
}
#[tokio::test]
async fn completed_candidates_cannot_promote_after_pause_or_source_revocation() {
    if skip() {
        return;
    }
    for pause in [true, false] {
        let f = Fixture::new().await;
        *f.fake.quality.lock().unwrap() =
            json!({"score":0.4,"reason":"Additional evidence required."});
        f.submit(Options::default()).await;
        f.drain().await;
        let c = f.candidate().await;
        if pause {
            sqlx::query("UPDATE memory_item_store_state SET paused=true,policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
                .bind(f.scope.binding_id)
                .execute(&f.pool)
                .await
                .unwrap();
            sqlx::query("UPDATE memory_item_store_state SET paused=false,policy_epochs=ARRAY[3,1,1] WHERE binding_id=$1")
                .bind(f.scope.binding_id)
                .execute(&f.pool)
                .await
                .unwrap();
        } else {
            let mut replacement = f.record.clone();
            replacement.content = "The source was revised by the owner.".into();
            f.store
                .edit(
                    &f.scope,
                    &f.fence,
                    &f.record.id,
                    Uuid::new_v4(),
                    "source-change",
                    crate::memory::store::items::Edit {
                        expected_revision: 1,
                        replacement,
                        applicability_confirmation: None,
                    },
                )
                .await
                .unwrap();
        }
        assert!(f.restore(&c).await.is_err());
        assert_eq!(
            f.count("memory_item_versions").await,
            if pause { 1 } else { 2 }
        );
    }
}
#[tokio::test]
async fn capture_revocation_fences_queued_work_and_completed_review() {
    if skip() {
        return;
    }
    for completed in [false, true] {
        // Exercise revocation, not the fixture's one-second provider deadline.
        // The provider window includes real database admission/accounting on CI.
        let mut f = Fixture::with_provider_timeout(10_000).await;
        let (r, source) = f.capture().await;
        f.reference = r;
        *f.fake.quality.lock().unwrap() =
            json!({"score":0.4,"reason":"Additional evidence required."});
        let job = f.submit(Options::default()).await;
        if completed {
            f.drain().await;
            assert_eq!(f.state(job).await, ("succeeded".into(), None));
        }
        sqlx::query("UPDATE memory_capture_sources SET excluded=true WHERE id=$1")
            .bind(source)
            .execute(&f.pool)
            .await
            .unwrap();
        if completed {
            assert!(f.review(&f.candidate().await).await.is_err());
        } else {
            assert_eq!(f.state(job).await.0, "cancelled");
            assert!(!f.worker.run_one().await.unwrap());
            assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0);
        }
    }
}
#[tokio::test]
async fn output_erasure_scrubs_model_and_processing_copies_and_preserves_safe_history() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    *f.fake.quality.lock().unwrap() = json!({"score":0.4,"reason":"Additional evidence required."});
    let job = f.submit(Options::default()).await;
    f.drain().await;
    let c = f.candidate().await;
    let ledger = f.erase(c.proposal.record.lineage_id, None).await;
    assert!(f
        .service
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    assert!(f
        .service
        .erase_batch(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    let copies: (bool,bool)=sqlx::query_as("SELECT r.snapshot IS NULL AND r.facts IS NULL,d.payload IS NULL AND d.candidate_id IS NULL AND d.target_id IS NULL FROM memory_consolidation_runs r JOIN memory_consolidation_decisions d ON d.job_id=r.job_id WHERE r.job_id=$1").bind(job).fetch_one(&f.pool).await.unwrap();
    assert_eq!(copies, (true, true));
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM memory_provider_usage WHERE response IS NOT NULL"
        )
        .fetch_one(&f.pool)
        .await
        .unwrap(),
        0
    );
    assert!(f.restore(&c).await.is_err());
    let page = f
        .service
        .export_page(&f.scope, &f.fence, None)
        .await
        .unwrap();
    assert!(!page.to_string().contains("dedicated scratch database"));
    assert_eq!(f.count("memory_consolidation_decisions").await, 1);
    assert_eq!(f.count("memory_item_versions").await, 1);
}
#[tokio::test]
async fn late_adapter_reply_is_fenced_before_next_checkpoint_and_write() {
    if skip() {
        return;
    }
    for erase in [false, true] {
        let f = Fixture::new().await;
        let job = f.submit(Options::default()).await;
        f.fake.behavior.store(2, Ordering::SeqCst);
        let claim = f.worker.claim().await.unwrap().unwrap();
        let execution = f.worker.execute(claim);
        let change = async {
            f.fake.started.notified().await;
            // Long generation calls release admission locks. Acknowledge the
            // policy/erasure change before allowing the late adapter reply.
            if erase {
                f.erase(
                    f.record.lineage_id,
                    Some(f.reference.sources[0].incarnation),
                )
                .await;
            } else {
                sqlx::query(
                    "UPDATE memory_item_store_state SET paused=true,policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1",
                )
                .bind(f.scope.binding_id)
                .execute(&f.pool)
                .await
                .unwrap();
            }
            f.fake.release.notify_one();
        };
        let race = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(execution, change)
        })
        .await;
        let (result, ()) = race.unwrap_or_else(|_| {
            panic!(
                "late-reply fence did not complete; adapter calls: {}",
                f.fake.calls.load(Ordering::SeqCst)
            )
        });
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
        assert_eq!(f.state(job).await.0, "cancelled", "execution: {result:?}");
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT checkpoint FROM memory_jobs WHERE id=$1")
                .bind(job)
                .fetch_one(&f.pool)
                .await
                .unwrap(),
            0
        );
        assert_eq!(f.count("memory_write_candidates").await, 0);
        assert_eq!(f.count("memory_item_versions").await, 1);
        assert!(!f.worker.run_one().await.unwrap());
    }
}
#[tokio::test]
async fn repair_of_restored_copy_requires_committed_ledger() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert!(f
        .service
        .erase_batch(&f.scope, &f.fence, Uuid::new_v4())
        .await
        .is_err());
    let ledger = f
        .erase(
            f.record.lineage_id,
            Some(f.reference.sources[0].incarnation),
        )
        .await;
    sqlx::query("UPDATE memory_consolidation_runs SET snapshot='{}',facts='[]' WHERE job_id=$1")
        .bind(job)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(!f
        .service
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    assert!(f
        .service
        .erase_batch(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
}

#[tokio::test]
async fn read_only_grant_can_verify_but_cannot_repair_restored_copies() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    let job = f.submit(Options::default()).await;
    f.drain().await;
    let ledger = f
        .erase(
            f.record.lineage_id,
            Some(f.reference.sources[0].incarnation),
        )
        .await;
    sqlx::query("UPDATE memory_consolidation_runs SET snapshot='{}' WHERE job_id=$1")
        .bind(job)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE memory_facade_grants SET read_only=true WHERE binding_id=$1 AND actor_id=$2",
    )
    .bind(f.scope.binding_id)
    .bind(f.scope.actor_id)
    .execute(&f.pool)
    .await
    .unwrap();
    f.scope.read_only = true;
    assert!(!f
        .service
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    assert!(f
        .service
        .erase_batch(&f.scope, &f.fence, ledger)
        .await
        .is_err());
    assert!(!f
        .service
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
}
