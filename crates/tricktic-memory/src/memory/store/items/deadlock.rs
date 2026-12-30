//! EX-301: one repeat for a transaction PostgreSQL ended to break a deadlock.
use super::{Error, Result};
use std::cell::Cell;

tokio::task_local! { static ENDED: Cell<bool>; }

/// Tells `once_more_after_deadlock` that PostgreSQL ended its transaction (40P01).
/// To every other caller that is `Unavailable`, like an outage.
pub(super) fn note(e: &sqlx::Error) {
    if e.as_database_error()
        .and_then(|d| d.code())
        .is_some_and(|code| code == "40P01")
    {
        let _ = ENDED.try_with(|ended| ended.set(true));
    }
}

/// Runs a whole transaction, and once more when it ended in a deadlock.
///
/// Restricting or erasing a session moves the ranking snapshot of every memory
/// with a vote from it, while its transaction already holds the snapshot of its
/// own memory. Two at once, one in a project and one in global memory, so wait
/// for each other, and PostgreSQL ends one of them. By then the other can finish.
///
/// Not for an erasure the owner confirmed beforehand: a confirmation holds for one
/// snapshot, which the other transaction has moved, so the owner confirms again.
///
/// Only a deadlock proves that nothing was written. After a timeout, a
/// cancellation or a lost connection the transaction may still have committed,
/// so those are never repeated. These transactions read committed rows, which
/// cannot fail to serialize (40001).
pub(in crate::memory) async fn once_more_after_deadlock<T, F>(
    transaction: impl Fn() -> F,
) -> Result<T>
where
    F: std::future::Future<Output = Result<T>>,
{
    ENDED
        .scope(Cell::new(false), async {
            match transaction().await {
                Err(Error::Unavailable) if ENDED.with(Cell::get) => transaction().await,
                result => result,
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_failure_that_may_have_committed_is_not_repeated() {
        let failures: [fn() -> sqlx::Error; 3] = [
            || sqlx::Error::Io(std::io::ErrorKind::ConnectionReset.into()),
            || sqlx::Error::PoolTimedOut,
            || sqlx::Error::PoolClosed,
        ];
        for failure in failures {
            let runs = Cell::new(0);
            let result: Result<()> = once_more_after_deadlock(|| async {
                runs.set(runs.get() + 1);
                Err(failure().into())
            })
            .await;
            assert_eq!((result, runs.get()), (Err(Error::Unavailable), 1));
        }
    }
}
