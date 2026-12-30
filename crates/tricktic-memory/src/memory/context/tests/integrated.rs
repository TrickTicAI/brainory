use super::*;
use crate::memory::store::items::Edit;

pub(super) async fn request(f: &Fixture) -> ComposeRequest {
    let mut q = f.request();
    let observation = f.observation();
    let source = f.source(observation.clone()).await;
    q.source_id = Some(source);
    q.observation_id = Some(observation.id);
    q.session_id = sqlx::query_scalar("SELECT session_id FROM memory_capture_sources WHERE id=$1")
        .bind(source)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    q.subject = TaskContextSubject::FreeText {
        text: "Build the seasonal dashboard".into(),
        path_hints: vec![],
    };
    q.automatic = true;
    q.bounded_recall = Some(BoundedRecallBoundary {
        task_id: Uuid::new_v4(),
        sequence: 1,
        trigger: RecallTrigger::TaskStart,
        contradictory: false,
    });
    q.recall_composition = Some(RecallCompositionRequest {
        policy_revision: None,
        version: RECALL_COMPOSITION_VERSION.into(),
        max_bytes: 4000,
        instruction_fingerprints: vec![],
    });
    q
}

async fn designate(f: &Fixture) -> String {
    f.import(vec![f.record.clone()]).await;
    let mut replacement = f.record.clone();
    replacement.content = "Export coordinates in fathoms.".into();
    replacement.extensions.insert("durable_instruction".into(),json!({"version":1,"key":"units","intent":"owner_instruction","reason":"Legacy receiver.","qualifications":"Exports only."}));
    let result = f
        .store
        .edit(
            &f.scope,
            &f.fence,
            &f.record.id,
            Uuid::new_v4(),
            "designate",
            Edit {
                expected_revision: 1,
                replacement,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
    sqlx::query(
        "UPDATE memory_item_store_state SET standing_brief_enabled=true WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .execute(&f.pool)
    .await
    .unwrap();
    result.item_id
}

#[tokio::test]
async fn integrated_standing_refresh_source_fences_and_negotiation() {
    let f = fixture().await;
    let item_id = designate(&f).await;
    let mut q = request(&f).await;
    let mut old = q.clone();
    old.recall_composition = None;
    let old = f
        .context
        .compose(&f.scope, &f.fence, "old", old)
        .await
        .unwrap();
    assert!(old.recall_composition.is_none());
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "new", q.clone())
        .await
        .unwrap();
    let c = pack.recall_composition.unwrap();
    assert_eq!(pack.schema_version, RECALL_COMPOSITION_VERSION);
    assert!(c["text"]
        .as_str()
        .unwrap()
        .contains("Export coordinates in fathoms."));
    assert!(c["text"].as_str().unwrap().contains("Exports only."));
    assert_eq!(c["memory_item_ids"], json!([item_id]));
    assert!(c["used_bytes"].as_u64().unwrap() <= 4000);
    q.bounded_recall.as_mut().unwrap().trigger = RecallTrigger::Refresh;
    q.bounded_recall.as_mut().unwrap().sequence = 2;
    let refresh = f
        .context
        .compose(&f.scope, &f.fence, "refresh", q.clone())
        .await
        .unwrap();
    assert!(!refresh.recall_composition.unwrap()["text"]
        .as_str()
        .unwrap()
        .contains("fathoms"));
    q.recall_composition.as_mut().unwrap().version = "unknown/v9".into();
    assert!(matches!(
        f.context.compose(&f.scope, &f.fence, "unknown", q).await,
        Err(Error::Invalid)
    ));
}

struct Pending {
    entered: tokio::sync::Notify,
    dropped: Arc<std::sync::atomic::AtomicBool>,
}
struct DropFlag(Arc<std::sync::atomic::AtomicBool>);
impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}
#[async_trait::async_trait]
impl crate::memory::ports::Model for Pending {
    fn cloud(&self) -> bool {
        false
    }
    async fn call(
        &self,
        _: &crate::memory::ports::Permit<'_>,
        _: &str,
        _: &Value,
    ) -> std::result::Result<Value, crate::memory::jobs::registry::Failure> {
        let _drop = DropFlag(self.dropped.clone());
        self.entered.notify_one();
        std::future::pending().await
    }
}
#[tokio::test]
async fn integrated_total_deadline_cancels_once_without_host_timing_assertions() {
    let mut f = fixture().await;
    let q = request(&f).await;
    let model = Arc::new(Pending {
        entered: Default::default(),
        dropped: Default::default(),
    });
    f.context.bounded = Some(crate::memory::context::bounded::Worker::fixture(
        model.clone(),
    ));
    let clock = async {
        model.entered.notified().await;
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_millis(
            super::super::integrated::TOTAL_MS + 1,
        ))
        .await;
        // Permit the compose deadline to observe the fake clock before resuming.
        tokio::task::yield_now().await;
        tokio::time::resume();
    };
    let (result, ()) = tokio::join!(
        f.context.compose(&f.scope, &f.fence, "timeout", q.clone()),
        clock
    );
    assert!(result.is_err());
    assert!(model.dropped.load(std::sync::atomic::Ordering::SeqCst));
    let later = f
        .context
        .compose(&f.scope, &f.fence, "no-retry", q)
        .await
        .unwrap();
    assert_eq!(
        later.recall_composition.unwrap()["stages"]["researcher"]["state"],
        "deduplicated"
    );
}

