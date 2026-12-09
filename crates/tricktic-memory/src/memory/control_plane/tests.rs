use super::*;
use crate::memory::store::items::AuthoritySelection;
use memory_protocol::memory::CoverageState;
use serde_json::json;
use sqlx::PgPool;

struct Fixture {
    pool: PgPool,
    controls: Controls,
    scope: Scope,
    fence: Fence,
    grant: Uuid,
}

async fn fixture() -> Fixture {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(display_name) VALUES('synthetic controls owner') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let scope = Scope {
        tenant_id: Uuid::new_v4(),
        actor_id: Uuid::new_v4(),
        installation_id: Uuid::new_v4(),
        authority_id: Uuid::new_v4(),
        authority_epoch: 1,
        binding_id: Uuid::new_v4(),
        binding_revision: 1,
        repository_id: Some(Uuid::new_v4()),
        scope_type: "project".into(),
        upstream_owner_id: "fixture-owner".into(),
        upstream_project_id: "fixture-project".into(),
        actor_kind: ActorKind::Owner,
        grant_revision: 1,
        capabilities: vec!["memory.inspect".into(), "memory.manage_policy".into()],
        sensitivities: vec!["normal".into()],
        read_only: false,
    };
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)")
        .bind(scope.authority_id).bind(scope.installation_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'fixture-owner')")
        .bind(scope.tenant_id).bind(user).bind(scope.authority_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','fixture-project')")
        .bind(scope.binding_id).bind(scope.tenant_id).bind(scope.repository_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$1,$4,$5,false,now()+interval '1 hour')")
        .bind(grant).bind(scope.binding_id).bind(scope.actor_id).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'learn')")
        .bind(scope.binding_id).execute(&pool).await.unwrap();
    let fence = Fence {
        policy_epochs: vec![1, 1, 1],
        permission_revision: 1,
        deletion_watermark: 0,
        mode: Mode::Learn,
        paused: false,
    };
    Fixture {
        controls: Controls::new(ItemStore::new(
            pool.clone(),
            AuthoritySelection::OwnedFixture,
        )),
        pool,
        scope,
        fence,
        grant,
    }
}

fn restricted(mode: Mode, paused: bool) -> Restriction {
    Restriction { mode, paused }
}

#[tokio::test]
async fn restriction_revokes_capture_admission_and_lost_reply_does_not_repeat_transition() {
    let f = fixture().await;
    let source = Uuid::new_v4();
    let generation = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage,client_version,fence,last_seen) VALUES($1,$2,$3,$4,$4,$4,$5,'{}','claude',$4,$4,1,$6,clock_timestamp())")
        .bind(source).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(generation).bind(f.scope.repository_id).bind(json!(f.fence)).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_capture_admissions(id,source_id,generation,start_offset,end_offset,fence,scope,credential_id,observation,expires_at) VALUES($1,$2,$1,0,2,$3,$4,$5,'{}',now()+interval '1 hour')")
        .bind(generation).bind(source).bind(json!(f.fence)).bind(json!(f.scope)).bind(f.grant).execute(&f.pool).await.unwrap();
    let id = Uuid::new_v4();
    let desired = restricted(Mode::ReadOnly, false);
    let receipt = f
        .controls
        .restrict(&f.scope, &f.fence, id, desired.clone())
        .await
        .unwrap();
    assert_eq!(receipt.admission_fence, f.fence);
    assert_eq!(receipt.resulting_fence.policy_epochs, vec![2, 1, 1]);
    let invalidated: bool = sqlx::query_scalar("SELECT a.revoked AND s.fence IS NULL FROM memory_capture_admissions a JOIN memory_capture_sources s ON s.id=a.source_id WHERE a.id=$1")
        .bind(generation).fetch_one(&f.pool).await.unwrap();
    assert!(invalidated);
    assert_eq!(
        f.controls
            .restrict(&f.scope, &f.fence, id, desired.clone())
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        f.controls
            .restrict(&f.scope, &receipt.resulting_fence, id, desired.clone())
            .await
            .unwrap(),
        receipt
    );
    let later = f
        .controls
        .restrict(
            &f.scope,
            &receipt.resulting_fence,
            Uuid::new_v4(),
            restricted(Mode::Off, true),
        )
        .await
        .unwrap();
    assert_eq!(
        f.controls
            .restrict(&f.scope, &later.resulting_fence, id, desired)
            .await
            .unwrap(),
        receipt
    );
    assert_eq!(
        f.controls
            .restrict(
                &f.scope,
                &later.resulting_fence,
                id,
                restricted(Mode::Off, true)
            )
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let current: (String, bool, Vec<i64>, i64) = sqlx::query_as("SELECT mode,paused,policy_epochs,snapshot_revision FROM memory_item_store_state WHERE binding_id=$1")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(current, ("off".into(), true, vec![3, 1, 1], 3));
}

