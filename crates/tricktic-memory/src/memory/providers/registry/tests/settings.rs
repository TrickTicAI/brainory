//! EX-31: the account-level settings API in role terms, on a disposable
//! database with the fake provider only.
use super::*;
use crate::memory::{providers::registry::defaults, runtime_authority::RuntimeAuthority};
use memory_protocol::memory::{providers::roles::Role, settings as api};

impl Fixture {
    pub(super) fn account_request(
        &self,
        method: &str,
        path: &str,
        revision: i64,
        body: Value,
    ) -> Dispatch {
        let mut request = self.request(method, "", revision, body);
        let (path, query) = match path.split_once('?') {
            Some((path, query)) => (path, Some(query.to_owned())),
            None => (path, None),
        };
        request.path = format!("{}{path}", api::PREFIX);
        request.query = query;
        if method == "GET" {
            request.idempotency_key = None;
            request.expected_revision = None;
        }
        request
    }
    pub(super) async fn account_call(
        &self,
        method: &str,
        path: &str,
        revision: i64,
        body: Value,
    ) -> DispatchReply {
        self.service
            .dispatch(self.account_request(method, path, revision, body))
            .await
    }
    pub(super) async fn account_ok<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        revision: i64,
        body: Value,
    ) -> T {
        let reply = self.account_call(method, path, revision, body).await;
        assert_eq!(reply.status, 200, "{method} {path}: {}", reply.body);
        // Every reply is exactly a reply of the published contract.
        serde_json::from_value(reply.body.clone())
            .unwrap_or_else(|e| panic!("{method} {path}: {e}: {}", reply.body))
    }
    pub(super) async fn role(&self, role: Role) -> api::RoleDetail {
        self.account_ok("GET", &format!("/roles/{}", role.key()), 0, Value::Null)
            .await
    }
    /// The role's cloud choice of the first fake model.
    pub(super) async fn cloud_choice(&self, role: Role) -> String {
        self.placed_choice(role, Placement::Cloud).await
    }
    pub(super) async fn placed_choice(&self, role: Role, placement: Placement) -> String {
        let detail = self.role(role).await;
        let choice = detail
            .choices
            .iter()
            .find(|c| c.policy_allowed && c.placement == placement && c.model == "fixture-model")
            .unwrap_or_else(|| panic!("no allowed choice: {:?}", detail.choices));
        choice.id.clone()
    }
    pub(super) async fn draft_role(&self, role: Role, choice: &str) -> api::RoleChange {
        let revision = self.role(role).await.role.revision;
        self.account_ok(
            "PUT",
            &format!("/roles/{}/draft", role.key()),
            revision,
            json!({"choice":choice}),
        )
        .await
    }
    /// Draft, test and apply one role for the account.
    pub(super) async fn choose(&self, role: Role, choice: &str) -> api::RoleChange {
        let drafted = self.draft_role(role, choice).await;
        let path = format!("/roles/{}", role.key());
        let tested: api::RoleTest = self
            .account_ok(
                "POST",
                &format!("{path}/test"),
                drafted.role.revision,
                Value::Null,
            )
            .await;
        assert!(tested.verified, "{}", tested.message);
        self.account_ok(
            "POST",
            &format!("{path}/apply"),
            tested.role.revision,
            Value::Null,
        )
        .await
    }
    async fn default_models(&self) -> Vec<(String, String)> {
        sqlx::query_as("SELECT surface,assignment->'selection'->>'model' FROM memory_account_model_defaults WHERE account_id=$1 AND assignment->>'state'='model' ORDER BY surface")
            .bind(self.scope.tenant_id).fetch_all(&self.pool).await.unwrap()
    }
}

#[test]
fn a_role_is_drafted_tested_and_applied_once_for_every_project() {
    // This fixture drives the full in-process settings dispatcher. Its debug
    // future can exhaust the default libtest stack during release validation.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(exercise_account_role())
        })
        .unwrap()
        .join()
        .unwrap();
}

