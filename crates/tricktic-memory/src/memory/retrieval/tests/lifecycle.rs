//! EX-95: reviewed recall cases and the offline evaluation snapshot against a
//! correction and an erasure of their target. Neither keeps delivering the
//! superseded revision as current nor anything of an erased memory.
use super::*;
use crate::memory::{
    quality::{Case, Quality},
    store::items::{formatted, Edit},
};

fn delivered(v: &Value) -> Vec<String> {
    v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn cases_and_evaluation_never_deliver_a_corrected_or_erased_target() {
    let mut f = fixture().await;
    f.scope.capabilities.push("memory.manage_cases".into());
    sqlx::query("UPDATE memory_facade_grants SET capabilities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    let quality = Quality::new(f.store.clone());
    let first = f.record.id.clone();
    let recalled = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    assert_eq!(delivered(&recalled), vec![first.clone()]);
    let saved = quality
        .save_case(
            &f.scope,
            &f.fence,
            None,
            0,
            Case {
                source_receipt: serde_json::from_value(recalled["recall_id"].clone()).unwrap(),
                query: query(),
                expected_ids: vec![first.clone()],
                expected_abstention: false,
                reviewed: true,
                review_note: "Owner-reviewed synthetic target".into(),
            },
        )
        .await
        .unwrap();
    let case: Uuid = serde_json::from_value(saved["id"].clone()).unwrap();
    assert_eq!(
        quality
            .replay_case(&f.scope, &f.fence, case, 1, false)
            .await
            .unwrap()["passed"],
        true
    );
    let mut pinned = query();
    pinned.as_of = Some(formatted(time::OffsetDateTime::now_utc()));
    let snapshot = f
        .retrieval
        .evaluation_snapshot(&f.scope, &f.fence, &pinned)
        .await
        .unwrap();
    assert_eq!(
        delivered(
            &f.retrieval
                .evaluate(&f.scope, &f.fence, pinned.clone(), &snapshot)
                .await
                .unwrap()
        ),
        vec![first.clone()]
    );

    // Correction: the pinned replay and evaluation stop; the current corpus
    // no longer returns the superseded version as a passing target.
    let mut replacement = f.record.clone();
    replacement.content = "Corrected synthetic durable fact".into();
    let second = f
        .store
        .edit(
            &f.scope,
            &f.fence,
            &first,
            Uuid::new_v4(),
            "mem95-correct",
            Edit {
                expected_revision: 1,
                replacement,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap()
        .item_id;
    assert_eq!(
        quality
            .replay_case(&f.scope, &f.fence, case, 1, false)
            .await
            .unwrap()["status"],
        "unavailable"
    );
    let current = quality
        .current_case(&f.scope, &f.fence, case, 1)
        .await
        .unwrap();
    assert_eq!(current["passed"], false, "{current}");
    assert_eq!(
        f.retrieval
            .evaluate(&f.scope, &f.fence, pinned.clone(), &snapshot)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let mut now = query();
    now.as_of = Some(formatted(time::OffsetDateTime::now_utc()));
    let snapshot = f
        .retrieval
        .evaluation_snapshot(&f.scope, &f.fence, &now)
        .await
        .unwrap();
    let evaluated = f
        .retrieval
        .evaluate(&f.scope, &f.fence, now.clone(), &snapshot)
        .await
        .unwrap();
    assert_eq!(delivered(&evaluated), vec![second.clone()]);

    // Erasure of the lineage: the case and its reports go, the pinned
    // evaluation refuses, and a fresh one delivers neither revision.
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,1,$4)").bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(Uuid::new_v4()).bind(f.record.lineage_id).execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=1 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let stale = f.fence.clone();
    f.fence.deletion_watermark = 1;
    assert!(f
        .retrieval
        .evaluate(&f.scope, &stale, now.clone(), &snapshot)
        .await
        .is_err());
    assert_eq!(
        f.retrieval
            .evaluate(&f.scope, &f.fence, now.clone(), &snapshot)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        quality
            .replay_case(&f.scope, &f.fence, case, 1, false)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        quality
            .current_case(&f.scope, &f.fence, case, 1)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert!(quality.cases(&f.scope, &f.fence).await.unwrap()["cases"]
        .as_array()
        .unwrap()
        .is_empty());
    let reports: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_quality_case_replays WHERE case_id=$1 AND report IS NOT NULL",
    )
    .bind(case)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(reports, 0);
    let mut later = query();
    later.as_of = Some(formatted(time::OffsetDateTime::now_utc()));
    let snapshot = f
        .retrieval
        .evaluation_snapshot(&f.scope, &f.fence, &later)
        .await
        .unwrap();
    let evaluated = f
        .retrieval
        .evaluate(&f.scope, &f.fence, later, &snapshot)
        .await
        .unwrap();
    let text = evaluated.to_string();
    assert!(!text.contains(&first) && !text.contains(&second), "{text}");
    let recalled = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    assert!(delivered(&recalled).is_empty(), "{recalled}");
}