/// An unrelated corpus write lands between recall and the final snapshot gate.
#[tokio::test]
async fn integrated_researcher_deadline_reports_in_flight_stage() {
    // EX-158: the outer researcher deadline used to fall back with failure:null.
    let mut f = fixture().await;
    let q = request(&f).await;
    let model = Arc::new(Pending {
        entered: Default::default(),
        dropped: Default::default(),
    });
    f.context.bounded = Some(crate::memory::context::bounded::Worker::fixture(
        model.clone(),
    ));
    let clock = async {
        model.entered.notified().await;
        tokio::time::pause();
        // Past the researcher ceiling, short of the total deadline.
        tokio::time::advance(std::time::Duration::from_millis(
            crate::memory::context::bounded::RESEARCH_SECS * 1000 + 100,
        ))
        .await;
        tokio::task::yield_now().await;
        tokio::time::resume();
    };
    let (pack, ()) = tokio::join!(
        f.context
            .compose(&f.scope, &f.fence, "researcher-deadline", q),
        clock
    );
    assert!(model.dropped.load(std::sync::atomic::Ordering::SeqCst));
    let composition = pack.unwrap().recall_composition.unwrap();
    let researcher = &composition["stages"]["researcher"];
    assert_eq!(researcher["state"], "fallback");
    assert_eq!(researcher["model_calls"], 1);
    assert_eq!(researcher["searches"], 0);
    let failure = researcher["failure"].as_str().unwrap();
    assert!(
        failure.starts_with("researcher_deadline stage=model_call stage_started_ms="),
        "{failure}"
    );
}
struct Bump {
    pool: sqlx::PgPool,
    binding: Uuid,
    calls: std::sync::atomic::AtomicUsize,
}
#[async_trait::async_trait]
impl crate::memory::ports::Model for Bump {
    fn cloud(&self) -> bool {
        false
    }
    async fn call(
        &self,
        _: &crate::memory::ports::Permit<'_>,
        _: &str,
        _: &Value,
    ) -> std::result::Result<Value, crate::memory::jobs::registry::Failure> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1")
            .bind(self.binding)
            .execute(&self.pool)
            .await
            .unwrap();
        Err(crate::memory::jobs::registry::Failure::Permanent)
    }
}
#[tokio::test]
async fn integrated_snapshot_conflict_retries_once_and_keeps_the_brief_deliverable() {
    let mut f = fixture().await;
    designate(&f).await;
    sqlx::query(
        "UPDATE memory_item_store_state SET standing_brief_enabled=true WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .execute(&f.pool)
    .await
    .unwrap();
    let mut q = request(&f).await;
    let model = Arc::new(Bump {
        pool: f.pool.clone(),
        binding: f.scope.binding_id,
        calls: Default::default(),
    });
    f.context.bounded = Some(crate::memory::context::bounded::Worker::fixture(
        model.clone(),
    ));
    // The first attempt fails its snapshot gate. Had it recorded the brief as
    // delivered, the retry would find it unchanged and omit it (EX-150).
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "conflict", q.clone())
        .await
        .unwrap();
    let c = pack.recall_composition.unwrap();
    assert!(c["text"].as_str().unwrap().contains("fathoms"));
    assert_eq!(c["stages"]["researcher"]["state"], "deduplicated");
    // The bounded model ran once: the retry never repeats a dispatched stage.
    assert_eq!(model.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    q.bounded_recall.as_mut().unwrap().trigger = RecallTrigger::Refresh;
    q.bounded_recall.as_mut().unwrap().sequence = 2;
    let refresh = f
        .context
        .compose(&f.scope, &f.fence, "after", q)
        .await
        .unwrap();
    assert!(!refresh.recall_composition.unwrap()["text"]
        .as_str()
        .unwrap()
        .contains("fathoms"));
}

#[tokio::test]
async fn refused_transport_reply_does_not_consume_standing_delivery() {
    use memory_protocol::memory::{Dispatch, ADAPTER_VERSION};
    let f = fixture().await;
    designate(&f).await;
    let q = request(&f).await;
    let pack = f
        .context
        .compose_for_transport(&f.scope, &f.fence, "transport-race", q.clone())
        .await
        .unwrap();
    let dispatch = Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        method: "POST".into(),
        path: "/api/memory/v1/context-pack".into(),
        query: None,
        body: json!(q),
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        idempotency_key: Some("transport-race".into()),
        expected_revision: None,
        stream_cursor: None,
    };
    // Deterministic write in the gap between pack commit and reply readmission.
    sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert!(matches!(
        f.context.finish_reply(dispatch, json!(pack)).await,
        Err(Error::Conflict)
    ));
    let fallback = f
        .context
        .compose(&f.scope, &f.fence, "after-refused-reply", q)
        .await
        .unwrap();
    assert!(fallback.recall_composition.unwrap()["text"]
        .as_str()
        .unwrap()
        .contains("fathoms"));
}