async fn exercise_account_role() {
    let f = Fixture::new().await;
    f.policies(true).await;
    let other = Fixture::seed(f.pool.clone(), Fake::new(), Some(f.scope.tenant_id)).await;
    let stranger = Fixture::seed(f.pool.clone(), Fake::new(), None).await;

    // Nothing is chosen yet: every role is off and the first-run checklist is open.
    let overview: api::Overview = f.account_ok("GET", "/overview", 0, Value::Null).await;
    assert_eq!(overview.roles.len(), 4);
    assert!(overview
        .roles
        .iter()
        .all(|r| r.state == api::RoleState::Off));
    assert!(!overview.setup.models_chosen && !overview.setup.working);
    // Search choices need a calibrated embedding contract; the fake has none.
    assert!(f.role(Role::Search).await.choices.is_empty());

    // Judge is one model across its three engine surfaces and five jobs.
    let judge = f.role(Role::Judge).await;
    assert_eq!(judge.role.jobs.len(), 5);
    assert_eq!(judge.choices.len(), 4); // two fake models, each with cloud/local placement
    let choice = f.cloud_choice(Role::Judge).await;
    let drafted = f.draft_role(Role::Judge, &choice).await;
    let draft = drafted.role.draft.clone().unwrap();
    assert_eq!(draft.state, api::DraftState::Untested);
    assert_eq!(draft.choice, choice);
    assert!(drafted.role.model.is_none());

    // Apply is refused without a passing test and changes nothing.
    let refused = f
        .account_call(
            "POST",
            "/roles/judge/apply",
            drafted.role.revision,
            Value::Null,
        )
        .await;
    assert_eq!(refused.status, 409);
    assert_eq!(refused.body["code"], "test_required");
    assert!(f.default_models().await.is_empty());

    // A failed test changes nothing in use and keeps the draft.
    f.fake.behavior.store(2, Ordering::SeqCst);
    let failed: api::RoleTest = f
        .account_ok(
            "POST",
            "/roles/judge/test",
            drafted.role.revision,
            Value::Null,
        )
        .await;
    assert!(!failed.verified);
    assert_eq!(failed.checks.len(), 1);
    assert_eq!(failed.checks[0].state, "quota");
    let draft = failed.role.draft.clone().unwrap();
    assert_eq!(draft.state, api::DraftState::Failed);
    assert_eq!(
        draft.reason.as_deref(),
        Some("The account reached its usage or rate limit.")
    );
    assert_eq!(failed.role.state, api::RoleState::Off);
    let refused = f
        .account_call(
            "POST",
            "/roles/judge/apply",
            failed.role.revision,
            Value::Null,
        )
        .await;
    assert_eq!(refused.body["code"], "test_required");
    assert!(f.default_models().await.is_empty());

    // A passing test covers every job of the role: five mode probes.
    f.fake.behavior.store(0, Ordering::SeqCst);
    let calls = f.fake.calls.load(Ordering::SeqCst);
    let tested: api::RoleTest = f
        .account_ok(
            "POST",
            "/roles/judge/test",
            failed.role.revision,
            Value::Null,
        )
        .await;
    assert!(tested.verified, "{}", tested.message);
    assert_eq!(tested.checks.len(), 3);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls + 5);
    assert_eq!(
        tested.role.draft.clone().unwrap().state,
        api::DraftState::Passed
    );

    // A stale revision is refused; an expired test is refused.
    let stale = f
        .account_call(
            "POST",
            "/roles/judge/apply",
            tested.role.revision + 1,
            Value::Null,
        )
        .await;
    assert_eq!(stale.body["code"], "revision_conflict");
    sqlx::query("UPDATE memory_provider_assignments SET checked_at=clock_timestamp()-interval '16 minutes' WHERE binding_id=$1 AND surface='memory.usefulness_judge'")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert_eq!(
        f.role(Role::Judge).await.role.draft.unwrap().state,
        api::DraftState::Expired
    );
    let expired = f
        .account_call(
            "POST",
            "/roles/judge/apply",
            tested.role.revision,
            Value::Null,
        )
        .await;
    assert_eq!(expired.body["code"], "test_required");
    assert!(f.default_models().await.is_empty());

    // Tested again, the apply sets the account default of all three surfaces.
    let applied = f.choose(Role::Judge, &choice).await;
    assert!(applied.index.is_none());
    assert_eq!(applied.role.state, api::RoleState::Working);
    assert!(applied.role.draft.is_none());
    assert_eq!(applied.role.model.clone().unwrap().choice, choice);
    assert!(applied.role.last_success.is_some());
    assert!(applied.role.calls_today >= 6);
    assert_eq!(
        f.default_models().await,
        Role::Judge
            .surfaces()
            .iter()
            .map(|s| (s.key().to_owned(), "fixture-model".to_owned()))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
    );

    // Every other project of the account follows; another account does not.
    assert_eq!(applied.role.projects.total, 3);
    let context = RuntimeAuthority::owned_fixture(f.pool.clone());
    assert!(defaults::reconcile(&context).await.unwrap() >= 2);
    let followed: Vec<String> = sqlx::query_scalar("SELECT surface FROM memory_provider_assignments WHERE binding_id=$1 AND active->>'state'='model' AND active_health='ready' ORDER BY surface")
        .bind(other.scope.binding_id).fetch_all(&f.pool).await.unwrap();
    assert_eq!(followed.len(), 3);
    let judge = f.role(Role::Judge).await;
    assert_eq!(judge.role.projects.following, 3);
    assert!(judge.choices.iter().any(|c| c.current && c.id == choice));
    let foreign: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_provider_assignments WHERE binding_id=$1")
            .bind(stranger.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(foreign, 0);
    // The other project sees the same account-level role, in the same terms.
    let seen = other.role(Role::Judge).await;
    assert_eq!(seen.role.model, judge.role.model);
    assert_eq!(seen.role.state, api::RoleState::Working);

    // The recorded failure reason is reported in one plain sentence.
    let assignment: Value = sqlx::query_scalar("SELECT assignment FROM memory_account_model_defaults WHERE account_id=$1 AND surface='memory.usefulness_judge'")
        .bind(f.scope.tenant_id).fetch_one(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_provider_usage(id,tenant_id,binding_id,actor_id,surface,assignment_revision,assignment,state,purpose,attempts,requests_reserved,reserved_microusd,lineages,incarnations,expires_at,failure) VALUES($1,$2,$3,$4,'memory.usefulness_judge',1,$5,'failed','learning',1,1,0,'{}','{}',now(),$6)")
        .bind(Uuid::new_v4()).bind(f.scope.tenant_id).bind(other.scope.binding_id).bind(f.scope.actor_id).bind(assignment["selection"].clone())
        .bind(json!({"class":"credentials","subtype":"error_during_execution","terminal_reason":null,"api_error":"authentication_error","api_status":401,"check":null}))
        .execute(&f.pool).await.unwrap();
    let overview: api::Overview = f.account_ok("GET", "/overview", 0, Value::Null).await;
    let judge = &overview.roles[3];
    assert_eq!(judge.role, Role::Judge);
    assert_eq!(judge.state, api::RoleState::Failing);
    assert_eq!(
        judge.reason.as_deref(),
        Some("The provider refused the account key; replace the key for this account (HTTP 401).")
    );
    assert!(judge.failed_today >= 1);
    assert!(overview.setup.models_chosen);
    assert_eq!(overview.roles[1].state, api::RoleState::Off);

    // Usage per role and day counts the whole account in role terms.
    let usage: api::Usage = f.account_ok("GET", "/usage?days=2", 0, Value::Null).await;
    assert_eq!((usage.days, usage.time_zone.as_str()), (2, "UTC"));
    assert_eq!(usage.rows.len(), 1);
    let row = &usage.rows[0];
    assert_eq!(row.role, "judge");
    assert_eq!(row.calls, judge.calls_today);
    assert!(row.failed >= 2 && row.metered_microusd > 0 && row.flat_rate_calls == 0);
    assert_eq!(judge.metered_microusd_today, row.metered_microusd);
    for bad in ["/usage?days=0", "/usage?days=91", "/usage?day=2"] {
        assert_eq!(f.account_call("GET", bad, 0, Value::Null).await.status, 400);
    }
    // The cost above is what the provider reported with each call. No reply
    // of this API carries a spending limit of the service's own (ADR 0005).
    for path in [
        "/overview",
        "/accounts",
        "/roles/search",
        "/roles/judge",
        "/usage?days=2",
        "/history",
    ] {
        let reply = f.account_call("GET", path, 0, Value::Null).await;
        assert_eq!(reply.status, 200, "{path}: {}", reply.body);
        let text = reply.body.to_string();
        for word in ["spend", "ceiling", "reserved", "hourly"] {
            assert!(!text.contains(word), "{path} mentions {word}");
        }
    }

    // A late answer among working calls is not failing; mostly late calls
    // are, and the reason names the limit instead of "no reason".
    let finished = |state: &'static str, failure: Option<Value>, offset: i32| {
        let (f, other, assignment) = (&f, &other, &assignment);
        async move {
            sqlx::query("INSERT INTO memory_provider_usage(id,tenant_id,binding_id,actor_id,surface,assignment_revision,assignment,state,purpose,attempts,requests_reserved,reserved_microusd,lineages,incarnations,expires_at,failure,created_at) VALUES($1,$2,$3,$4,'memory.usefulness_judge',1,$5,$6,'learning',1,1,0,'{}','{}',now(),$7,clock_timestamp()+make_interval(secs=>$8))")
                .bind(Uuid::new_v4()).bind(f.scope.tenant_id).bind(other.scope.binding_id).bind(f.scope.actor_id).bind(assignment["selection"].clone())
                .bind(state).bind(failure).bind(f64::from(offset))
                .execute(&f.pool).await.unwrap();
        }
    };
    let timeout = json!({"class":"timeout","limit_ms":1000});
    // Ten newer calls fill the window the status reads.
    for n in 1..=9 {
        finished("succeeded", None, n).await;
    }
    finished("failed", Some(timeout.clone()), 10).await;
    let overview: api::Overview = f.account_ok("GET", "/overview", 0, Value::Null).await;
    assert_eq!(overview.roles[3].state, api::RoleState::Working);
    for n in 11..=15 {
        finished("failed", Some(timeout.clone()), n).await;
    }
    let overview: api::Overview = f.account_ok("GET", "/overview", 0, Value::Null).await;
    assert_eq!(overview.roles[3].state, api::RoleState::Failing);
    assert_eq!(
        overview.roles[3].reason.as_deref(),
        Some("The provider did not answer within the 1000 ms limit.")
    );

    // Change history names the role, the model, who and when.
    let history: api::History = f.account_ok("GET", "/history", 0, Value::Null).await;
    assert_eq!(history.items.len(), 1);
    let entry = &history.items[0];
    assert_eq!(
        (
            entry.kind.as_str(),
            entry.subject.as_str(),
            entry.action.as_str()
        ),
        ("model", "judge", "applied")
    );
    assert_eq!(entry.detail["model"], "fixture-model");
    assert_eq!(entry.actor.id, f.scope.actor_id);
    assert_eq!(entry.actor.kind, "owner");
    assert!(!entry.changed_at.is_empty() && !history.partial);

    // Off is a choice like any other: tested (no provider call), then applied.
    let calls = f.fake.calls.load(Ordering::SeqCst);
    let off = f.choose(Role::Judge, api::OFF).await;
    assert_eq!(off.role.state, api::RoleState::Off);
    assert!(off.role.model.is_none());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
    assert!(f.default_models().await.is_empty());

    // Only the owner uses this API; unknown routes and choices are refused.
    for (method, path) in [
        ("GET", "/overview"),
        ("GET", "/history"),
        ("PUT", "/roles/judge/draft"),
        ("PUT", "/worker"),
    ] {
        let mut agent = f.account_request(method, path, 0, json!({"choice":choice}));
        agent.scope.actor_kind = ActorKind::Agent;
        assert_ne!(f.service.dispatch(agent).await.status, 200, "{path}");
    }
    assert_eq!(
        f.account_call("GET", "/roles/embedding", 0, Value::Null)
            .await
            .status,
        404
    );
    let revision = f.role(Role::Writer).await.role.revision;
    let unknown = f
        .account_call(
            "PUT",
            "/roles/writer/draft",
            revision,
            json!({"choice":"fixture.000000000000"}),
        )
        .await;
    assert_eq!(unknown.status, 404);
}

