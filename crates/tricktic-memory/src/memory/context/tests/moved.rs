//! EX-295: what a write during a briefing does to it. Three fixed points: before
//! the briefing's recall, between that recall and the finished pack, and between
//! the pack and its reply.
use super::super::kept::POINT;
use super::*;
use crate::memory::store::items::Edit;
use memory_protocol::memory::{Dispatch, DispatchReply, ADAPTER_VERSION};
use std::sync::atomic::{AtomicUsize, Ordering};

const OLD: &str = "Fixture context: Northwind backups are retained for thirty days";
const NEW: &str = "Correction: Fixture context: Northwind backups are retained for seven days";

async fn save(f: &Fixture, id: &str, text: &str) {
    let mut r = f.record.clone();
    r.id = id.into();
    r.lineage_id = Uuid::new_v4();
    r.title = text.into();
    r.summary = text.into();
    r.content = text.into();
    f.import(vec![r]).await;
}

async fn change(f: &Fixture, what: &str, turn: usize) {
    let mut old = f.record.clone();
    old.id = "mem_old".into();
    match what {
        "unrelated" => save(f, &format!("mem_unrelated_{turn}"), "harbour kiln").await,
        "matching" => save(f, &format!("mem_new_{turn}"), "Fixture context harbour").await,
        "correction" => save(f, &format!("mem_new_{turn}"), NEW).await,
        "corrected" | "excluded" => {
            let current: Value = sqlx::query_scalar(
                "SELECT payload FROM memory_item_versions WHERE tenant_id=$1 AND lineage_id=
                 (SELECT lineage_id FROM memory_item_versions WHERE tenant_id=$1 AND id='mem_old') AND is_latest",
            )
            .bind(f.scope.tenant_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
            let mut replacement: crate::memory::domain::Record =
                serde_json::from_value(current).unwrap();
            let (id, expected_revision) = (replacement.id.clone(), replacement.revision);
            if what == "excluded" {
                replacement.status = "archived".into();
            } else {
                replacement.content = format!("Fixture context: another text {turn}");
            }
            f.store
                .edit(
                    &f.scope,
                    &f.fence,
                    &id,
                    Uuid::new_v4(),
                    &format!("changed-{turn}"),
                    Edit {
                        expected_revision,
                        replacement,
                        applicability_confirmation: None,
                    },
                )
                .await
                .unwrap();
        }
        "stale" => {
            f.store
                .staleness_signal(
                    &f.scope,
                    &f.fence,
                    "mem_old",
                    &json!({"flag":"contradicted"}),
                )
                .await
                .unwrap();
        }
        "erased" => {
            sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) SELECT tenant_id,binding_id,gen_random_uuid(),991,lineage_id FROM memory_item_versions WHERE tenant_id=$1 AND id='mem_old'")
                .bind(f.scope.tenant_id)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        "revoked" => {
            sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
                .bind(f.grant)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        // As the reference worker does: a new index of the same source.
        "published" => {
            sqlx::query("WITH old AS (UPDATE memory_reference_snapshots SET published=false WHERE published AND source_id IN (SELECT id FROM memory_reference_sources WHERE binding_id=$1) RETURNING *)
              INSERT INTO memory_reference_snapshots(id,source_id,source_revision,incarnation,lineage,commits,sections,coverage,published,deletion_watermark)
              SELECT gen_random_uuid(),source_id,source_revision,incarnation,lineage,commits,sections,coverage,true,deletion_watermark FROM old")
                .bind(f.scope.binding_id)
                .execute(&f.pool)
                .await
                .unwrap();
            sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1")
                .bind(f.scope.binding_id)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        "adapted" => adapt(f, turn as i64 + 2).await,
        _ => unreachable!(),
    }
}

/// The task's own system describes it, or describes it anew.
async fn adapt(f: &Fixture, revision: i64) {
    let id = Uuid::from_u128(f.scope.binding_id.as_u128() ^ 1);
    let source = SourceRef {
        family: "context_adapters".into(),
        id: id.to_string(),
        revision,
        incarnation: Uuid::new_v4(),
        lineage: id,
    };
    let snapshot = AdapterSnapshot {
        subject_kind: "task".into(),
        subject_id: "task_adapted".into(),
        query: "Fixture context".into(),
        paths: vec![],
        external_references: vec![],
        history: vec![],
    };
    f.context
        .register_adapter(&f.scope, &f.fence, source, "normal", snapshot)
        .await
        .unwrap();
}

/// One briefing with the first `times` passes of `at` each writing `what`.
/// Returns the reply and how often the briefing recalled.
async fn during(
    f: &Arc<Fixture>,
    at: &'static str,
    what: &'static str,
    times: usize,
) -> (Result<DispatchReply>, usize) {
    let recalls = Arc::new(AtomicUsize::new(0));
    let (writer, counted, passed) = (f.clone(), recalls.clone(), Arc::new(AtomicUsize::new(0)));
    let step = Arc::new(move |name| {
        let (f, counted, passed) = (writer.clone(), counted.clone(), passed.clone());
        Box::pin(async move {
            if name == "recall" {
                counted.fetch_add(1, Ordering::SeqCst);
            }
            if name == at {
                let turn = passed.fetch_add(1, Ordering::SeqCst);
                if turn < times {
                    change(&f, what, turn).await;
                }
            }
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
    });
    let mut q = f.request();
    if what == "adapted" {
        q.subject = TaskContextSubject::Task {
            task_id: "task_adapted".into(),
            path_hints: vec![],
        };
    }
    let dispatch = Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        method: "POST".into(),
        path: "/api/memory/v1/context-pack".into(),
        query: None,
        body: json!(q),
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        idempotency_key: Some(Uuid::new_v4().to_string()),
        expected_revision: None,
        stream_cursor: None,
    };
    let reply = POINT.scope(step, f.context.dispatch(dispatch)).await;
    (reply, recalls.load(Ordering::SeqCst))
}

async fn project() -> Arc<Fixture> {
    let f = fixture().await;
    f.references().await;
    save(&f, "mem_old", OLD).await;
    Arc::new(f)
}

/// Before the recall, before the pack is stored, before the reply leaves.
const POINTS: [&str; 3] = ["recall", "pack", "reply"];

#[tokio::test]
async fn a_new_memory_neither_repeats_nor_ends_a_briefing() {
    for at in POINTS {
        for what in ["unrelated", "matching"] {
            let f = project().await;
            // Every pass writes: nothing may depend on a quiet second try.
            let (reply, recalls) = during(&f, at, what, 9).await;
            let body = reply.unwrap().body.to_string();
            assert_eq!(recalls, 1, "{what}");
            assert!(body.contains("mem_old"), "{body}");
            // Only a memory that was there before the recall can be in it.
            assert_eq!(
                body.contains("mem_new"),
                what == "matching" && at == "recall"
            );
            if what == "matching" {
                let (next, _) = during(&f, at, what, 0).await;
                assert!(next.unwrap().body.to_string().contains("mem_new"));
            }
        }
    }
}

#[tokio::test]
async fn a_change_of_what_a_briefing_rests_on_is_noticed_at_every_point() {
    for at in POINTS {
        for what in ["corrected", "excluded", "stale", "correction"] {
            let f = project().await;
            let (reply, recalls) = during(&f, at, what, 1).await;
            let body = reply.unwrap().body.to_string();
            let before = at == "recall";
            assert_eq!(recalls, if before { 1 } else { 2 }, "{what}");
            assert!(!body.contains("mem_old"), "{what}: {body}");
        }
        let f = project().await;
        // Another briefing without it or a refusal: both are right.
        if let (Ok(reply), _) = during(&f, at, "erased", 1).await {
            assert!(!reply.body.to_string().contains("mem_old"));
        }
        let f = project().await;
        let (reply, _) = during(&f, at, "revoked", 1).await;
        assert!(reply.is_err());
        // The briefing read the older index before its recall.
        let f = project().await;
        let (reply, recalls) = during(&f, at, "published", 1).await;
        reply.unwrap();
        assert_eq!(recalls, 2);
        let f = project().await;
        adapt(&f, 1).await;
        let (reply, recalls) = during(&f, at, "adapted", 1).await;
        assert!(reply.unwrap().body.to_string().contains("mem_old"));
        assert_eq!(recalls, 2);
    }
    // One change after the other: refused, never the old fact.
    for what in ["corrected", "correction"] {
        let f = project().await;
        let (reply, _) = during(&f, "pack", what, 9).await;
        if let Ok(reply) = reply {
            panic!("{what}: {}", reply.body);
        }
    }
}