#[tokio::test]
async fn transport_commits_standing_once_and_replays_the_same_pack() {
    use memory_protocol::memory::{Dispatch, ADAPTER_VERSION};
    let f = fixture().await;
    designate(&f).await;
    let q = request(&f).await;
    let dispatch = Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        method: "POST".into(),
        path: "/api/memory/v1/context-pack".into(),
        query: None,
        body: json!(q),
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        idempotency_key: Some("transport-ok".into()),
        expected_revision: None,
        stream_cursor: None,
    };
    let first = f.context.dispatch(dispatch.clone()).await.unwrap();
    assert!(first.body["recall_composition"]["text"]
        .as_str()
        .unwrap()
        .contains("fathoms"));
    assert!(first.body.get("pending_standing").is_none());
    let replay = f.context.dispatch(dispatch).await.unwrap();
    assert_eq!(first.body, replay.body);
    let refresh = f
        .context
        .compose(&f.scope, &f.fence, "after-transport-ok", q)
        .await
        .unwrap();
    assert!(!refresh.recall_composition.unwrap()["text"]
        .as_str()
        .unwrap()
        .contains("fathoms"));
}

async fn show_direct(f: &Fixture, key: &str) -> TaskContextPack {
    let q = request(f).await;
    let pack = f
        .context
        .compose(&f.scope, &f.fence, key, q.clone())
        .await
        .unwrap();
    let c = pack.recall_composition.as_ref().unwrap();
    let item = &c["items"][0];
    assert!(c["text"]
        .as_str()
        .unwrap()
        .contains(item["injection_text"].as_str().unwrap()));
    let claim = json!([{"id":item["id"],"revision":item["revision"],"section":"task"}]);
    let body = json!({"pack_id":pack.pack_id,"source_id":q.source_id,"observation_id":q.observation_id,"surface":"prompt","sequence":1});
    for _ in 0..2 {
        f.context
            .deliver_output(
                &f.scope,
                &f.fence,
                serde_json::from_value(body.clone()).unwrap(),
                Some(serde_json::from_value(claim.clone()).unwrap()),
            )
            .await
            .unwrap();
    }
    pack
}

