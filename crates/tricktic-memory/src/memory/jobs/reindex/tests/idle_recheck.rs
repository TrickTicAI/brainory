//! EX-296: the recheck of indexed memories reads the one memory it checks, as
//! often as before, and still finds an index entry that is wrong or gone.
use super::*;

/// Every memory is indexed and checked, and no work is left.
async fn settled(f: &Fixture) {
    query::serving(f).await;
    f.service.advance_continuous().await.unwrap();
    assert_eq!(
        states(f).await,
        vec![("indexed".into(), f.records.len() as i64)]
    );
}
async fn states(f: &Fixture) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT state,count(*) FROM memory_embedding_pending GROUP BY state ORDER BY state",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap()
}
/// Ten minutes later: the next check of every memory is due.
async fn later(f: &Fixture) {
    sqlx::query("UPDATE memory_embedding_pending SET available_at=available_at-interval '10 minutes',checked_at=checked_at-interval '10 minutes'")
        .execute(&f.pool)
        .await
        .unwrap();
}
async fn vectors(f: &Fixture) -> Vec<String> {
    sqlx::query_scalar("SELECT v.item_id FROM memory_retrieval_vectors v JOIN memory_embedding_vector_lineage l ON (l.tenant_id,l.item_id,l.model_space)=(v.tenant_id,v.item_id,v.model_space) JOIN memory_item_versions i ON i.tenant_id=v.tenant_id AND i.id=v.item_id WHERE l.lineage=i.lineage_id ORDER BY 1")
        .fetch_all(&f.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn every_memory_is_rechecked_every_ten_minutes() {
    let f = Fixture::new(12).await;
    settled(&f).await;
    let calls = f.fake.calls.load(Ordering::SeqCst);
    for _ in 0..2 {
        let next: Vec<bool> = sqlx::query_scalar("SELECT available_at-checked_at BETWEEN interval '599 seconds' AND interval '601 seconds' FROM memory_embedding_pending")
            .fetch_all(&f.pool)
            .await
            .unwrap();
        assert_eq!(next, vec![true; 12]);
        // Before its time nothing is checked, and then every memory once.
        assert_eq!(f.service.advance_continuous().await.unwrap(), 0);
        later(&f).await;
        assert_eq!(f.service.advance_continuous().await.unwrap(), 12);
        assert_eq!(states(&f).await, vec![("indexed".into(), 12)]);
    }
    // Looking costs nothing: no memory was embedded again.
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
}

#[tokio::test]
async fn a_recheck_finds_a_missing_index_entry() {
    let f = Fixture::new(5).await;
    settled(&f).await;
    let all = vectors(&f).await;
    sqlx::query("DELETE FROM memory_retrieval_vectors WHERE item_id=$1")
        .bind(&f.records[3].id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(vectors(&f).await.len(), 4);
    later(&f).await;
    f.service.advance_continuous().await.unwrap();
    f.drain().await;
    assert_eq!(vectors(&f).await, all);
}

#[tokio::test]
async fn a_recheck_finds_a_wrong_index_entry() {
    let f = Fixture::new(5).await;
    settled(&f).await;
    let all = vectors(&f).await;
    // The entry is there, but it was made for another memory.
    sqlx::query("UPDATE memory_embedding_vector_lineage SET lineage=$2 WHERE item_id=$1")
        .bind(&f.records[3].id)
        .bind(Uuid::new_v4())
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(vectors(&f).await.len(), 4);
    later(&f).await;
    f.service.advance_continuous().await.unwrap();
    f.drain().await;
    assert_eq!(vectors(&f).await, all);
}

#[tokio::test]
async fn a_recheck_reads_one_memory_and_not_the_project() {
    let f = Fixture::new(180).await;
    sqlx::query("ANALYZE memory_item_versions")
        .execute(&f.pool)
        .await
        .unwrap();
    let mut a = f.service.access(&f.scope, &f.fence, true).await.unwrap();
    // So small a table would be read as a whole for its size alone.
    sqlx::query("SET LOCAL enable_seqscan=off")
        .execute(&mut *a.tx)
        .await
        .unwrap();
    let mut read = vec![];
    let one = vec![f.records[7].id.clone()];
    for (item_ids, found) in [(one, 1), (vec![], 180)] {
        let rows = "SELECT seq_tup_read+idx_tup_fetch FROM pg_stat_xact_user_tables WHERE relname='memory_item_versions'";
        let before: i64 = sqlx::query_scalar(rows)
            .fetch_one(&mut *a.tx)
            .await
            .unwrap();
        let selection = Selection {
            item_ids,
            ..Default::default()
        };
        let sources = source::manifest(&mut a, &selection).await.unwrap();
        assert_eq!(sources.len(), found);
        assert!(sources.iter().any(|(_, r)| r.id == f.records[7].id));
        let after: i64 = sqlx::query_scalar(rows)
            .fetch_one(&mut *a.tx)
            .await
            .unwrap();
        read.push(after - before);
    }
    assert!(read[0] <= 5 && read[1] >= 180, "{read:?}");
}
