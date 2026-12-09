//! EX-17: one sealed key per account and provider, used by every project.
use super::*;
use memory_protocol::memory::jobs::{Purpose, Reference};
const KEY: &str = "/settings/model-credentials/fixture";
const ADOPT: &str = "/settings/model-credential-adoption";
impl Fixture {
    /// Another project of the same account, sharing the provider adapter.
    async fn sibling(&self) -> Fixture {
        let g = Fixture::seed(
            self.pool.clone(),
            self.fake.clone(),
            Some(self.scope.tenant_id),
        )
        .await;
        g.policies(false).await;
        g
    }
    async fn apply_model(&self) {
        let rev = self.draft(self.assignment()).await;
        assert_eq!(self.test(rev).await["verified"], true);
        self.ok(
            "PATCH",
            "/settings/model-surfaces/memory.embedding/assignment",
            rev,
            json!({"action":"apply"}),
        )
        .await;
    }
    /// The project's next call through its active embedding model.
    async fn next_call(&self) -> Result<Value> {
        let revision: i64 = sqlx::query_scalar("SELECT active_revision FROM memory_provider_assignments WHERE binding_id=$1 AND surface='memory.embedding'")
            .bind(self.scope.binding_id).fetch_one(&self.pool).await.unwrap();
        let reference = Reference {
            scope: self.scope.clone(),
            fence: self.fence.clone(),
            egress_revision: 0,
            workspace_id: None,
            observation_id: None,
            purpose: Purpose::Setup,
            sources: vec![],
        };
        self.service
            .invoke(
                &Permit {
                    reference: &reference,
                    effect_id: Uuid::new_v4(),
                    internal: true,
                },
                Surface::Embedding,
                revision,
                false,
                false,
                &adapters::setup(Capability::Embedding),
            )
            .await
    }
    fn last_key(&self) -> String {
        self.fake.keys.lock().unwrap().last().cloned().unwrap()
    }
    async fn project_copies(&self, sealed_only: bool) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM memory_provider_credentials WHERE tenant_id=$1 AND (NOT $2 OR sealed IS NOT NULL)")
            .bind(self.scope.tenant_id).bind(sealed_only).fetch_one(&self.pool).await.unwrap()
    }
}
#[tokio::test]
async fn a_project_model_uses_the_sealed_account_key() {
    let f = Fixture::new().await;
    f.fake.keyed.store(true, Ordering::SeqCst);
    f.policies(true).await;
    // No account key: the test fails before any provider call.
    let rev = f.draft(f.assignment()).await;
    assert_eq!(f.test(rev).await["state"], "credentials");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0);
    // Nothing uses the provider yet, so the first key is saved untested.
    let saved = f
        .ok("PUT", KEY, 0, json!({"material":"account-key-one"}))
        .await;
    assert_eq!(saved["replaced"], true);
    assert_eq!(saved["provider_test"], "skipped");
    assert_eq!(saved["credential"]["revision"], 1);
    let id: Uuid = serde_json::from_value(saved["credential"]["id"].clone()).unwrap();
    let sealed: Vec<u8> =
        sqlx::query_scalar("SELECT sealed FROM memory_provider_account_credentials WHERE id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(!String::from_utf8_lossy(&sealed).contains("account-key-one"));
    let custody = &f.service.custody;
    let tenant = f.scope.tenant_id;
    assert!(custody
        .open_account(tenant, "fixture", id, 1, &sealed)
        .is_ok());
    assert!(custody
        .open_account(tenant, "fixture", id, 2, &sealed)
        .is_err());
    assert!(custody
        .open_account(tenant, "openrouter", id, 1, &sealed)
        .is_err());
    assert!(custody
        .open_account(Uuid::new_v4(), "fixture", id, 1, &sealed)
        .is_err());
    // The project's test and every later call use the account key.
    assert_eq!(f.test(rev).await["verified"], true);
    assert_eq!(f.last_key(), "account-key-one");
    f.ok(
        "PATCH",
        "/settings/model-surfaces/memory.embedding/assignment",
        rev,
        json!({"action":"apply"}),
    )
    .await;
    let view = f
        .ok("GET", "/settings/model-surfaces", 0, Value::Null)
        .await;
    assert_eq!(view["surfaces"][0]["state"], "ready");
    let list = f
        .ok("GET", "/settings/model-credentials", 0, Value::Null)
        .await;
    assert_eq!(list["credentials"][0]["provider"], "fixture");
    assert_eq!(list["project_copies"], 0);
    assert!(!list.to_string().contains("account-key-one"));
    // Projects can no longer store or reference their own copy.
    let retired = f
        .call(
            "POST",
            "/secrets",
            0,
            json!({"surface":"memory.embedding","material":"project-copy-key"}),
        )
        .await;
    assert_eq!(retired.status, 404);
    let mut pinned = f.assignment();
    if let Assignment::Model { selection: m } = &mut pinned {
        m.credential = Some(CredentialRef { id, revision: 1 });
    }
    let refused = f
        .call(
            "PATCH",
            "/settings/model-surfaces/memory.embedding/assignment",
            0,
            json!({"action":"draft","assignment":pinned}),
        )
        .await;
    assert_eq!(refused.status, 400);
    assert_eq!(f.project_copies(false).await, 0);
}
#[tokio::test]
async fn one_tested_replacement_reaches_every_project() {
    let f = Fixture::new().await;
    f.fake.keyed.store(true, Ordering::SeqCst);
    f.policies(true).await;
    let g = f.sibling().await;
    f.ok("PUT", KEY, 0, json!({"material":"account-key-one"}))
        .await;
    f.apply_model().await;
    g.apply_model().await;
    g.next_call().await.unwrap();
    assert_eq!(g.last_key(), "account-key-one");
    // A key that fails its live test changes nothing.
    f.fake.behavior.store(1, Ordering::SeqCst);
    let failed = f
        .ok("PUT", KEY, 1, json!({"material":"account-key-dead"}))
        .await;
    assert_eq!(failed["replaced"], false);
    assert_eq!(failed["state"], "credentials");
    f.fake.behavior.store(0, Ordering::SeqCst);
    g.next_call().await.unwrap();
    assert_eq!(g.last_key(), "account-key-one");
    // The account's global binding has no model, so it cannot test a key
    // that live projects use.
    let mut untested = f.request("PUT", KEY, 1, json!({"material":"account-key-two"}));
    untested.scope = f.tenant_scope.clone().unwrap();
    let untested = f.service.dispatch(untested).await;
    assert_eq!(untested.status, 409);
    assert_eq!(untested.body["code"], "credential_untestable");
    // One operation, one live test.
    let calls = f.fake.calls.load(Ordering::SeqCst);
    let replaced = f
        .ok("PUT", KEY, 1, json!({"material":"account-key-two"}))
        .await;
    assert_eq!(replaced["replaced"], true);
    assert_eq!(replaced["provider_test"], "passed");
    assert_eq!(replaced["credential"]["revision"], 2);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls + 1);
    assert_eq!(f.last_key(), "account-key-two");
    // Both projects use it on their next call with no per-project step.
    f.next_call().await.unwrap();
    assert_eq!(f.last_key(), "account-key-two");
    g.next_call().await.unwrap();
    assert_eq!(g.last_key(), "account-key-two");
    let verified: Option<time::OffsetDateTime> = sqlx::query_scalar("SELECT verified_at FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider='fixture'")
        .bind(f.scope.tenant_id).fetch_one(&f.pool).await.unwrap();
    assert!(verified.is_some());
    assert_eq!(f.project_copies(false).await, 0);
    // Revoking the account key stops every project.
    f.ok("DELETE", KEY, 2, Value::Null).await;
    assert_eq!(g.next_call().await, Err(Error::NotFound));
    let view = g
        .ok("GET", "/settings/model-surfaces", 0, Value::Null)
        .await;
    assert_eq!(view["surfaces"][0]["state"], "credentials");
}
/// A per-project copy as stored before EX-17, and its usage evidence.
async fn legacy_copy(f: &Fixture, owner: &Fixture, material: &str) -> Uuid {
    let id = Uuid::new_v4();
    let sealed = f
        .service
        .custody
        .seal(&owner.scope, Surface::Embedding, id, 1, material.as_bytes())
        .unwrap();
    sqlx::query("INSERT INTO memory_provider_credentials(id,tenant_id,binding_id,surface,sealed) VALUES($1,$2,$3,'memory.embedding',$4)")
        .bind(id).bind(owner.scope.tenant_id).bind(owner.scope.binding_id).bind(sealed).execute(&f.pool).await.unwrap();
    id
}
async fn usage(f: &Fixture, copy: Uuid, state: &str, minutes_ago: i64) {
    let mut assignment = f.assignment();
    let Assignment::Model { selection: m } = &mut assignment else {
        unreachable!()
    };
    m.credential = Some(CredentialRef {
        id: copy,
        revision: 1,
    });
    sqlx::query("INSERT INTO memory_provider_usage(id,tenant_id,binding_id,actor_id,surface,assignment_revision,assignment,state,purpose,requests_reserved,reserved_microusd,lineages,incarnations,expires_at,created_at) VALUES($1,$2,$3,$4,'memory.embedding',1,$5,$6,'setup',1,0,'{}','{}',now(),now()-make_interval(mins=>$7::int))")
        .bind(Uuid::new_v4()).bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(serde_json::to_value(&**m).unwrap()).bind(state).bind(minutes_ago as i32).execute(&f.pool).await.unwrap();
}
/// The active assignment as applied before EX-17, naming its project copy.
async fn legacy_assignment(f: &Fixture, copy: Uuid) {
    let mut assignment = f.assignment();
    if let Assignment::Model { selection: m } = &mut assignment {
        m.credential = Some(CredentialRef {
            id: copy,
            revision: 1,
        });
    }
    sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,revision,active_revision,active,active_health) VALUES($1,'memory.embedding',1,1,$2,'ready')")
        .bind(f.scope.binding_id).bind(serde_json::to_value(assignment).unwrap()).execute(&f.pool).await.unwrap();
}
#[tokio::test]
async fn adoption_moves_projects_to_the_newest_working_key_and_erases_every_copy() {
    let f = Fixture::new().await;
    f.fake.keyed.store(true, Ordering::SeqCst);
    f.policies(true).await;
    let g = f.sibling().await;
    // The retired table refuses new sealed copies.
    let refused = sqlx::query("INSERT INTO memory_provider_credentials(id,tenant_id,binding_id,surface,sealed) VALUES($1,$2,$3,'memory.embedding','\\x01')")
        .bind(Uuid::new_v4()).bind(f.scope.tenant_id).bind(f.scope.binding_id).execute(&f.pool).await;
    assert!(refused.is_err());
    // Seed copies as they existed before EX-17 (this isolated database only).
    sqlx::query("ALTER TABLE memory_provider_credentials DISABLE TRIGGER memory_provider_credentials_retired").execute(&f.pool).await.unwrap();
    let older = legacy_copy(&f, &f, "older-working-key").await;
    let newest = legacy_copy(&f, &g, "newest-working-key").await;
    let dead = legacy_copy(&f, &f, "dead-draft-key").await;
    let orphan = legacy_copy(&f, &g, "orphaned-key").await;
    sqlx::query("ALTER TABLE memory_provider_credentials ENABLE TRIGGER memory_provider_credentials_retired").execute(&f.pool).await.unwrap();
    usage(&f, older, "succeeded", 120).await;
    usage(&g, newest, "succeeded", 5).await;
    usage(&f, dead, "failed", 1).await;
    legacy_assignment(&f, older).await;
    legacy_assignment(&g, newest).await;
    // Before adoption no project has an account key.
    assert_eq!(f.next_call().await, Err(Error::NotFound));
    assert_eq!(f.project_copies(true).await, 4);
    let report = f.ok("POST", ADOPT, 0, Value::Null).await;
    assert_eq!(report["adopted"].as_array().unwrap().len(), 1);
    assert_eq!(report["adopted"][0]["provider"], "fixture");
    assert_eq!(report["project_copies_erased"], 4);
    assert_eq!(report["missing"], json!([]));
    for material in [
        "older-working-key",
        "newest-working-key",
        "dead-draft-key",
        "orphaned-key",
    ] {
        assert!(!report.to_string().contains(material));
    }
    // Zero per-project copies remain, used or not.
    assert_eq!(f.project_copies(true).await, 0);
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_provider_credentials WHERE tenant_id=$1 AND NOT revoked",
    )
    .bind(f.scope.tenant_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(live, 0);
    for copy in [older, newest, dead, orphan] {
        let (revoked, sealed): (bool, Option<Vec<u8>>) =
            sqlx::query_as("SELECT revoked,sealed FROM memory_provider_credentials WHERE id=$1")
                .bind(copy)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert!(revoked && sealed.is_none());
    }
    // Both projects, including the one whose own copy was older, now call
    // with the newest working key; their old references are ignored.
    f.next_call().await.unwrap();
    assert_eq!(f.last_key(), "newest-working-key");
    g.next_call().await.unwrap();
    assert_eq!(g.last_key(), "newest-working-key");
    // A rerun changes nothing.
    let again = f.ok("POST", ADOPT, 0, Value::Null).await;
    assert_eq!(again["adopted"], json!([]));
    assert_eq!(again["kept"], json!(["fixture"]));
    assert_eq!(again["project_copies_erased"], 0);
}