#[tokio::test]
async fn cannot_enable_resume_forge_grant_or_bypass_production_selection() {
    let f = fixture().await;
    let paused = f
        .controls
        .restrict(
            &f.scope,
            &f.fence,
            Uuid::new_v4(),
            restricted(Mode::ReadOnly, true),
        )
        .await
        .unwrap()
        .resulting_fence;
    for desired in [
        restricted(Mode::Learn, true),
        restricted(Mode::ReadOnly, false),
        restricted(Mode::Off, false),
    ] {
        assert_eq!(
            f.controls
                .restrict(&f.scope, &paused, Uuid::new_v4(), desired)
                .await
                .unwrap_err(),
            Error::Denied
        );
    }
    let mut forged = f.scope.clone();
    forged.actor_kind = ActorKind::Agent;
    assert_eq!(
        f.controls
            .restrict(
                &forged,
                &paused,
                Uuid::new_v4(),
                restricted(Mode::Off, true)
            )
            .await
            .unwrap_err(),
        Error::Denied
    );
    forged = f.scope.clone();
    forged.tenant_id = Uuid::new_v4();
    assert!(f.controls.inspect(&forged, &paused).await.is_err());
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f
        .controls
        .restrict(
            &f.scope,
            &paused,
            Uuid::new_v4(),
            restricted(Mode::Off, true)
        )
        .await
        .is_err());
    let disabled = Controls::new(ItemStore::new(f.pool.clone(), AuthoritySelection::Metrix));
    assert_eq!(
        disabled.inspect(&f.scope, &paused).await.unwrap_err(),
        Error::Unavailable
    );
}

#[tokio::test]
async fn observed_sources_do_not_claim_complete_membership_and_stale_grants_lose_coverage() {
    let f = fixture().await;
    let empty = f.controls.inspect(&f.scope, &f.fence).await.unwrap();
    assert!(!empty.inventory_complete);
    assert_eq!(empty.known_source_count, 0);
    assert!(!empty.activation_blockers.is_empty());
    let source = Uuid::new_v4();
    let host = Uuid::new_v4();
    let actor = Uuid::new_v4();
    let agent_grant = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage,client_version,fence,last_seen) VALUES($1,$2,$3,$1,$4,$1,$5,'{}','claude',$1,$1,1,$6,clock_timestamp())")
        .bind(source).bind(f.scope.binding_id).bind(actor).bind(host).bind(f.scope.repository_id).bind(json!(f.fence)).execute(&f.pool).await.unwrap();
    let inspected = f.controls.inspect(&f.scope, &f.fence).await.unwrap();
    assert_eq!(inspected.sources[0].state, CoverageState::Pending);
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,token_hash,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'agent',$1,$4,ARRAY['recall','remember'],ARRAY['normal'],false,now()+interval '1 hour')")
        .bind(agent_grant).bind(f.scope.binding_id).bind(actor)
        .bind(crate::auth::hash_secret(&Uuid::new_v4().to_string()))
        .execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_clients(id,binding_id,host_id,daemon_id,owner_actor,origin,credential_id,workspaces) VALUES($1,$2,$1,$1,$3,'http://127.0.0.1:1',$4,$5)")
        .bind(host).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(agent_grant).bind(json!({"workspace": {"source_id": source}})).execute(&f.pool).await.unwrap();
    let inspected = f.controls.inspect(&f.scope, &f.fence).await.unwrap();
    assert_eq!(inspected.sources[0].state, CoverageState::Verified);
    assert_eq!(inspected.active_client_count, 1);
    assert!(!inspected.inventory_complete);
    sqlx::query("UPDATE memory_capture_sources SET last_seen=clock_timestamp()-interval '61 seconds' WHERE id=$1").bind(source).execute(&f.pool).await.unwrap();
    assert_eq!(
        f.controls
            .inspect(&f.scope, &f.fence)
            .await
            .unwrap()
            .sources[0]
            .state,
        CoverageState::Stale
    );
    sqlx::query("UPDATE memory_capture_sources SET last_seen=clock_timestamp()+interval '2 minutes' WHERE id=$1").bind(source).execute(&f.pool).await.unwrap();
    assert_eq!(
        f.controls
            .inspect(&f.scope, &f.fence)
            .await
            .unwrap()
            .sources[0]
            .state,
        CoverageState::Stale
    );
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(agent_grant)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        f.controls
            .inspect(&f.scope, &f.fence)
            .await
            .unwrap()
            .sources[0]
            .state,
        CoverageState::Pending
    );
}

