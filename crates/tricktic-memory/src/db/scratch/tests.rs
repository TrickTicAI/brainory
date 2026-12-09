use super::*;

async fn creator() -> PgConnection {
    let base = std::env::var("REMOTE_SESSION_TEST_DATABASE_URL").unwrap();
    let (server, _) = base.rsplit_once('/').unwrap();
    PgConnection::connect(&format!("{server}/postgres"))
        .await
        .unwrap()
}
async fn exists(name: &str) -> bool {
    let mut admin = creator().await;
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_database WHERE datname=$1)")
        .bind(name)
        .fetch_one(&mut admin)
        .await
        .unwrap()
}
async fn sweep() -> Vec<String> {
    let (reply, swept) = oneshot::channel();
    ask(Request::Sweep(reply), swept).await.unwrap()
}

#[tokio::test]
async fn scratch_database_is_removed_when_its_owner_ends() {
    let (pool, scratch) = ScratchDatabase::migrated("owned").await;
    let name = scratch.name.clone();
    assert!(exists(&name).await);
    // An open connection must not keep the database alive.
    let _held = pool.acquire().await.unwrap();
    drop(scratch);
    assert!(!exists(&name).await);
}

#[tokio::test]
async fn a_database_force_cannot_drop_is_still_removed() {
    // The path taken when autovacuum is at work in the database.
    let (pool, scratch) = ScratchDatabase::migrated("evicted").await;
    let _held = pool.acquire().await.unwrap();
    evict_and_drop(&mut creator().await, &scratch.name)
        .await
        .unwrap();
    assert!(!exists(&scratch.name).await);
}

#[test]
fn a_failing_test_leaves_no_scratch_database_behind() {
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let (created, name) = mpsc::channel();
    // What the test harness does with a test: its own thread, unwound on panic.
    let failed = std::thread::spawn(move || {
        runtime().block_on(async move {
            let (pool, scratch) = ScratchDatabase::migrated("failing").await;
            let _held = pool.acquire().await.unwrap();
            let existed = exists(&scratch.name).await;
            created.send((scratch.name.clone(), existed)).unwrap();
            panic!("synthetic test failure");
        })
    })
    .join();
    assert!(failed.is_err());
    let (name, existed) = name.recv().unwrap();
    assert!(existed);
    assert!(!runtime().block_on(exists(&name)));
}

#[tokio::test]
async fn sweep_removes_only_scratch_databases_of_runs_that_ended() {
    let own = ScratchDatabase::create("own").await;
    let mut admin = creator().await;
    // A killed run's lock is gone; a live run still holds its own.
    let (killed, live) = ((nonce() >> 1) as i64, (nonce() >> 1) as i64);
    let mut other = creator().await;
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(live)
        .execute(&mut other)
        .await
        .unwrap();
    let left = format!("{PREFIX}{killed:016x}_left_{:016x}", nonce());
    let used = format!("{PREFIX}{live:016x}_used_{:016x}", nonce());
    // Outside the naming pattern: never the sweep's to remove.
    let lookalike = format!("{PREFIX}{killed:016x}_left");
    let foreign = format!("memory_keep_{:016x}", nonce());
    for name in [&left, &used, &lookalike, &foreign] {
        sqlx::query(&format!("CREATE DATABASE \"{name}\""))
            .execute(&mut admin)
            .await
            .unwrap();
    }

    let removed = sweep().await;
    assert!(removed.contains(&left));
    for kept in [&used, &lookalike, &foreign, &own.name] {
        assert!(!removed.contains(kept));
        assert!(exists(kept).await);
    }
    assert!(!exists(&left).await);

    other.close().await.unwrap();
    // Closing the client can return before PostgreSQL releases its session lock.
    // Taking that lock and releasing it gives the sweep a server-side barrier.
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(live)
        .execute(&mut admin)
        .await
        .unwrap();
    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(live)
        .execute(&mut admin)
        .await
        .unwrap();
    assert!(sweep().await.contains(&used));
    assert!(!exists(&used).await);
    for name in [&lookalike, &foreign] {
        assert!(exists(name).await);
        sqlx::query(&format!("DROP DATABASE \"{name}\""))
            .execute(&mut admin)
            .await
            .unwrap();
    }
}

#[test]
fn only_the_launchers_container_may_hold_scratch_databases() {
    let container = "tricktic-mem-test-0123456789abcdef";
    let scratch = "postgres://memory_test:invented@127.0.0.1:15432/memory_test";
    assert_eq!(refusal(container, scratch), None);
    for (container, url) in [
        ("", scratch),
        ("tricktic-memory-postgres", scratch),
        ("tricktic-mem-test-fixture", scratch),
        (
            container,
            "postgres://memory_test:invented@db.internal:5432/memory_test",
        ),
        (
            container,
            "postgres://memory_test:invented@localhost:5432/memory_test",
        ),
        (
            container,
            "postgres://memory:invented@127.0.0.1:5432/memory_test",
        ),
        (
            container,
            "postgres://memory_test:invented@127.0.0.1:5432/memory",
        ),
        (container, "not a database address"),
    ] {
        assert!(refusal(container, url).is_some(), "{container} {url}");
    }
}

#[tokio::test]
async fn a_server_that_is_not_this_runs_container_is_refused() {
    let base = std::env::var("REMOTE_SESSION_TEST_DATABASE_URL").unwrap();
    let (server, _) = base.rsplit_once('/').unwrap();
    let own = std::env::var("TRICKTIC_TEST_CONTAINER").unwrap();
    assert!(connect(server, &own, (nonce() >> 1) as i64).await.is_ok());
    // The same server, reached by a run another container owns.
    let error = connect(server, "tricktic-mem-test-0000000000000000", 1)
        .await
        .unwrap_err();
    assert!(error.to_string().starts_with("refused"));
}

#[test]
fn only_exact_scratch_names_belong_to_a_run() {
    let name = format!("{PREFIX}{:016x}_graph_{:016x}", 42, 7);
    assert_eq!(run_of(&name), Some(42));
    for other in [
        "memory_test",
        "postgres",
        "memory_graph_0123456789abcdef0123456789abcdef",
        "memscratch_000000000000002a_graph",
        "memscratch_000000000000002a__0000000000000007",
        "memscratch_000000000000002A_graph_0000000000000007",
        "memscratch_00000000000002a_graph_0000000000000007",
        "memscratch_000000000000002a_graph_0000000000000007_copy",
    ] {
        assert_eq!(run_of(other), None, "{other}");
    }
}