#[tokio::test]
async fn accounts_connect_test_replace_and_remove_without_returning_the_key() {
    let f = Fixture::new().await;
    f.fake.keyed.store(true, Ordering::SeqCst);
    f.policies(true).await;
    const KEY: &str = "example-account-key-one";

    let accounts: api::Accounts = f.account_ok("GET", "/accounts", 0, Value::Null).await;
    assert_eq!(accounts.accounts.len(), 1);
    let account = &accounts.accounts[0];
    assert_eq!(account.provider, "fixture");
    assert!(!account.connected && account.revision == 0 && account.used_by.is_empty());
    // A key is pasted; only a device sign-in can be ended by its provider.
    assert_eq!(account.connection, api::Connection::ApiKey);
    assert!(!account.sign_in_again);
    // Only an account connected by a device sign-in has one.
    for method in ["GET", "POST", "DELETE"] {
        let login = f
            .account_call(method, "/accounts/fixture/login", 0, Value::Null)
            .await;
        assert_eq!(login.status, 404, "{method}");
    }
    // An account no model of this release uses cannot be connected.
    let unknown = f
        .account_call("PUT", "/accounts/unheard-of", 0, json!({"key":KEY}))
        .await;
    assert_eq!(unknown.status, 404);

    // No model uses the account yet: the key is saved and reported untested.
    let reply = f
        .account_call("PUT", "/accounts/fixture", 0, json!({"key":KEY}))
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert!(!reply.body.to_string().contains(KEY));
    let saved: api::AccountChange = serde_json::from_value(reply.body).unwrap();
    assert!(saved.changed && saved.tested == api::Tested::Skipped);
    assert!(saved.account.connected && !saved.account.verified);
    assert_eq!(saved.account.revision, 1);
    let untestable = f
        .account_call("POST", "/accounts/fixture/test", 1, Value::Null)
        .await;
    assert_eq!(untestable.body["code"], "credential_untestable");

    // The role's test is the key's first live test.
    let ranking = f.role(Role::Ranking).await;
    assert!(ranking
        .choices
        .iter()
        .all(|c| c.account.as_deref() == Some("fixture") && c.account_connected));
    let choice = f.cloud_choice(Role::Ranking).await;
    f.choose(Role::Ranking, &choice).await;
    assert_eq!(f.fake.keys.lock().unwrap().last().cloned().unwrap(), KEY);
    let accounts: api::Accounts = f.account_ok("GET", "/accounts", 0, Value::Null).await;
    assert_eq!(accounts.accounts[0].used_by, vec![Role::Ranking]);
    // That passing test verified the key; its revision did not move.
    assert!(accounts.accounts[0].verified && accounts.accounts[0].verified_at.is_some());
    assert_eq!(accounts.accounts[0].revision, 1);

    // The stored key is tested with one bounded call; a pass marks it verified.
    let calls = f.fake.calls.load(Ordering::SeqCst);
    let tested: api::AccountChange = f
        .account_ok("POST", "/accounts/fixture/test", 1, Value::Null)
        .await;
    assert!(!tested.changed && tested.tested == api::Tested::Passed && tested.account.verified);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls + 1);

    // A replacement that fails its live test leaves the key in use untouched.
    f.fake.behavior.store(1, Ordering::SeqCst);
    let failed: api::AccountChange = f
        .account_ok(
            "PUT",
            "/accounts/fixture",
            1,
            json!({"key":"example-dead-key"}),
        )
        .await;
    assert!(!failed.changed && failed.tested == api::Tested::Failed);
    assert_eq!(failed.account.revision, 1);
    f.fake.behavior.store(0, Ordering::SeqCst);
    // A passing replacement reaches every project on its next call.
    let replaced: api::AccountChange = f
        .account_ok(
            "PUT",
            "/accounts/fixture",
            1,
            json!({"key":"example-account-key-two"}),
        )
        .await;
    assert!(replaced.changed && replaced.tested == api::Tested::Passed);
    assert_eq!(replaced.account.revision, 2);
    assert_eq!(
        f.fake.keys.lock().unwrap().last().cloned().unwrap(),
        "example-account-key-two"
    );
    let stale = f
        .account_call(
            "PUT",
            "/accounts/fixture",
            1,
            json!({"key":"example-stale"}),
        )
        .await;
    assert_eq!(stale.status, 409);
    for bad in [json!({"key":""}), json!({"key":"has space"}), json!({})] {
        assert_eq!(
            f.account_call("PUT", "/accounts/fixture", 2, bad)
                .await
                .status,
            400
        );
    }

    // Removal erases the sealed key; the role that used it reports why it fails.
    let removed: api::AccountChange = f
        .account_ok("DELETE", "/accounts/fixture", 2, Value::Null)
        .await;
    assert!(removed.changed && !removed.account.connected && !removed.account.verified);
    let sealed: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT sealed FROM memory_provider_account_credentials WHERE tenant_id=$1",
    )
    .bind(f.scope.tenant_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(sealed.is_none());
    let ranking = f.role(Role::Ranking).await.role;
    assert_eq!(ranking.state, api::RoleState::Failing);
    assert_eq!(
        ranking.reason.as_deref(),
        Some("No key is connected for the fixture account.")
    );

    // History holds each account change with who; no reply or row has a key.
    let history: api::History = f.account_ok("GET", "/history", 0, Value::Null).await;
    let account_actions: Vec<&str> = history
        .items
        .iter()
        .filter(|i| i.kind == "account")
        .map(|i| i.action.as_str())
        .collect();
    assert_eq!(account_actions, ["removed", "replaced", "connected"]);
    assert!(history.items.iter().all(|i| i.actor.id == f.scope.actor_id));
    let stored: String = sqlx::query_scalar("SELECT coalesce(string_agg(detail::text,''),'') || (SELECT coalesce(string_agg(response::text,''),'') FROM memory_provider_mutations) FROM memory_account_settings_history")
        .fetch_one(&f.pool).await.unwrap();
    for key in [KEY, "example-dead-key", "example-account-key-two"] {
        assert!(!stored.contains(key));
    }
}

