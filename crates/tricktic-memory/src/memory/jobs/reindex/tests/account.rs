//! EX-31: changing the account's Search model re-indexes every project into
//! a separate index, keeps the old one serving until the new one is complete,
//! can be cancelled, and removes nothing.
use super::*;
use crate::memory::providers::registry::defaults;
use memory_protocol::memory::settings as api;

impl Fixture {
    async fn account<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        revision: i64,
        body: Value,
    ) -> T {
        let mut request = self.request(method, &format!("{}{path}", api::PREFIX), revision, body);
        if method == "GET" {
            request.idempotency_key = None;
            request.expected_revision = None;
        }
        let reply = self.providers.dispatch(request).await;
        assert_eq!(reply.status, 200, "{method} {path}: {}", reply.body);
        serde_json::from_value(reply.body.clone())
            .unwrap_or_else(|e| panic!("{method} {path}: {e}: {}", reply.body))
    }
    async fn index(&self) -> api::Index {
        self.account::<api::IndexView>("GET", "/index", 0, Value::Null)
            .await
            .index
    }
    async fn read_pointer(&self) -> (Option<Uuid>, Option<Uuid>) {
        sqlx::query_as(
            "SELECT space_id,previous_space_id FROM memory_embedding_reads WHERE binding_id=$1",
        )
        .bind(self.scope.binding_id)
        .fetch_optional(&self.pool)
        .await
        .unwrap()
        .unwrap_or((None, None))
    }
    async fn vectors(&self, space: Uuid) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_vectors v JOIN memory_embedding_spaces e ON e.model_space=v.model_space WHERE e.id=$1")
            .bind(space).fetch_one(&self.pool).await.unwrap()
    }
    /// The worker's schedule: projects follow the account defaults, then the
    /// re-index advances one batch.
    async fn tick(&self) {
        defaults::reconcile(&RuntimeAuthority::owned_fixture(self.pool.clone()))
            .await
            .unwrap();
        self.service.advance_accounts().await.unwrap();
    }
    /// A complete index in the 256-dimension space that reads use.
    async fn old_index(&self) -> Uuid {
        let revision = self.ready(256).await;
        let run = id(&self.activate(revision).await);
        self.drain().await;
        self.switch(run, None, false).await;
        let (space, _) = self.read_pointer().await;
        space.unwrap()
    }
    /// Draft, test and apply the release's Search model for the account.
    async fn change_search_model(&self) -> api::RoleChange {
        let detail: api::RoleDetail = self.account("GET", "/roles/search", 0, Value::Null).await;
        assert_eq!(detail.choices.len(), 1, "{:?}", detail.choices);
        assert!(detail.choices[0].policy_allowed && !detail.choices[0].current);
        let drafted: api::RoleChange = self
            .account(
                "PUT",
                "/roles/search/draft",
                detail.role.revision,
                json!({"choice":detail.choices[0].id}),
            )
            .await;
        let tested: api::RoleTest = self
            .account(
                "POST",
                "/roles/search/test",
                drafted.role.revision,
                Value::Null,
            )
            .await;
        assert!(tested.verified, "{}", tested.message);
        self.account(
            "POST",
            "/roles/search/apply",
            tested.role.revision,
            Value::Null,
        )
        .await
    }
}

