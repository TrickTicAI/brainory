//! A capped replay uses the normal dispatcher. The test Claude adapter is in-process.
use super::*;

async fn failed_capture(f: &Fixture) -> (Uuid, Uuid) {
    let (reference, _) = f
        .capture_phase(
            "Use the dedicated scratch database for worker validation.",
            "final",
        )
        .await;
    let part = reference.sources[0].id.parse::<Uuid>().unwrap();
    f.worker.dispatch_learning().await.unwrap();
    let old: Uuid = sqlx::query_scalar("SELECT job_id FROM memory_learning_queue WHERE subject=$1")
        .bind(part.to_string())
        .fetch_one(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_jobs SET state='failed',reason='permanent' WHERE id=$1")
        .bind(old)
        .execute(&f.pool)
        .await
        .unwrap();
    (old, part)
}

async fn budget(f: &Fixture, cap: i32) -> Uuid {
    sqlx::query_scalar("INSERT INTO memory_capture_recovery_runs(id,manifest_sha256,backup_sha256,call_cap) VALUES(gen_random_uuid(),repeat('a',64),repeat('b',64),$1) RETURNING id")
        .bind(cap).fetch_one(&f.pool).await.unwrap()
}

async fn enroll(f: &Fixture, run: Uuid, old: Uuid, part: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT memory_enroll_capture_recovery($1,$2,$3)")
        .bind(run)
        .bind(old)
        .bind(part)
        .execute(&f.pool)
        .await?;
    Ok(())
}

async fn attempt(f: &Fixture, job: Uuid) -> u64 {
    let effect: Uuid = sqlx::query_scalar("INSERT INTO memory_provider_usage(id,tenant_id,binding_id,actor_id,surface,assignment_revision,assignment,state,purpose,requests_reserved,reserved_microusd,lineages,incarnations,expires_at,job_id) VALUES(gen_random_uuid(),$1,$2,$3,'memory.distill',1,'{\"provider\":\"claude-subscription\"}','reserved','learning',1,0,'{}','{}',clock_timestamp()+interval '1 day',$4) RETURNING id")
        .bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(job)
        .fetch_one(&f.pool).await.unwrap();
    sqlx::query("UPDATE memory_provider_usage SET state='dispatched',attempts=1 WHERE id=$1")
        .bind(effect)
        .execute(&f.pool)
        .await
        .unwrap()
        .rows_affected()
}

async fn judge_job(f: &Fixture, candidate: &str) -> Uuid {
    sqlx::query_scalar("INSERT INTO memory_jobs(id,binding_id,actor_id,kind,version,request_key,lineages,incarnations,state,reference) VALUES(gen_random_uuid(),$1,$2,'memory.agent_write_judge',1,gen_random_uuid(),'{}','{}','queued',$3) RETURNING id")
      .bind(f.scope.binding_id).bind(f.scope.actor_id).bind(json!({"sources":[{"family":"agent_writes","id":candidate}]}))
      .fetch_one(&f.pool).await.unwrap()
}

#[tokio::test]
async fn capture_recovery_budget_and_selective_reversal() {
    if skip() {
        return;
    }
    let f = Fixture::with_generation_provider(10_000, "claude-subscription").await;
    let (old, part) = failed_capture(&f).await;
    let run = budget(&f, 3).await;
    enroll(&f, run, old, part).await.unwrap();
    enroll(&f, run, old, part).await.unwrap();
    assert_eq!(f.state(old).await.0, "failed");
    f.worker.dispatch_learning().await.unwrap();
    let root: Uuid =
        sqlx::query_scalar("SELECT job_id FROM memory_capture_recovery_jobs WHERE root_job")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    f.drain().await;
    assert_eq!(f.state(root).await.0, "succeeded");
    let charged: i32 =
        sqlx::query_scalar("SELECT calls_charged FROM memory_capture_recovery_runs WHERE id=$1")
            .bind(run)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(charged, 2);
    let c = f.candidate().await;
    let child = judge_job(&f, &c.id).await;
    let (one, two) = tokio::join!(attempt(&f, root), attempt(&f, child));
    assert_eq!(one + two, 1);
    assert_eq!(attempt(&f, child).await, 0);
    let retried_judge = judge_job(&f, &c.id).await;
    assert_eq!(attempt(&f, retried_judge).await, 0);
    let reattempt = sqlx::query("UPDATE memory_provider_usage SET state='dispatched',attempts=2 WHERE id=(SELECT id FROM memory_provider_usage WHERE job_id IN ($1,$2) AND state='dispatched' LIMIT 1)")
        .bind(root).bind(child).execute(&f.pool).await.unwrap();
    assert_eq!(reattempt.rows_affected(), 0);
    enroll(&f, run, old, part).await.unwrap();
    assert_eq!(attempt(&f, root).await, 0);
    assert_eq!(attempt(&f, old).await, 1);
    let sql = include_str!("../../../../../../../scripts/ops/capture-recovery-receipt.sql")
        .replace("RUN_UUID", &run.to_string());
    let receipt: Value = sqlx::query_scalar(&sql).fetch_one(&f.pool).await.unwrap();
    assert_eq!(receipt["jobs"].as_array().unwrap().len(), 3);
    let versions = receipt["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 1);
    let id = versions[0]["id"].as_str().unwrap();
    assert_ne!(id, f.record.id);
    let mut tx = f.pool.begin().await.unwrap();
    let before = write::current_target(
        &mut tx,
        &f.reference,
        &Target {
            id: id.into(),
            revision: 1,
        },
    )
    .await
    .unwrap()
    .unwrap();
    write::archive(&mut tx, &f.reference, &before, None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let status: String = sqlx::query_scalar(
        "SELECT status FROM memory_item_versions WHERE lineage_id=$1 AND is_latest",
    )
    .bind(before.lineage_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(status, "archived");
    let unchanged: bool = sqlx::query_scalar(
        "SELECT is_latest AND status='active' FROM memory_item_versions WHERE id=$1",
    )
    .bind(&f.record.id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(unchanged);
}

#[tokio::test]
async fn capture_recovery_refuses_revoked_source() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let (old, part) = failed_capture(&f).await;
    let run = budget(&f, 1).await;
    sqlx::query("UPDATE memory_capture_admissions SET revoked=true WHERE id=(SELECT admission_id FROM memory_capture_handoffs WHERE id=$1)")
       .bind(part).execute(&f.pool).await.unwrap();
    enroll(&f, run, old, part).await.unwrap();
    assert_eq!(f.count("memory_capture_recovery_refusals").await, 1);
    assert_eq!(f.count("memory_capture_recovery_parts").await, 0);
    // The existing policy trigger cancels the historical job at revocation.
    assert_eq!(f.state(old).await.0, "cancelled");
}
