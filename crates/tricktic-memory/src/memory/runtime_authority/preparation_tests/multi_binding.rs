use super::*;
use crate::memory::control_plane::cutover_roster::Error as RosterError;

impl Fixture {
    /// Independently published binding of the same real SQL account/authority.
    async fn sibling(&self, global: bool) -> Self {
        let mut m = manifest();
        m.identity = Identity {
            binding_id: Uuid::new_v4(),
            ..self.manifest.identity.clone()
        };
        // The same installed host/home has independent scoped client profiles.
        m.components[3].principal = self.manifest.components[3].principal.clone();
        if let Principal::Client { id, .. } = &mut m.components[3].principal {
            *id = Uuid::new_v4();
        }
        let repository = (!global).then(Uuid::new_v4);
        sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,$4,'synthetic')")
            .bind(m.identity.binding_id).bind(m.identity.tenant_id).bind(repository)
            .bind(if global { "global_user" } else { "project" })
            .execute(&self.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,mode,paused,restore_ready) VALUES($1,false,ARRAY[1,1,1],1,'off',true,false)")
            .bind(m.identity.binding_id).execute(&self.pool).await.unwrap();
        let mut f = Self::for_binding(m, self.pool.clone()).await;
        f.scope.scope_type = if global { "global_user" } else { "project" }.into();
        f
    }
}

#[tokio::test]
async fn preparation_set_admits_only_exact_configured_bindings_and_credentials() {
    let a = Fixture::new().await;
    let b = a.sibling(false).await;
    let global = a.sibling(true).await;
    let omitted = a.sibling(false).await;
    let context = RuntimeAuthority::closed_preparation_set(
        a.pool.clone(),
        vec![a.config(), b.config(), global.config()],
    )
    .unwrap();
    assert!(!context.enabled());
    // Use the retained context through a nested store, as runtime composition
    // does. This must not degrade to a singleton, a fixture, or an enum.
    let nested = crate::memory::graph::Graph::from_store(context.store());
    let store = &nested.store;
    assert!(context.same_context(store.context()));
    for f in [&a, &b, &global] {
        let Principal::Client { host_id, .. } = f.manifest.components[3].principal else {
            panic!("client expected")
        };
        assert_eq!(
            context
                .home_component(f.scope.binding_id, Some(host_id), None)
                .unwrap(),
            f.home()
        );
        store
            .prepare_service_metadata(&f.scope, &fence(), f.service)
            .await
            .unwrap()
            .commit()
            .await
            .unwrap();
        let prepared = store
            .prepare_fleet(&f.scope, &fence(), f.service, f.home())
            .await
            .unwrap();
        assert_eq!(prepared.desired.id, f.home());
        prepared.access.commit().await.unwrap();
        assert!(matches!(
            store
                .access(&f.scope, &fence(), "memory.manage_clients", true)
                .await,
            Err(Error::Unavailable)
        ));
    }
    // A real provisioned SQL grant/root omitted from this process's set has no
    // first-profile fallback, even though it belongs to the same owner.
    assert!(matches!(
        store
            .prepare_service_metadata(&omitted.scope, &fence(), omitted.service)
            .await,
        Err(Error::Unavailable)
    ));
    let Principal::Client { host_id, .. } = a.manifest.components[3].principal else {
        panic!("client expected")
    };
    assert!(context
        .home_component(omitted.scope.binding_id, Some(host_id), None)
        .is_err());
    assert_eq!(
        context
            .home_component(b.scope.binding_id, Some(host_id), None)
            .unwrap(),
        b.home()
    );
    let Principal::Client { id, .. } = a.manifest.components[3].principal else {
        panic!("client expected")
    };
    assert!(context
        .home_component(b.scope.binding_id, None, Some(id))
        .is_err());
    assert!(store
        .prepare_service_metadata(&a.scope, &fence(), b.service)
        .await
        .is_err());
    assert!(store
        .prepare_fleet(&a.scope, &fence(), a.service, b.home())
        .await
        .is_err());
    // Keeping the singleton constructor never reintroduces a default binding.
    assert!(matches!(
        a.context()
            .store()
            .prepare_service_metadata(&b.scope, &fence(), b.service)
            .await,
        Err(Error::Unavailable)
    ));
}

#[tokio::test]
async fn independently_changed_head_rejects_only_its_binding() {
    let a = Fixture::new().await;
    let b = a.sibling(false).await;
    let context =
        RuntimeAuthority::closed_preparation_set(a.pool.clone(), vec![a.config(), b.config()])
            .unwrap();
    let mut changed = b.manifest.clone();
    changed.previous = Some(changed.head().unwrap());
    changed.revision += 1;
    changed.publication_id = Uuid::new_v4();
    Roster::new(b.pool.clone(), b.directory.root(changed.root_id))
        .publish(&changed)
        .await
        .unwrap();
    assert!(matches!(
        context
            .store()
            .prepare_service_metadata(&b.scope, &fence(), b.service)
            .await,
        Err(Error::Conflict)
    ));
    context
        .store()
        .prepare_service_metadata(&a.scope, &fence(), a.service)
        .await
        .unwrap()
        .commit()
        .await
        .unwrap();
    // Construction also cannot make a stale B profile poison independent A.
    let restarted =
        RuntimeAuthority::closed_preparation_set(a.pool.clone(), vec![a.config(), b.config()])
            .unwrap();
    restarted
        .store()
        .prepare_service_metadata(&a.scope, &fence(), a.service)
        .await
        .unwrap()
        .commit()
        .await
        .unwrap();
    assert!(matches!(
        restarted
            .store()
            .prepare_service_metadata(&b.scope, &fence(), b.service)
            .await,
        Err(Error::Conflict)
    ));
}

#[tokio::test]
async fn preparation_set_rejects_ambiguous_and_mixed_trusted_configuration() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://fixture:fixture@127.0.0.1:1/unused_fixture")
        .unwrap();
    let m = manifest();
    let directory = Directory::new();
    let config = || ClosedPreparation {
        root: Arc::new(directory.root(m.root_id)),
        identity: m.identity.clone(),
        head: m.head().unwrap(),
        api_component_id: m.components[0].id,
        service_component_id: m.components[2].id,
        implementation_sha256: "a".repeat(64),
        configuration_sha256: "b".repeat(64),
    };
    assert!(matches!(
        RuntimeAuthority::closed_preparation_set(pool.clone(), vec![]),
        Err(RosterError::Invalid)
    ));
    assert!(matches!(
        RuntimeAuthority::closed_preparation_set(pool.clone(), vec![config(), config()]),
        Err(RosterError::Invalid)
    ));
    for field in 0..5 {
        let mut other = config();
        other.identity.binding_id = Uuid::new_v4();
        match field {
            0 => other.identity.tenant_id = Uuid::new_v4(),
            1 => other.identity.installation_id = Uuid::new_v4(),
            2 => other.identity.authority_id = Uuid::new_v4(),
            3 => other.identity.authority_epoch += 1,
            _ => other.identity.origin = "https://other.invalid/".into(),
        }
        assert!(matches!(
            RuntimeAuthority::closed_preparation_set(pool.clone(), vec![config(), other]),
            Err(RosterError::Invalid)
        ));
    }
    let oversized = (0..33)
        .map(|_| {
            let mut p = config();
            p.identity.binding_id = Uuid::new_v4();
            p
        })
        .collect();
    assert!(matches!(
        RuntimeAuthority::closed_preparation_set(pool, oversized),
        Err(RosterError::Invalid)
    ));
}
