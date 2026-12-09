use super::*;
use sqlx::{Connection, Executor, PgConnection};

#[tokio::test]
async fn cancelled_begin_does_not_hide_the_next_borrowers_write() {
    let scratch = scratch::ScratchDatabase::create("poolrelease").await;
    let pool = connect_url(scratch.url()).await.unwrap();
    let mut observer = PgConnection::connect(scratch.url()).await.unwrap();
    observer
        .execute("CREATE TABLE pool_probe(value integer); SELECT pg_advisory_lock(181)")
        .await
        .unwrap();
    let mut borrower = pool.acquire().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *borrower)
        .await
        .unwrap();

    // Hold the server between accepting BEGIN and sending ReadyForQuery.
    // Drop the future at the same point as a competing worker timer or reply.
    tokio::select! {
        _ = borrower.begin_with("BEGIN; SELECT pg_advisory_xact_lock(181)") => {
            panic!("BEGIN completed while its lock was held");
        }
        () = async {
            loop {
                let blocked: bool = sqlx::query_scalar(
                    "SELECT pg_backend_pid() = ANY(pg_blocking_pids($1))",
                )
                .bind(pid)
                .fetch_one(&mut observer)
                .await
                .unwrap();
                if blocked {
                    break;
                }
            }
        } => {}
    }
    observer
        .execute("SELECT pg_advisory_unlock(181)")
        .await
        .unwrap();
    borrower.return_to_pool().await;

    // Ordinary autocommit on the next checkout must be visible to a different
    // session immediately, including when the cancelled connection was reused.
    pool.execute("INSERT INTO pool_probe VALUES (1)")
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM pool_probe")
        .fetch_one(&mut observer)
        .await
        .unwrap();
    assert_eq!(count, 1);
}