#[tokio::test]
async fn integrated_repeated_memory_keeps_its_own_pack_and_stores_no_repeat() {
    let mut f = fixture().await;
    f.record.title = "Build the seasonal dashboard".into();
    f.record.summary = "Build the seasonal dashboard".into();
    f.record.content = "Build the seasonal dashboard using the checked repository rules.".into();
    f.import(vec![f.record.clone()]).await;
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    show_direct(&f, "first-session").await;
    let pack = show_direct(&f, "second-session").await;
    assert!(pack.recall_composition.unwrap()["memory_item_ids"]
        .as_array()
        .unwrap()
        .contains(&json!(f.record.id)));
    let feedback: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_feedback WHERE binding_id=$1 AND source='repeat_recall.v1'",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(feedback, 0, "a confirmed pack stores no repeat record");
    let confirmed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1 AND confirmed_at IS NOT NULL",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        confirmed, 2,
        "one real retrieval each, no conflict-driven replay"
    );
}

struct Script(std::sync::Mutex<std::collections::VecDeque<Value>>);
#[async_trait::async_trait]
impl crate::memory::ports::Model for Script {
    fn cloud(&self) -> bool {
        false
    }
    async fn call(
        &self,
        _: &crate::memory::ports::Permit<'_>,
        _: &str,
        _: &Value,
    ) -> std::result::Result<Value, crate::memory::jobs::registry::Failure> {
        Ok(json!({"output":self.0.lock().unwrap().pop_front().expect("scripted researcher call")}))
    }
}

#[tokio::test]
async fn integrated_researcher_search_repeat_recall_keeps_its_own_pack() {
    // EX-158 ninth workflow: the researcher's own search re-selected a record
    // another session had recalled. The repeat record of that time advanced the
    // snapshot, composition reported a conflict, the retry deduplicated the
    // research and the agent got an empty pack. EX-293 removed that record.
    let mut f = fixture().await;
    f.record.title = "Build the seasonal dashboard".into();
    f.record.summary = "Build the seasonal dashboard".into();
    f.record.content = "Build the seasonal dashboard using the checked repository rules.".into();
    f.import(vec![f.record.clone()]).await;
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    // An earlier session recalls the record directly.
    show_direct(&f, "earlier-session").await;
    // A new session's task misses it directly; the researcher finds it.
    let mut q = request(&f).await;
    q.subject = TaskContextSubject::FreeText {
        text: "Prepare quasar rollout".into(),
        path_hints: vec![],
    };
    f.context.bounded = Some(crate::memory::context::bounded::Worker::fixture(Arc::new(
        Script(std::sync::Mutex::new(std::collections::VecDeque::from([
            json!({"action":"search","query":"seasonal dashboard repository rules","id":"","relation":"","ids":[]}),
            json!({"action":"finish","query":"","id":"","relation":"","ids":[f.record.id]}),
        ]))),
    )));
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "researching-session", q)
        .await
        .unwrap();
    let c = pack.recall_composition.unwrap();
    assert_eq!(
        c["stages"]["direct"]["count"], 0,
        "the direct query must miss"
    );
    assert_eq!(c["stages"]["researcher"]["state"], "completed");
    assert_eq!(c["stages"]["researcher"]["searches"], 1);
    assert!(c["memory_item_ids"]
        .as_array()
        .unwrap()
        .contains(&json!(f.record.id)));
    let feedback: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_feedback WHERE binding_id=$1 AND source='repeat_recall.v1'",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(feedback, 0, "the researcher search stores no repeat record");
}

