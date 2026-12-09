use super::*;
pub(super) async fn isolated_pool() -> (PgPool, crate::db::scratch::ScratchDatabase) {
    crate::db::scratch::ScratchDatabase::migrated("provider").await
}