#[tokio::test]
async fn no_op_is_receipted_without_advancing_and_epoch_overflow_is_atomic() {
    let f = fixture().await;
    let receipt = f
        .controls
        .restrict(
            &f.scope,
            &f.fence,
            Uuid::new_v4(),
            restricted(Mode::Learn, false),
        )
        .await
        .unwrap();
    assert_eq!(receipt.resulting_fence, f.fence);
    sqlx::query("UPDATE memory_item_store_state SET policy_epochs=$2 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .bind(vec![i64::MAX, 1, 1])
        .execute(&f.pool)
        .await
        .unwrap();
    let mut fence = f.fence.clone();
    fence.policy_epochs[0] = i64::MAX;
    assert_eq!(
        f.controls
            .restrict(
                &f.scope,
                &fence,
                Uuid::new_v4(),
                restricted(Mode::Off, true)
            )
            .await
            .unwrap_err(),
        Error::Invalid
    );
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_control_restrictions WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn new_grant_revision_cannot_replay_old_request_and_production_rows_stay_unavailable() {
    let mut f = fixture().await;
    let id = Uuid::new_v4();
    let desired = restricted(Mode::ReadOnly, true);
    let receipt = f
        .controls
        .restrict(&f.scope, &f.fence, id, desired.clone())
        .await
        .unwrap();
    sqlx::query("UPDATE memory_facade_grants SET revision=revision+1 WHERE id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await
        .unwrap();
    f.scope.grant_revision += 1;
    assert_eq!(
        f.controls
            .restrict(&f.scope, &receipt.resulting_fence, id, desired)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    sqlx::query("UPDATE memory_item_store_state SET fixture_only=false WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f
        .controls
        .inspect(&f.scope, &receipt.resulting_fence)
        .await
        .is_err());
    assert!(f
        .controls
        .restrict(
            &f.scope,
            &receipt.resulting_fence,
            Uuid::new_v4(),
            restricted(Mode::Off, true)
        )
        .await
        .is_err());
    let mode: String =
        sqlx::query_scalar("SELECT mode FROM memory_item_store_state WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(mode, "read_only");
}

#[tokio::test]
async fn inventory_is_bounded_without_hiding_the_total_or_claiming_completeness() {
    let f = fixture().await;
    sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage,client_version) SELECT gen_random_uuid(),$1,$2,gen_random_uuid(),gen_random_uuid(),gen_random_uuid(),$3,'{}','claude',gen_random_uuid(),gen_random_uuid(),1 FROM generate_series(1,513)")
        .bind(f.scope.binding_id).bind(f.scope.actor_id).bind(f.scope.repository_id).execute(&f.pool).await.unwrap();
    let inspected = f.controls.inspect(&f.scope, &f.fence).await.unwrap();
    assert_eq!(inspected.known_source_count, 513);
    assert_eq!(inspected.sources.len(), 512);
    assert!(inspected.truncated);
    assert!(!inspected.inventory_complete);
    assert!(inspected
        .sources
        .iter()
        .all(|s| s.state == CoverageState::Pending));
}