#[tokio::test]
async fn search_model_change_reindexes_and_switches_only_when_complete() {
    let f = Fixture::new(3).await;
    let old = f.old_index().await;
    assert_eq!(f.vectors(old).await, 3);
    assert_eq!(f.index().await.state, api::IndexState::Idle);

    let applied = f.change_search_model().await;
    let index = applied.index.expect("a Search change starts a re-index");
    assert_eq!(index.state, api::IndexState::Running);
    assert_eq!((index.projects.total, index.projects.waiting), (1, 1));
    assert_eq!(index.model, applied.role.model);
    // Applying moved no reads and queued no provider work by itself.
    assert_eq!(f.read_pointer().await, (Some(old), None));

    // With background model access off the project is reported, not skipped.
    let worker: api::WorkerView = f.account("GET", "/worker", 0, Value::Null).await;
    let closed: api::WorkerView = f
        .account(
            "PUT",
            "/worker",
            worker.worker.revision,
            json!({"models":false,"cloud":false}),
        )
        .await;
    f.tick().await;
    let blocked = f.index().await;
    assert_eq!(blocked.projects.blocked, 1);
    assert_eq!(blocked.problems.len(), 1);
    assert_eq!(blocked.problems[0].project, "fixture-project");
    assert!(blocked.problems[0]
        .reason
        .as_deref()
        .unwrap()
        .starts_with("Background model access is off"));
    assert_eq!(f.read_pointer().await, (Some(old), None));
    let _: api::WorkerView = f
        .account(
            "PUT",
            "/worker",
            closed.worker.revision,
            json!({"models":true,"cloud":true}),
        )
        .await;

    // The backfill fills a separate index; reads stay on the old one.
    let calls = f.fake.calls.load(Ordering::SeqCst);
    f.tick().await;
    let running = f.index().await;
    assert_eq!(running.state, api::IndexState::Running);
    assert_eq!(running.projects.indexing, 1);
    assert_eq!((running.memories.total, running.memories.indexed), (3, 0));
    assert_eq!(f.read_pointer().await, (Some(old), None));
    f.drain().await;
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls + 3);
    assert_eq!(f.read_pointer().await, (Some(old), None));

    // Complete: reads switch, the old index is kept for rollback.
    f.tick().await;
    let ready = f.index().await;
    assert_eq!(ready.state, api::IndexState::Ready);
    assert_eq!((ready.projects.ready, ready.projects.total), (1, 1));
    assert_eq!((ready.memories.total, ready.memories.indexed), (3, 3));
    assert!(ready.finished_at.is_some() && ready.problems.is_empty());
    let (new, previous) = f.read_pointer().await;
    let new = new.unwrap();
    assert_ne!(new, old);
    assert_eq!(previous, Some(old));
    assert_eq!(f.vectors(new).await, 3);
    assert_eq!(f.vectors(old).await, 3);
    let dimensions: i32 = sqlx::query_scalar("SELECT (c.model_space->>'dimensions')::int FROM memory_retrieval_config c WHERE c.binding_id=$1 AND c.provider_allowed")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(dimensions, 1024);
    // A further tick has nothing left to do.
    f.tick().await;
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls + 3);

    let role: api::RoleDetail = f.account("GET", "/roles/search", 0, Value::Null).await;
    assert_eq!(role.role.state, api::RoleState::Working);
    assert!(role.choices[0].current);
    let history: api::History = f.account("GET", "/history", 0, Value::Null).await;
    let actions: Vec<(&str, &str)> = history
        .items
        .iter()
        .filter(|i| i.kind != "account" && i.kind != "worker")
        .map(|i| (i.kind.as_str(), i.action.as_str()))
        .collect();
    assert_eq!(actions, [("index", "started"), ("model", "applied")]);
}

#[tokio::test]
async fn a_cancelled_reindex_leaves_the_old_index_serving_and_can_start_again() {
    let f = Fixture::new(3).await;
    let old = f.old_index().await;
    f.change_search_model().await;
    f.tick().await;
    let running = f.index().await;
    assert_eq!(running.projects.indexing, 1);

    // A stale revision is refused; the cancel pauses the project's backfill.
    let stale: DispatchReply = f
        .providers
        .dispatch(f.request(
            "POST",
            &format!("{}/index/cancel", api::PREFIX),
            running.revision + 1,
            Value::Null,
        ))
        .await;
    assert_eq!(stale.status, 409);
    let cancelled: api::IndexView = f
        .account("POST", "/index/cancel", running.revision, Value::Null)
        .await;
    assert_eq!(cancelled.index.state, api::IndexState::Cancelled);
    let backfills: Vec<String> = sqlx::query_scalar(
        "SELECT state FROM memory_embedding_reindexes WHERE binding_id=$1 AND state<>'ready'",
    )
    .bind(f.scope.binding_id)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(backfills, ["paused"]);
    let calls = f.fake.calls.load(Ordering::SeqCst);
    f.drain().await;
    f.tick().await;
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
    assert_eq!(f.index().await.state, api::IndexState::Cancelled);
    // Nothing was truncated and reads never moved.
    assert_eq!(f.read_pointer().await, (Some(old), None));
    assert_eq!(f.vectors(old).await, 3);
    let again = f
        .providers
        .dispatch(f.request(
            "POST",
            &format!("{}/index/cancel", api::PREFIX),
            cancelled.index.revision,
            Value::Null,
        ))
        .await;
    assert_eq!(again.status, 409);

    // Starting again continues to a complete new index.
    let started: api::IndexView = f
        .account(
            "POST",
            "/index/start",
            cancelled.index.revision,
            Value::Null,
        )
        .await;
    assert_eq!(started.index.state, api::IndexState::Running);
    f.tick().await;
    f.drain().await;
    f.tick().await;
    assert_eq!(f.index().await.state, api::IndexState::Ready);
    let (new, previous) = f.read_pointer().await;
    assert_eq!(previous, Some(old));
    assert_eq!(f.vectors(new.unwrap()).await, 3);
    assert_eq!(f.vectors(old).await, 3);
}
