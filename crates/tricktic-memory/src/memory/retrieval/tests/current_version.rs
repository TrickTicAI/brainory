//! EX-183: asked recall and task-start delivery give the current version of a
//! fact. A superseded revision is never returned, and a memory the owner (or a
//! reviewed list) flagged as contradicted is withheld while the newer memory
//! that states the current fact is returned.
use super::*;
use crate::memory::store::items::Edit;

const OLD: &str = "synthetic deploy port is 8080";
const NEW: &str = "synthetic deploy port is 8443";

fn shown(v: &Value) -> (Vec<String>, String) {
    let items = v["items"].as_array().cloned().unwrap_or_default();
    let ids = items
        .iter()
        .filter_map(|i| i["id"].as_str().map(String::from))
        .collect();
    (ids, serde_json::to_string(&items).unwrap().to_lowercase())
}

fn ask() -> Recall {
    let mut q = query();
    q.query_source = None;
    q.query = "synthetic deploy port".into();
    q
}

fn task_start() -> Recall {
    let mut q = query();
    q.query = "synthetic deploy port".into();
    q
}

async fn writable(f: &mut Fixture) {
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
}

/// Both paths: the old wording never appears; asked recall shows the new one.
async fn current_only(f: &Fixture, stale: &str) {
    for (hook, recall) in [(false, ask()), (true, task_start())] {
        let answer = f
            .retrieval
            .recall(&f.scope, &f.fence, recall, hook)
            .await
            .unwrap();
        let (ids, text) = shown(&answer);
        assert!(!ids.iter().any(|id| id == stale), "hook={hook}: {ids:?}");
        assert!(
            !text.contains(OLD),
            "hook={hook}: the old wording was shown"
        );
        if !hook {
            assert!(text.contains(NEW), "asked recall lost the current wording");
        }
    }
}

#[tokio::test]
async fn a_corrected_fact_returns_its_new_wording_and_never_the_old() {
    let mut f = empty_fixture().await;
    let mut old = f.record.clone();
    old.content = format!("The {OLD}.");
    old.title = "Synthetic deploy port".into();
    import(&f, vec![version(old.clone())]).await.unwrap();
    writable(&mut f).await;
    let (ids, text) = shown(
        &f.retrieval
            .recall(&f.scope, &f.fence, ask(), false)
            .await
            .unwrap(),
    );
    assert_eq!(ids, vec![old.id.clone()]);
    assert!(text.contains(OLD));

    let mut replacement = old.clone();
    replacement.content = format!("The {NEW}.");
    f.store
        .edit(
            &f.scope,
            &f.fence,
            &old.id,
            Uuid::new_v4(),
            "mem183-correct",
            Edit {
                expected_revision: 1,
                replacement,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
    current_only(&f, &old.id).await;
}

#[tokio::test]
async fn a_memory_flagged_contradicted_is_withheld_for_the_newer_one() {
    let mut f = empty_fixture().await;
    let mut old = f.record.clone();
    old.content = format!("The {OLD}.");
    old.title = "Synthetic deploy port".into();
    let mut newer = crate::memory::domain::tests::record();
    newer.applicability = old.applicability.clone();
    newer.content = format!("Since the move, the {NEW}.");
    newer.title = "Synthetic deploy port after the move".into();
    import(&f, vec![version(old.clone()), version(newer.clone())])
        .await
        .unwrap();
    writable(&mut f).await;
    let (ids, _) = shown(
        &f.retrieval
            .recall(&f.scope, &f.fence, ask(), false)
            .await
            .unwrap(),
    );
    assert!(ids.contains(&old.id) && ids.contains(&newer.id), "{ids:?}");

    f.store
        .staleness_signal(
            &f.scope,
            &f.fence,
            &old.id,
            &serde_json::json!({"flag":"contradicted"}),
        )
        .await
        .unwrap();
    current_only(&f, &old.id).await;
}