#[tokio::test]
async fn worker_model_access_is_set_for_the_account_by_its_owner() {
    let f = Fixture::new().await;
    let other = Fixture::seed(f.pool.clone(), Fake::new(), Some(f.scope.tenant_id)).await;
    let stranger = Fixture::seed(f.pool.clone(), Fake::new(), None).await;
    let egress = |binding: Uuid| {
        let pool = f.pool.clone();
        async move {
            sqlx::query_as::<_, (bool, bool, i64)>("SELECT model_allowed,cloud_allowed,revision FROM memory_job_egress WHERE binding_id=$1")
                .bind(binding).fetch_optional(&pool).await.unwrap()
        }
    };
    let view: api::WorkerView = f.account_ok("GET", "/worker", 0, Value::Null).await;
    assert_eq!(view.worker.models, api::Switch::Off);
    assert_eq!((view.worker.projects.total, view.worker.revision), (3, 0));

    // An agent cannot open it, and a stale revision is refused.
    let mut agent = f.account_request("PUT", "/worker", 0, json!({"models":true,"cloud":true}));
    agent.scope.actor_kind = ActorKind::Agent;
    assert_ne!(f.service.dispatch(agent).await.status, 200);
    let stale = f
        .account_call("PUT", "/worker", 5, json!({"models":true,"cloud":true}))
        .await;
    assert_eq!(stale.status, 409);
    assert!(egress(f.scope.binding_id).await.is_none());
    let invalid = f
        .account_call("PUT", "/worker", 0, json!({"models":false,"cloud":true}))
        .await;
    assert_eq!(invalid.status, 400);

    // One project first, then every project of the account and no other.
    let limited: api::WorkerView = f
        .account_ok(
            "PUT",
            "/worker",
            0,
            json!({"models":true,"cloud":false,"only":[other.scope.binding_id]}),
        )
        .await;
    assert_eq!(limited.worker.models, api::Switch::Mixed);
    assert_eq!(limited.worker.projects.models_on, 1);
    assert_eq!(egress(other.scope.binding_id).await, Some((true, false, 1)));
    let opened: api::WorkerView = f
        .account_ok(
            "PUT",
            "/worker",
            limited.worker.revision,
            json!({"models":true,"cloud":true}),
        )
        .await;
    assert_eq!(opened.worker.models, api::Switch::On);
    assert_eq!(opened.worker.cloud, api::Switch::On);
    assert_eq!(opened.worker.projects.cloud_on, 3);
    assert_eq!(egress(f.scope.binding_id).await, Some((true, true, 1)));
    assert_eq!(egress(other.scope.binding_id).await, Some((true, true, 2)));
    assert!(egress(stranger.scope.binding_id).await.is_none());

    // Asking for the same state rewrites nothing, so no queued work is cancelled.
    let same: api::WorkerView = f
        .account_ok(
            "PUT",
            "/worker",
            opened.worker.revision,
            json!({"models":true,"cloud":true}),
        )
        .await;
    assert_eq!(same.worker.revision, opened.worker.revision);
    let closed: api::WorkerView = f
        .account_ok(
            "PUT",
            "/worker",
            same.worker.revision,
            json!({"models":false,"cloud":false}),
        )
        .await;
    assert_eq!(closed.worker.models, api::Switch::Off);
    assert_eq!(
        egress(other.scope.binding_id).await,
        Some((false, false, 3))
    );

    let history: api::History = f.account_ok("GET", "/history", 0, Value::Null).await;
    let actions: Vec<(&str, &Value)> = history
        .items
        .iter()
        .map(|i| (i.action.as_str(), &i.detail["projects_changed"]))
        .collect();
    assert_eq!(
        actions,
        [
            ("closed", &json!(3)),
            ("opened", &json!(0)),
            ("opened", &json!(3)),
            ("opened", &json!(1))
        ]
    );
    assert!(history.items.iter().all(|i| i.kind == "worker"));
}

