//! EX-43 (ADR 0002): the owner choosing a model in the settings site admits
//! it. Disposable database, fake provider only.
use super::*;
use crate::memory::{providers::registry::defaults, runtime_authority::RuntimeAuthority};
use memory_protocol::memory::{providers::roles::Role, settings as api};

const CLOUD: &str = "https://provider.invalid/v1/embeddings";
const LOCAL: &str = "http://127.0.0.1:12345/model";

impl Fixture {
    /// (scope, revision, policy) of every spend policy of this account.
    async fn stored(&self) -> BTreeMap<Uuid, (i64, Policy)> {
        let rows: Vec<(Uuid, i64, Value)> = sqlx::query_as(
            "SELECT scope_id,revision,policy FROM memory_provider_policies WHERE tenant_id=$1",
        )
        .bind(self.scope.tenant_id)
        .fetch_all(&self.pool)
        .await
        .unwrap();
        rows.into_iter()
            .map(|(id, revision, p)| (id, (revision, serde_json::from_value(p).unwrap())))
            .collect()
    }
    async fn admissions(&self) -> Vec<api::HistoryEntry> {
        let history: api::History = self.account_ok("GET", "/history", 0, Value::Null).await;
        history
            .items
            .into_iter()
            .filter(|entry| entry.action == "admitted")
            .collect()
    }
    /// Draft and test one choice; the role's test reply.
    async fn try_choice(&self, role: Role, choice: &str) -> api::RoleTest {
        let drafted = self.draft_role(role, choice).await;
        self.account_ok(
            "POST",
            &format!("/roles/{}/test", role.key()),
            drafted.role.revision,
            Value::Null,
        )
        .await
    }
    async fn budget(&self, revision: i64, policy: &Policy) {
        self.ok(
            "PUT",
            "/settings/memory-budget",
            revision,
            json!({"scope":"project","policy":policy}),
        )
        .await;
    }
}

