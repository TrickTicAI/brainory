use super::*;
use sqlx::migrate::Migrator;
use std::borrow::Cow;

#[tokio::test]
async fn additive_upgrade_preserves_existing_facade_and_leaves_target_unselected() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let scratch = crate::db::scratch::ScratchDatabase::create("upgrade").await;
    let pool = sqlx::PgPool::connect(scratch.url())
        .await
        .expect("isolated upgrade connection");
    let result: anyhow::Result<()> = async {
        static ALL:Migrator=sqlx::migrate!("../../migrations");
        let before=Migrator{migrations:Cow::Owned(ALL.iter().filter(|m|m.version<20260927120001).cloned().collect()),ignore_missing:false,locking:true,no_tx:false};
        before.run(&pool).await?;
        let user:Uuid=sqlx::query_scalar("INSERT INTO users(display_name) VALUES('synthetic upgrade owner') RETURNING id").fetch_one(&pool).await?;
        let authority=Uuid::new_v4();let account=Uuid::new_v4();let binding=Uuid::new_v4();
        sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',7)").bind(authority).bind(Uuid::new_v4()).execute(&pool).await?;
        sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'preserved-owner')").bind(account).bind(user).bind(authority).execute(&pool).await?;
        sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id,revision,revoked_at) VALUES($1,$2,$3,'project','preserved-project',5,now())").bind(binding).bind(account).bind(Uuid::new_v4()).execute(&pool).await?;
        ALL.run(&pool).await?;
        let preserved:(i64,String,bool)=sqlx::query_as("SELECT revision,upstream_project_id,revoked_at IS NOT NULL FROM memory_facade_bindings WHERE id=$1").bind(binding).fetch_one(&pool).await?;
        assert_eq!(preserved,(5,"preserved-project".into(),true));
        let states:i64=sqlx::query_scalar("SELECT count(*) FROM memory_item_store_state").fetch_one(&pool).await?;assert_eq!(states,0);
        let epoch:i64=sqlx::query_scalar("SELECT epoch FROM memory_facade_authorities WHERE id=$1").bind(authority).fetch_one(&pool).await?;assert_eq!(epoch,7);
        ALL.run(&pool).await?;
        Ok(())
    }.await;
    pool.close().await;
    result.unwrap();
}