#[tokio::test]
async fn settings_refuses_the_writer_as_judge_without_changing_assignments_or_defaults() {
    let f = Fixture::new().await;
    f.policies(true).await;
    let choice = f.cloud_choice(Role::Writer).await;
    f.choose(Role::Writer, &choice).await;
    let before = f.default_models().await;
    let drafted = f.draft_role(Role::Judge, &choice).await;
    let tested: api::RoleTest = f
        .account_ok(
            "POST",
            "/roles/judge/test",
            drafted.role.revision,
            Value::Null,
        )
        .await;
    assert!(tested.verified);
    let refused = f
        .account_call(
            "POST",
            "/roles/judge/apply",
            tested.role.revision,
            Value::Null,
        )
        .await;
    assert_eq!(refused.status, 409);
    assert_eq!(refused.body["code"], "judge_is_writer");
    assert_eq!(f.default_models().await, before);
    assert!(f.role(Role::Judge).await.role.model.is_none());
}

/// EX-37: Claude subscription is a personal-install account type. Where its
/// adapter is not installed the settings site is told nothing about it, even
/// when a token for it was stored by an earlier install.
#[tokio::test]
async fn an_account_type_this_install_does_not_offer_is_not_listed() {
    let f = Fixture::new().await;
    f.fake.keyed.store(true, Ordering::SeqCst);
    sqlx::query("INSERT INTO memory_provider_account_credentials(id,tenant_id,provider,sealed,verified_at) VALUES($1,$2,'claude-subscription','\\x00'::bytea,clock_timestamp())")
        .bind(Uuid::new_v4())
        .bind(f.scope.tenant_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let accounts: api::Accounts = f.account_ok("GET", "/accounts", 0, Value::Null).await;
    let listed: Vec<&str> = accounts
        .accounts
        .iter()
        .map(|a| a.provider.as_str())
        .collect();
    assert_eq!(listed, ["fixture"]);
    let overview: api::Overview = f.account_ok("GET", "/overview", 0, Value::Null).await;
    assert!(overview
        .accounts
        .iter()
        .all(|a| a.provider != "claude-subscription"));
    // The stored token does not count as a connected account either.
    assert!(!overview.setup.account_connected);
    // And it accepts no token here.
    let pasted = f
        .account_call(
            "PUT",
            "/accounts/claude-subscription",
            1,
            json!({"key":"example-setup-token"}),
        )
        .await;
    assert_eq!(pasted.status, 404);
}

#[tokio::test]
async fn accounts_show_only_the_current_credentials_background_pause() {
    let f = Fixture::new().await;
    f.fake.keyed.store(true, Ordering::SeqCst);
    f.policies(true).await;
    let reply = f
        .account_call(
            "PUT",
            "/accounts/fixture",
            0,
            json!({"key":"example-account-key-one"}),
        )
        .await;
    assert_eq!(reply.status, 200);
    sqlx::query("INSERT INTO memory_background_accounts(tenant_id,provider,credential_revision,paused_until,reset_known,failures) VALUES($1,'fixture',1,clock_timestamp()+interval '2 hours',true,1)")
        .bind(f.scope.tenant_id).execute(&f.pool).await.unwrap();
    let accounts: api::Accounts = f.account_ok("GET", "/accounts", 0, Value::Null).await;
    let paused = accounts.accounts[0].background_pause.as_ref().unwrap();
    assert!(paused.reset_known);
    assert_eq!(paused.waiting, 0);
    assert!(!paused.until.is_empty());
    let reply = f
        .account_call(
            "PUT",
            "/accounts/fixture",
            1,
            json!({"key":"example-account-key-two"}),
        )
        .await;
    assert_eq!(reply.status, 200);
    let accounts: api::Accounts = f.account_ok("GET", "/accounts", 0, Value::Null).await;
    assert!(accounts.accounts[0].background_pause.is_none());
}

#[tokio::test]
async fn managed_cli_policy_is_owner_scoped_revision_checked_and_recorded() {
    let mut f = Fixture::new().await;
    let manager = crate::memory::providers::managed::Manager::new(
        std::path::PathBuf::from("/unused-cli-fixture"),
        f.pool.clone(),
    )
    .unwrap();
    // An automatic check from an earlier profile must not opt the current
    // explicit executable into managed selection or show its old refusal.
    let mut tx = f.pool.begin().await.unwrap();
    let mut state = crate::memory::providers::managed::Manager::state(
        &mut tx,
        f.scope.tenant_id,
        crate::memory::providers::managed::Tool::Codex,
        true,
    )
    .await
    .unwrap();
    state.candidate = Some("0.999.0".into());
    state.refused = true;
    crate::memory::providers::managed::Manager::save(
        &mut tx,
        f.scope.tenant_id,
        crate::memory::providers::managed::Tool::Codex,
        &state,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(!manager
        .has_policy(
            f.scope.tenant_id,
            crate::memory::providers::managed::Tool::Codex
        )
        .await
        .unwrap());
    f.service = f
        .service
        .clone()
        .with_managed_clis(manager.clone(), false, false);
    Arc::make_mut(&mut f.service.adapters).insert("codex-subscription".into(), f.fake.clone());
    let path = "/accounts/codex-subscription/cli";
    let first: api::CliStatus = f.account_ok("GET", path, 0, Value::Null).await;
    assert_eq!(first.policy, api::CliPolicy::FollowLatest);
    assert!(!first.managed);
    assert!(first.candidate.is_none() && !first.refused);
    let pinned: api::CliStatus = f
        .account_ok(
            "PUT",
            path,
            first.revision,
            json!({"mode":"stay","version":"0.160.0"}),
        )
        .await;
    assert_eq!(pinned.revision, 1);
    assert!(pinned.managed);
    assert!(manager
        .has_policy(
            f.scope.tenant_id,
            crate::memory::providers::managed::Tool::Codex
        )
        .await
        .unwrap());
    assert_eq!(
        f.account_call("PUT", path, 0, json!({"mode":"follow_latest"}))
            .await
            .status,
        409
    );
    assert_eq!(
        f.account_call("PUT", path, 1, json!({"mode":"stay","version":"../escape"}))
            .await
            .status,
        400
    );
    let history: Value = f.account_ok("GET", "/history", 0, Value::Null).await;
    assert_eq!(history["items"][0]["action"], "cli_policy_changed");
    assert_eq!(
        history["items"][0]["detail"]["policy"]["version"],
        "0.160.0"
    );
    // A release edition cannot gain Claude subscription through the policy route.
    assert_eq!(
        f.account_call("GET", "/accounts/claude-subscription/cli", 0, Value::Null)
            .await
            .status,
        404
    );
    let mut non_owner = f.account_request("PUT", path, 1, json!({"mode":"follow_latest"}));
    non_owner.scope.actor_kind = ActorKind::Agent;
    assert_ne!(f.service.dispatch(non_owner).await.status, 200);
}
