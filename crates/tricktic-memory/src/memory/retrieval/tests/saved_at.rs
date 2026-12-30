//! EX-295: migration 20261225030100 on a filled database that is in use.
use super::*;
use crate::db::scratch::once_waiting;

const UNDO: &str = "DROP TRIGGER memory_item_saved_at ON memory_item_versions;
    DROP FUNCTION memory_item_saved_at();
    ALTER TABLE memory_item_versions DROP COLUMN saved_at_snapshot;";
const MIGRATION: &str =
    include_str!("../../../../../../migrations/20261225030100_recall_speed.sql");

async fn save(a: &mut Access, f: &Fixture, id: &str) {
    let mut v = version(f.record.clone());
    v.record.id = id.into();
    v.record.lineage_id = Uuid::new_v4();
    v.record.title = format!("synthetic {id}");
    v.sources[0].id = format!("source-{id}");
    a.insert(&v).await.unwrap();
}

async fn writer(f: &Fixture) -> Access {
    f.store
        .access(&f.scope, &f.fence, "memory.manage_content", true)
        .await
        .unwrap()
}

async fn number(f: &Fixture, id: &str) -> Option<i64> {
    sqlx::query_scalar("SELECT saved_at_snapshot FROM memory_item_versions WHERE id=$1")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_migration_waits_for_a_save_and_a_save_waits_for_it() {
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("savedat").await;
    let f = empty_fixture_with_pool(pool).await;
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    sqlx::raw_sql(UNDO).execute(&f.pool).await.unwrap();
    let rows = || {
        sqlx::query_scalar::<_, Value>(
            "SELECT to_jsonb(v)-'saved_at_snapshot' FROM memory_item_versions v WHERE id=$1",
        )
        .bind(&f.record.id)
        .fetch_one(&f.pool)
    };
    let before = rows().await.unwrap();
    // The previous release on a connection that stays open.
    let mut previous = f.pool.acquire().await.unwrap();
    const ALL: &str = "SELECT v.* FROM memory_item_versions v WHERE v.binding_id=$1";
    let read = sqlx::query(ALL).bind(f.scope.binding_id);
    assert_eq!(read.fetch_all(&mut *previous).await.unwrap().len(), 1);

    // One save has written its memory, but it is not committed.
    let mut first = writer(&f).await;
    save(&mut first, &f, "mem_before").await;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *first.tx)
        .await
        .unwrap();
    let migrate = async {
        let mut tx = f.pool.begin().await.unwrap();
        sqlx::raw_sql(MIGRATION).execute(&mut *tx).await.unwrap();
        tx
    };
    let commit = async {
        first.advance().await.unwrap();
        first.commit().await.unwrap();
    };
    let (migration, ()) = once_waiting(&f.pool, pid, migrate, commit).await;

    // The next one has taken its project, but writes only now: the migration is not
    // committed yet and the save waits for it, for nothing else.
    let mut migration = migration;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *migration)
        .await
        .unwrap();
    let mut second = writer(&f).await;
    let seen = second.snapshot;
    let commit = async { migration.commit().await.unwrap() };
    once_waiting(&f.pool, pid, save(&mut second, &f, "mem_after"), commit).await;
    second.advance().await.unwrap();
    second.commit().await.unwrap();

    // Memories from before keep NULL, every later one has the number of its save.
    assert_eq!(number(&f, &f.record.id).await, None);
    assert_eq!(number(&f, "mem_before").await, None);
    assert_eq!(number(&f, "mem_after").await, Some(seen));
    assert_eq!(rows().await.unwrap(), before);
    let found = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    for id in [&f.record.id, "mem_before", "mem_after"] {
        assert!(
            found["memory_item_ids"]
                .as_array()
                .unwrap()
                .contains(&json!(id)),
            "{id}"
        );
    }

    // A new column breaks `SELECT *` on a connection that has prepared it. So the
    // deployment stops the previous release first; it may come back on new ones.
    let read = sqlx::query(ALL).bind(f.scope.binding_id);
    let error = read.fetch_all(&mut *previous).await.unwrap_err();
    assert_eq!(error.as_database_error().unwrap().code().unwrap(), "0A000");
    let mut fresh = sqlx::Connection::connect_with(&*f.pool.connect_options())
        .await
        .map(|c: sqlx::PgConnection| c)
        .unwrap();
    let read = sqlx::query(ALL).bind(f.scope.binding_id);
    assert_eq!(read.fetch_all(&mut fresh).await.unwrap().len(), 3);
}

/// The previous release has one save that writes its memory before it takes the project
/// (`save_unchecked`), and it may run on this database after a rollback. So the trigger itself
/// has to wait for the writer who holds the project, and then read the number again.
#[tokio::test]
async fn an_insert_without_the_project_waits_and_carries_the_number_after_the_commit() {
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("savedalone").await;
    let f = empty_fixture_with_pool(pool).await;
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    let mut holder = f.pool.begin().await.unwrap();
    let (pid, raised): (i32, i64) = sqlx::query_as(
        "UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+5
         WHERE binding_id=$1 RETURNING pg_backend_pid(),snapshot_revision",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&mut *holder)
    .await
    .unwrap();
    let insert = async {
        sqlx::query(
            "INSERT INTO memory_item_versions(tenant_id,binding_id,id,lineage_id,revision,recorded_from,
                created_at,is_latest,status,sensitivity,applicability_key,payload)
             SELECT tenant_id,binding_id,'mem_alone',$2,1,recorded_from,created_at,true,status,sensitivity,
                applicability_key,payload||jsonb_build_object('id','mem_alone','lineage_id',$2)
             FROM memory_item_versions WHERE id=$1",
        )
        .bind(&f.record.id)
        .bind(Uuid::new_v4())
        .execute(&f.pool)
        .await
        .unwrap();
    };
    let commit = async { holder.commit().await.unwrap() };
    once_waiting(&f.pool, pid, insert, commit).await;
    assert_eq!(number(&f, "mem_alone").await, Some(raised));
}