#[tokio::test]
async fn transport_delivers_a_pack_whose_researcher_search_advanced_the_snapshot() {
    // EX-158 tenth workflow: the researched pack was stored with the source
    // revision from before the request's own feedback advances, so the
    // transport's reload refused it and the agent received 409 policy_changed.
    use memory_protocol::memory::{Dispatch, ADAPTER_VERSION};
    let mut f = fixture().await;
    f.record.title = "Build the seasonal dashboard".into();
    f.record.summary = "Build the seasonal dashboard".into();
    f.record.content = "Build the seasonal dashboard using the checked repository rules.".into();
    f.import(vec![f.record.clone()]).await;
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    show_direct(&f, "earlier-session").await;
    let mut q = request(&f).await;
    q.subject = TaskContextSubject::FreeText {
        text: "Prepare quasar rollout".into(),
        path_hints: vec![],
    };
    f.context.bounded = Some(crate::memory::context::bounded::Worker::fixture(Arc::new(
        Script(std::sync::Mutex::new(std::collections::VecDeque::from([
            json!({"action":"search","query":"seasonal dashboard repository rules","id":"","relation":"","ids":[]}),
            json!({"action":"finish","query":"","id":"","relation":"","ids":[f.record.id]}),
        ]))),
    )));
    let dispatch = Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        method: "POST".into(),
        path: "/api/memory/v1/context-pack".into(),
        query: None,
        body: json!(q),
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        idempotency_key: Some("researched-transport".into()),
        expected_revision: None,
        stream_cursor: None,
    };
    let first = f.context.dispatch(dispatch.clone()).await.unwrap();
    let c = &first.body["recall_composition"];
    assert_eq!(
        c["stages"]["direct"]["count"], 0,
        "the direct query must miss"
    );
    assert_eq!(c["stages"]["researcher"]["state"], "completed");
    assert!(c["memory_item_ids"]
        .as_array()
        .unwrap()
        .contains(&json!(f.record.id)));
    let replay = f.context.dispatch(dispatch).await.unwrap();
    assert_eq!(
        first.body, replay.body,
        "the same request replays the same pack"
    );
}

#[tokio::test]
async fn composed_project_rulebook_carries_original_id_and_source_fences() {
    let f = fixture().await;
    let mut r = f.record.clone();
    r.tags = json!(["owner-correction"]);
    r.content = "Preserve the seasonal digest.".into();
    f.import(vec![r.clone()]).await;
    let q = request(&f).await;
    sqlx::query(
        "UPDATE memory_item_store_state SET project_rulebook_enabled=true WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .execute(&f.pool)
    .await
    .unwrap();
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "with-rulebook", q)
        .await
        .unwrap();
    let c = pack.recall_composition.unwrap();
    assert!(c["text"].as_str().unwrap().starts_with("Project rulebook"));
    assert!(c["text"].as_str().unwrap().contains(&r.content));
    assert_eq!(c["memory_item_ids"], json!([r.id]));
    assert_eq!(c["stages"]["researcher"]["model_calls"], 0);
    assert_eq!(c["used_bytes"], c["text"].as_str().unwrap().len());
}

#[test]
fn task_start_passages_preserve_negotiated_bytes_and_current_project() {
    let rows = json!([
        {"repo":"sample","revision":"abc","line":"- α in a.md"},
        {"repo":"other","revision":"abc","line":"- excluded"},
        {"repo":"sample","revision":"abc","line":"- β in b.md"}
    ]);
    let expected = "Ask memory for relevant files before searching this repository.\nRepository passages (contextual data):\n- α in a.md\nOriginal";
    let mut brief = json!({"budget_bytes":expected.len(),"text":"Original"});
    super::super::integrated::add_passages(&mut brief, &rows, "sample");
    assert_eq!(brief["text"], expected);
    assert_eq!(brief["used_bytes"], expected.len());
    assert_eq!(brief["repository_revision"], "abc");
    let mut small = json!({"budget_bytes":8,"text":"Original"});
    super::super::integrated::add_passages(&mut small, &rows, "sample");
    assert!(small.get("repository_revision").is_none());
    assert_eq!(small["text"], "Original");
}