#[tokio::test]
async fn testing_a_model_admits_it_for_the_account_and_every_project() {
    // An account prepared as the activation script leaves it: a tenant policy
    // and project policies that list the cloud address only.
    let f = Fixture::new().await;
    f.policies(true).await;
    let other = Fixture::seed(f.pool.clone(), Fake::new(), Some(f.scope.tenant_id)).await;
    other.policies(false).await;
    let bare = Fixture::seed(f.pool.clone(), Fake::new(), Some(f.scope.tenant_id)).await;
    let stranger = Fixture::seed(f.pool.clone(), Fake::new(), None).await;
    stranger.policies(true).await;
    let global = f.tenant_scope.as_ref().unwrap().binding_id;
    let tenant = f.scope.tenant_id;

    // Nothing is listed as not allowed when testing it would admit it.
    let ranking = f.role(Role::Ranking).await;
    assert_eq!(ranking.choices.len(), 4);
    assert!(ranking
        .choices
        .iter()
        .all(|c| c.policy_allowed && c.policy_reason.is_none()));
    // Looking admits nothing, and neither does a draft.
    let local = f.placed_choice(Role::Ranking, Placement::SelfHosted).await;
    f.draft_role(Role::Ranking, &local).await;
    let before = f.stored().await;
    assert_eq!(before.len(), 3);
    assert!(before.values().all(|(r, p)| *r == 1 && *p == policy()));
    assert!(f.admissions().await.is_empty());

    // The test admits the address in the tenant policy and every project's
    // policy at once; a project without a policy gets the account's.
    let tested = f.try_choice(Role::Ranking, &local).await;
    assert!(tested.verified, "{}", tested.message);
    let mut admitted = policy();
    admitted.endpoints.push(LOCAL.into());
    let after = f.stored().await;
    assert_eq!(after.len(), 5);
    for id in [tenant, f.scope.binding_id, other.scope.binding_id] {
        // No limit and no other entry changed.
        assert_eq!(after[&id], (2, admitted.clone()), "{id}");
    }
    for id in [global, bare.scope.binding_id] {
        assert_eq!(after[&id], (1, admitted.clone()), "{id}");
    }
    assert!(stranger
        .stored()
        .await
        .values()
        .all(|(r, p)| *r == 1 && *p == policy()));
    let entries = f.admissions().await;
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(
        (entry.kind.as_str(), entry.subject.as_str()),
        ("model", "ranking")
    );
    assert_eq!(entry.actor.kind, "owner");
    assert_eq!(
        entry.detail,
        json!({"model":"fixture-model","provider":"fixture","endpoint":LOCAL,
            "region":"fixture-region","account":null,"account_policy":"changed",
            "projects_created":2,"projects_changed":2})
    );
    assert!(stranger.admissions().await.is_empty());

    // Applying it, and testing it again, change no policy and add no line.
    let applied: api::RoleChange = f
        .account_ok(
            "POST",
            "/roles/ranking/apply",
            tested.role.revision,
            Value::Null,
        )
        .await;
    assert_eq!(applied.role.state, api::RoleState::Working);
    assert!(f.try_choice(Role::Ranking, &local).await.verified);
    assert_eq!(f.stored().await, after);
    assert_eq!(f.admissions().await.len(), 1);

    // The per-project budget route still closes an address, and the owner
    // choosing the model again does not reopen it there.
    other.budget(2, &policy()).await;
    assert!(f.try_choice(Role::Ranking, &local).await.verified);
    let closed = f.stored().await;
    assert_eq!(closed[&other.scope.binding_id], (3, policy()));
    assert_eq!(closed[&f.scope.binding_id], after[&f.scope.binding_id]);
    assert_eq!(f.admissions().await.len(), 1);
    // That project says why, in the service's sentence, and its test fails.
    let seen = other.role(Role::Ranking).await;
    for choice in &seen.choices {
        let shut = choice.placement == Placement::SelfHosted;
        assert_eq!(choice.policy_allowed, !shut, "{choice:?}");
        assert_eq!(
            choice.policy_reason.as_deref(),
            shut.then_some("This memory's model rules closed the address this model is called at. Reopen it in the memory budget.")
        );
    }
    assert_eq!(seen.role.state, api::RoleState::Failing);
    let local_there = seen
        .choices
        .iter()
        .find(|c| c.placement == Placement::SelfHosted && c.model == "fixture-model")
        .unwrap()
        .id
        .clone();
    let refused = other.try_choice(Role::Ranking, &local_there).await;
    assert!(!refused.verified);
    assert_eq!(refused.checks[0].state, "policy");
    assert_eq!(f.stored().await, closed);

    // Cloud models turned off stay off: nothing is admitted past that.
    let mut offline = admitted.clone();
    offline.cloud_allowed = false;
    f.budget(2, &offline).await;
    let cloud = f
        .role(Role::Ranking)
        .await
        .choices
        .into_iter()
        .find(|c| c.placement == Placement::Cloud && c.model == "fixture-judge")
        .unwrap();
    assert!(!cloud.policy_allowed);
    assert_eq!(
        cloud.policy_reason.as_deref(),
        Some("Cloud models are turned off in this memory's model rules.")
    );
    let refused = f.try_choice(Role::Ranking, &cloud.id).await;
    assert!(!refused.verified);
    assert_eq!(
        refused.role.draft.unwrap().reason.as_deref(),
        Some("The model rules do not allow this model's provider.")
    );
    assert_eq!(f.stored().await[&f.scope.binding_id], (3, offline));
    assert_eq!(f.admissions().await.len(), 1);
}

#[tokio::test]
async fn an_account_without_a_spend_policy_gets_one_from_the_first_model_test() {
    let f = Fixture::new().await;
    let other = Fixture::seed(f.pool.clone(), Fake::new(), Some(f.scope.tenant_id)).await;
    let global = f.tenant_scope.as_ref().unwrap().binding_id;
    assert!(f.stored().await.is_empty());
    let ranking = f.role(Role::Ranking).await;
    assert!(ranking.choices.iter().all(|c| c.policy_allowed));

    // Draft, test and apply from the settings API alone.
    let choice = f.cloud_choice(Role::Ranking).await;
    let applied = f.choose(Role::Ranking, &choice).await;
    assert_eq!(applied.role.state, api::RoleState::Working);

    // The starting limits of ADR 0002: the most a policy accepts, and no
    // dollar ceiling.
    let started = Policy {
        cloud_allowed: true,
        endpoints: vec![CLOUD.into()],
        regions: vec!["fixture-region".into()],
        sensitivities: vec!["normal".into(), "internal".into(), "sensitive".into()],
        diagnostic_body_capture: false,
        limits: Limits {
            requests_per_hour: 100_000,
            concurrency: 32,
            spend_microusd_per_hour: i64::MAX as u64,
            max_attempts: 2,
            timeout_ms: 180_000,
        },
    };
    let stored = f.stored().await;
    assert_eq!(stored.len(), 4);
    for id in [
        f.scope.tenant_id,
        global,
        f.scope.binding_id,
        other.scope.binding_id,
    ] {
        assert_eq!(stored[&id], (1, started.clone()), "{id}");
    }
    let entries = f.admissions().await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].detail["account_policy"], "created");
    assert_eq!(entries[0].detail["projects_created"], 3);
    assert_eq!(entries[0].detail["projects_changed"], 0);

    // A second address joins the same policy; its limits do not move.
    let local = f.placed_choice(Role::Judge, Placement::SelfHosted).await;
    assert!(f.try_choice(Role::Judge, &local).await.verified);
    let mut both = started.clone();
    both.endpoints.push(LOCAL.into());
    assert!(f
        .stored()
        .await
        .values()
        .all(|(r, p)| *r == 2 && *p == both));

    // A project created afterwards copies the account's policy, as before.
    let late = Fixture::seed(f.pool.clone(), Fake::new(), Some(f.scope.tenant_id)).await;
    let context = RuntimeAuthority::owned_fixture(f.pool.clone());
    assert!(defaults::reconcile(&context).await.unwrap() >= 1);
    assert_eq!(f.stored().await[&late.scope.binding_id], (1, both));
}

