use super::*;

#[tokio::test]
async fn bounded_recall_finds_missing_fact() {
    let mut f = fixture().await;
    let mut fact = f.record.clone();
    fact.id = "mem_bounded_release".into();
    fact.title = "Zephyr release control".into();
    fact.content =
        "Zephyr release requires the amber latch. Keep the latch closed during recovery.".into();
    fact.summary = fact.content.clone();
    f.import(vec![fact.clone()]).await;
    let mut q = f.request();
    q.subject = TaskContextSubject::FreeText {
        text: "Prepare quasar rollout".into(),
        path_hints: vec![],
    };
    let observation = f.observation();
    let source = f.source(observation.clone()).await;
    q.source_id = Some(source);
    q.observation_id = Some(observation.id);
    q.session_id = sqlx::query_scalar("SELECT session_id FROM memory_capture_sources WHERE id=$1")
        .bind(source)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    q.bounded_recall = Some(BoundedRecallBoundary {
        task_id: Uuid::new_v4(),
        sequence: 1,
        trigger: RecallTrigger::TaskStart,
        contradictory: false,
    });
    let mut direct = q.clone();
    direct.bounded_recall = None;
    let missed = f
        .context
        .compose(&f.scope, &f.fence, "direct-misses", direct)
        .await
        .unwrap();
    assert!(missed.sections.experiential_gotchas.entries.is_empty());
    f.context.bounded = Some(crate::memory::context::bounded::Worker::fixture(Arc::new(
        Recorded(std::sync::Mutex::new(std::collections::VecDeque::from([
            json!({"action":"search","query":"Zephyr release amber latch","id":"","relation":"","ids":[]}),
            json!({"action":"finish","query":"","id":"","relation":"","ids":[fact.id]}),
        ]))),
    )));
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "bounded-before", q)
        .await
        .unwrap();
    assert!(
        pack.sections
            .experiential_gotchas
            .entries
            .iter()
            .any(|e| e.memory_item_id == fact.id),
        "direct query misses the required release control; bounded reformulation must find it"
    );
}

struct Recorded(std::sync::Mutex<std::collections::VecDeque<Value>>);
#[async_trait::async_trait]
impl crate::memory::ports::Model for Recorded {
    fn cloud(&self) -> bool {
        false
    }
    async fn call(
        &self,
        _: &crate::memory::ports::Permit<'_>,
        _: &str,
        input: &Value,
    ) -> std::result::Result<Value, crate::memory::jobs::registry::Failure> {
        let mut output = self
            .0
            .lock()
            .unwrap()
            .pop_front()
            .expect("bounded recorded calls");
        if let Some(expected) = output
            .as_object_mut()
            .and_then(|o| o.remove("_expected_ids"))
        {
            let actual: std::collections::BTreeSet<_> = input["evidence"]["records"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v["id"].as_str().unwrap())
                .collect();
            let expected: std::collections::BTreeSet<_> = expected
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            assert_eq!(
                actual, expected,
                "the model only sees records retrieved so far"
            );
        }
        Ok(json!({"output":output}))
    }
}

mod chain;
mod controls;

async fn request(f: &Fixture) -> ComposeRequest {
    let mut q = f.request();
    q.subject = TaskContextSubject::FreeText {
        text: "Prepare quasar rollout".into(),
        path_hints: vec![],
    };
    let o = f.observation();
    let source = f.source(o.clone()).await;
    q.source_id = Some(source);
    q.observation_id = Some(o.id);
    q.session_id = sqlx::query_scalar("SELECT session_id FROM memory_capture_sources WHERE id=$1")
        .bind(source)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    q.bounded_recall = Some(BoundedRecallBoundary {
        task_id: Uuid::new_v4(),
        sequence: 1,
        trigger: RecallTrigger::TaskStart,
        contradictory: false,
    });
    q
}
fn action(kind: &str, value: &str) -> Value {
    json!({"action":kind,"query":if kind=="search"{value}else{""},"id":"","relation":"","ids":if kind=="finish"{vec![value]}else{vec![]}})
}
fn recorded(f: &mut Fixture, actions: Vec<Value>) {
    f.context.bounded = Some(crate::memory::context::bounded::Worker::fixture(Arc::new(
        Recorded(std::sync::Mutex::new(actions.into())),
    )));
}
fn fact(f: &Fixture, id: &str, title: &str, content: &str) -> crate::memory::domain::Record {
    let mut r = f.record.clone();
    r.id = id.into();
    r.lineage_id = Uuid::new_v4();
    r.aliases.clear();
    r.title = title.into();
    r.content = content.into();
    r.summary = content.into();
    r
}
async fn state(f: &Fixture) -> (String, i32, i32) {
    sqlx::query_as("SELECT state,model_calls,searches FROM memory_bounded_attempts WHERE tenant_id=$1 ORDER BY created_at DESC LIMIT 1").bind(f.scope.tenant_id).fetch_one(&f.pool).await.unwrap()
}
