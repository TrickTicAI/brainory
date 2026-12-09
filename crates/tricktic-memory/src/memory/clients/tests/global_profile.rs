use super::*;

#[tokio::test]
async fn global_profile_feedback_is_owner_granted_and_rotation_preserves_project() {
    let project = fixture().await;
    let project_command = project
        .request(Action::Install, "project-install")
        .await
        .unwrap();
    let project_key = project
        .delivery(project_command)
        .await
        .unwrap()
        .credential
        .unwrap();
    let mut scope = project.scope.clone();
    scope.binding_id = Uuid::new_v4();
    scope.actor_id = Uuid::new_v4();
    scope.capabilities.push("memory.mark_useful".into());
    scope.repository_id = None;
    scope.scope_type = "global_user".into();
    scope.upstream_project_id = "global".into();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,NULL,'global_user','global')")
        .bind(scope.binding_id).bind(scope.tenant_id).execute(&project.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,clock_timestamp()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(scope.binding_id).bind(scope.actor_id).bind(Uuid::new_v4()).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&project.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'learn')")
        .bind(scope.binding_id).execute(&project.pool).await.unwrap();
    let home = || AttestedHome {
        host: project.host,
        daemon: project.daemon,
        home: Home {
            account: "fixture".into(),
            path: "/synthetic/owner".into(),
            uid: 1234,
        },
        authority_origin: "https://memory.example.invalid".into(),
    };
    let malformed = Scope {
        repository_id: Some(Uuid::new_v4()),
        ..scope.clone()
    };
    assert!(matches!(
        admitted::validate_home(&malformed, &home()),
        Err(Error::Invalid)
    ));
    let client = project
        .fleet
        .enroll(&scope, &project.fence, home())
        .await
        .unwrap();
    assert_ne!(client, project.client);
    assert_eq!(
        project
            .fleet
            .enroll(&scope, &project.fence, home())
            .await
            .unwrap(),
        client
    );
    project
        .fleet
        .connection(&scope, &project.fence, project.host, project.daemon, true)
        .await
        .unwrap();
    let global = Fixture {
        _scratch: None,
        pool: project.pool.clone(),
        fleet: project.fleet.clone(),
        scope,
        fence: project.fence.clone(),
        host: project.host,
        daemon: project.daemon,
        client,
    };
    let install = global
        .request(Action::Install, "global-install")
        .await
        .unwrap();
    let command = global.delivery(install).await.unwrap();
    assert!(command.workspaces.is_empty());
    let key = command.credential.unwrap();
    let (binding, actor, caps, read_only): (Uuid, Uuid, Vec<String>, bool) = sqlx::query_as("SELECT binding_id,actor_id,capabilities,read_only FROM memory_facade_grants WHERE id=$1 AND actor_kind='agent'")
        .bind(key.id).fetch_one(&global.pool).await.unwrap();
    assert_eq!(binding, global.scope.binding_id);
    assert_eq!(caps, vec!["recall", "memory.mark_useful"]);
    assert!(!read_only);
    let agent = Scope {
        actor_id: actor,
        actor_kind: ActorKind::Agent,
        capabilities: caps,
        read_only,
        ..global.scope.clone()
    };
    global
        .fleet
        .store
        .access(&agent, &global.fence, "recall", false)
        .await
        .unwrap()
        .commit()
        .await
        .unwrap();
    assert!(matches!(
        global
            .fleet
            .store
            .access(&agent, &global.fence, "remember", true)
            .await,
        Err(Error::Denied)
    ));
    let wrong = Scope {
        binding_id: project.scope.binding_id,
        ..agent.clone()
    };
    assert!(global
        .fleet
        .store
        .access(&wrong, &global.fence, "recall", false)
        .await
        .is_err());
    let rotate = global
        .request(Action::Rotate, "global-rotate")
        .await
        .unwrap();
    let replacement = global.delivery(rotate).await.unwrap().credential.unwrap();
    assert_ne!(replacement.id, key.id);
    assert!(global
        .fleet
        .store
        .access(&agent, &global.fence, "recall", false)
        .await
        .is_err());
    global
        .request(Action::Revoke, "global-revoke")
        .await
        .unwrap();
    // The separate project command and writer credential survive every global
    // profile lifecycle operation in the same enrolled host/home.
    assert_eq!(
        project
            .delivery(project_command)
            .await
            .unwrap()
            .credential
            .unwrap()
            .id,
        project_key.id
    );
    let (revoked, writable): (bool, bool) = sqlx::query_as("SELECT revoked_at IS NOT NULL, NOT read_only AND 'remember'=ANY(capabilities) FROM memory_facade_grants WHERE id=$1")
        .bind(project_key.id).fetch_one(&project.pool).await.unwrap();
    assert!(!revoked);
    assert!(writable);
}