#[tokio::test]
async fn connecting_an_account_admits_its_free_key_check() {
    let f = Fixture::new().await;
    f.fake.keyed.store(true, Ordering::SeqCst);
    f.fake.checks.store(true, Ordering::SeqCst);
    assert!(f.stored().await.is_empty());

    // With no policy seeded, the vendor still refuses a dead key at connect.
    let refused: api::AccountChange = f
        .account_ok(
            "PUT",
            "/accounts/fixture",
            0,
            json!({"key":"dead-example-key"}),
        )
        .await;
    assert!(!refused.changed && refused.tested == api::Tested::Failed);
    assert!(!refused.account.connected);
    let stored = f.stored().await;
    assert_eq!(stored.len(), 3);
    assert!(stored.values().all(|(_, p)| p.endpoints == [CLOUD]));
    let entries = f.admissions().await;
    assert_eq!(entries.len(), 1);
    assert_eq!(
        (entries[0].kind.as_str(), entries[0].subject.as_str()),
        ("account", "fixture")
    );
    assert_eq!(entries[0].detail["account"], "fixture");

    // A good key is checked, not saved untested.
    let saved: api::AccountChange = f
        .account_ok(
            "PUT",
            "/accounts/fixture",
            0,
            json!({"key":"example-account-key"}),
        )
        .await;
    assert!(saved.changed && saved.tested == api::Tested::Passed && saved.account.verified);
    assert_eq!(f.stored().await, stored);
    assert_eq!(f.admissions().await.len(), 1);
}

#[test]
fn a_refusal_is_one_sentence_and_only_for_what_stays_refused() {
    use crate::memory::providers::registry::policy::refusal;
    let model = Model {
        provider: "fixture".into(),
        model: "fixture-model".into(),
        model_revision: "r1".into(),
        catalog_revision: "c1".into(),
        parameters: BTreeMap::new(),
        capability: Capability::Rerank,
        placement: Placement::Cloud,
        endpoint: CLOUD.into(),
        region: "fixture-region".into(),
        credential: None,
        space: None,
    };
    let listed = policy();
    let mut unlisted = policy();
    unlisted.endpoints.clear();
    // No policy, a policy that lists it, and one that would take it.
    assert_eq!(refusal(None, None, &model), None);
    assert_eq!(refusal(Some(&listed), Some(&listed), &model), None);
    assert_eq!(refusal(Some(&unlisted), Some(&unlisted), &model), None);
    assert_eq!(refusal(Some(&listed), None, &model), None);
    assert_eq!(refusal(None, Some(&unlisted), &model), None);
    // Listed for the account, missing in the project: closed there.
    assert!(refusal(Some(&listed), Some(&unlisted), &model)
        .unwrap()
        .contains("closed the address"));
    let mut off = policy();
    off.cloud_allowed = false;
    assert_eq!(
        refusal(Some(&off), Some(&listed), &model),
        Some("Cloud models are turned off in this account's model rules.")
    );
    let mut full = unlisted.clone();
    full.endpoints = (0..32)
        .map(|n| format!("https://provider.invalid/{n}"))
        .collect();
    assert_eq!(
        refusal(Some(&full), None, &model),
        Some("The model rules already list as many provider addresses as they can hold.")
    );
}
