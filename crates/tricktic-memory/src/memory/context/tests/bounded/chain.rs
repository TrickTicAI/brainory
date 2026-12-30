use super::*;
use memory_protocol::memory::{Dispatch, ADAPTER_VERSION};

async fn seed(f: &Fixture, id: &str, names: &[&str]) -> SourceRef {
    let mut a = f
        .store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    let row = a.stored(id).await.unwrap();
    let incarnation = sqlx::query_scalar(
        "SELECT incarnation_id FROM memory_item_sources WHERE tenant_id=$1 AND item_id=$2",
    )
    .bind(f.scope.tenant_id)
    .bind(id)
    .fetch_one(&mut *a.tx)
    .await
    .unwrap();
    let source = SourceRef {
        family: "items".into(),
        id: id.into(),
        revision: row.revision,
        lineage: row.lineage_id,
        incarnation,
    };
    a.commit().await.unwrap();
    curate(f, "evidence", id, &source, json!({"names":names.iter().map(|name| json!({"name":name,"kind":"concept"})).collect::<Vec<_>>()})).await;
    source
}
async fn edge(
    f: &Fixture,
    source: SourceRef,
    left: &str,
    right: &str,
    relation: &str,
    quote: &str,
) {
    let mut ids: Vec<Uuid> = vec![];
    for name in [left, right] {
        ids.push(
            sqlx::query_scalar(
                "SELECT id FROM memory_graph_entities WHERE binding_id=$1 AND canonical_name=$2",
            )
            .bind(f.scope.binding_id)
            .bind(name)
            .fetch_one(&f.pool)
            .await
            .unwrap(),
        );
    }
    curate(
        f,
        "relations",
        relation,
        &source,
        json!({"relation":{
        "source_entity_id":ids[0],"target_entity_id":ids[1],"relation_kind":relation,
        "quote":quote,"valid_from":"2026-01-01T00:00:00Z","valid_until":null}}),
    )
    .await;
}
async fn curate(f: &Fixture, route: &str, key: &str, source: &SourceRef, mut body: Value) {
    body["source"] = json!(source);
    f.store
        .dispatch(Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            scope: f.scope.clone(),
            fence: f.fence.clone(),
            method: "POST".into(),
            path: format!("/api/v1/memory/graph/{route}"),
            query: None,
            body,
            idempotency_key: Some(format!("curate-{key}")),
            expected_revision: Some(source.revision.to_string()),
            stream_cursor: None,
        })
        .await
        .unwrap();
}
fn follow(id: &str, relation: &str) -> Value {
    json!({"action":"follow","query":"","id":id,"relation":relation,"ids":[]})
}

#[tokio::test]
async fn bounded_recall_follows_curated_decision_reason_resolution_and_revalidates_delivery() {
    let mut f = fixture().await;
    let decision = fact(
        &f,
        "mem_decision",
        "Zephyr latch decision",
        "Decision: keep the amber latch closed during recovery.",
    );
    let reason=fact(&f,"mem_reason","Recovery rationale","Decision has reason Retry duplication. Retry duplication can corrupt recovery; this is not a reason to disable retries elsewhere.");
    let resolution=fact(&f,"mem_resolution","Accepted repair","Retry duplication has resolution Idempotent replay. The accepted repair resolves recovery only; retain the latch for older releases.");
    f.import(vec![decision.clone(), reason.clone(), resolution.clone()])
        .await;
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs[0] = 2;
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    seed(&f, &decision.id, &["Decision"]).await;
    let rs = seed(&f, &reason.id, &["Decision", "Retry duplication"]).await;
    let ss = seed(
        &f,
        &resolution.id,
        &["Retry duplication", "Idempotent replay"],
    )
    .await;
    edge(
        &f,
        rs,
        "Decision",
        "Retry duplication",
        "decision_reason",
        "Decision has reason Retry duplication.",
    )
    .await;
    edge(
        &f,
        ss,
        "Retry duplication",
        "Idempotent replay",
        "resolution",
        "Retry duplication has resolution Idempotent replay.",
    )
    .await;
    let mut q = request(&f).await;
    q.max_tokens = 16000;
    let mut actions = vec![
        action("search", "Zephyr"),
        follow(&decision.id, "decision_reason"),
        follow(&reason.id, "resolution"),
        action("finish", &resolution.id),
    ];
    actions[0]["_expected_ids"] = json!([]);
    actions[1]["_expected_ids"] = json!([decision.id]);
    actions[2]["_expected_ids"] = json!([decision.id, reason.id]);
    actions[3]["_expected_ids"] = json!([decision.id, reason.id, resolution.id]);
    recorded(&mut f, actions);
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "chain", q.clone())
        .await
        .unwrap();
    assert_eq!(state(&f).await.0, "completed", "{:?}", pack.warnings);
    let entries = &pack.sections.experiential_gotchas.entries;
    for r in [&decision, &reason, &resolution] {
        let e = entries
            .iter()
            .find(|e| e.memory_item_id == r.id)
            .expect("complete relationship evidence");
        assert!(e.summary.starts_with(&r.content));
        assert!(e.summary.contains("Qualifications (source fields)"));
        assert!(e
            .provenance
            .iter()
            .any(|p| p.source_ref == r.id && p.revision == r.revision.to_string()));
        assert_eq!(
            e.relevance_score, 0.0,
            "graph evidence has no recycled relevance score"
        );
    }
    assert_eq!(state(&f).await, ("completed".into(), 4, 1));
    let delivery = DeliveryRequest {
        pack_id: pack.pack_id.clone(),
        source_id: q.source_id.unwrap(),
        observation_id: q.observation_id.unwrap(),
        surface: "managed_launch".into(),
        sequence: 1,
    };
    let receipt = f
        .context
        .deliver(&f.scope, &f.fence, delivery.clone())
        .await
        .unwrap();
    temporary_delivery(&pack, &receipt, &q);
    // Missing, fabricated and unsupported edges never become model facts.
    let mut next = q.clone();
    next.bounded_recall.as_mut().unwrap().sequence = 2;
    next.bounded_recall.as_mut().unwrap().task_id = Uuid::new_v4();
    recorded(
        &mut f,
        vec![action("search", "Zephyr"), follow(&decision.id, "invented")],
    );
    let bad = f
        .context
        .compose(&f.scope, &f.fence, "unsupported", next)
        .await
        .unwrap();
    assert!(bad.sections.experiential_gotchas.entries.is_empty());
    assert_eq!(state(&f).await.0, "fallback");
    assert!(
        f.context
            .deliver(&f.scope, &f.fence, delivery)
            .await
            .is_err(),
        "task change invalidates old delivery"
    );
}

fn temporary_delivery(pack: &TaskContextPack, receipt: &Value, q: &ComposeRequest) {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/tests/mem131_delivery.py"
    );
    let mut child = Command::new("python3")
        .args(["-I", script])
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            &serde_json::to_vec(&json!({"pack":pack,"receipt":receipt,"request":q})).unwrap(),
        )
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["delivered"], 3);
}

#[tokio::test]
async fn bounded_recall_source_revision_and_erasure_invalidate_completed_pack() {
    for change in ["revision", "erase"] {
        let mut f = fixture().await;
        let q = request(&f).await;
        let r = fact(
            &f,
            "mem_revision",
            "Zephyr release",
            "Zephyr release amber latch.",
        );
        f.import(vec![r.clone()]).await;
        recorded(
            &mut f,
            vec![action("search", "Zephyr release"), action("finish", &r.id)],
        );
        let pack = f
            .context
            .compose(&f.scope, &f.fence, "fresh", q.clone())
            .await
            .unwrap();
        assert_eq!(pack.sections.experiential_gotchas.entries.len(), 1);
        if change == "revision" {
            let mut replacement = r.clone();
            replacement.id = "mem_corrected".into();
            replacement.predecessor_id = Some(r.id.clone());
            replacement.revision = 2;
            replacement.content =
                "Zephyr release now requires the violet latch; amber was historical.".into();
            replacement.summary = replacement.content.clone();
            f.store
                .edit(
                    &f.scope,
                    &f.fence,
                    &r.id,
                    Uuid::new_v4(),
                    "correct",
                    crate::memory::store::items::Edit {
                        expected_revision: 1,
                        replacement,
                        applicability_confirmation: None,
                    },
                )
                .await
                .unwrap();
        } else {
            sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,1,$4)").bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(Uuid::new_v4()).bind(r.lineage_id).execute(&f.pool).await.unwrap();
        }
        assert!(
            f.context
                .deliver(
                    &f.scope,
                    &f.fence,
                    DeliveryRequest {
                        pack_id: pack.pack_id,
                        source_id: q.source_id.unwrap(),
                        observation_id: q.observation_id.unwrap(),
                        surface: "prompt".into(),
                        sequence: 1
                    }
                )
                .await
                .is_err(),
            "{change}"
        );
    }
}

/// EX-295: a briefing with a researcher's finds still needs the exact number. The
/// direct recall never had them, so it cannot say whether they changed.
#[tokio::test]
async fn a_find_that_was_contradicted_in_the_middle_is_not_delivered() {
    for at in ["none", "pack", "reply"] {
        let mut f = fixture().await;
        let decision = fact(
            &f,
            "mem_decision",
            "Quasar rollout decision",
            "Decision: prepare quasar rollout with the amber latch closed.",
        );
        let reason = fact(
            &f,
            "mem_reason",
            "Recovery rationale",
            "Decision has reason Retry duplication.",
        );
        f.import(vec![decision.clone(), reason.clone()]).await;
        f.fence.mode = Mode::Learn;
        f.fence.policy_epochs[0] = 2;
        sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .execute(&f.pool)
            .await
            .unwrap();
        seed(&f, &decision.id, &["Decision"]).await;
        let source = seed(&f, &reason.id, &["Decision", "Retry duplication"]).await;
        edge(
            &f,
            source,
            "Decision",
            "Retry duplication",
            "decision_reason",
            "Decision has reason Retry duplication.",
        )
        .await;
        let mut q = request(&f).await;
        q.max_tokens = 16000;
        // It only follows a relation. No search of its own shows that it was here.
        recorded(
            &mut f,
            vec![
                follow(&decision.id, "decision_reason"),
                action("finish", &reason.id),
            ],
        );
        let f = Arc::new(f);
        let (writer, id) = (f.clone(), reason.id.clone());
        let step = Arc::new(move |name| {
            let (f, id) = (writer.clone(), id.clone());
            Box::pin(async move {
                if name == at {
                    f.store
                        .staleness_signal(&f.scope, &f.fence, &id, &json!({"flag":"contradicted"}))
                        .await
                        .unwrap();
                }
            }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        });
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
        let reply = crate::memory::context::kept::POINT
            .scope(step, f.context.dispatch(dispatch))
            .await;
        assert_eq!(state(&f).await, ("completed".into(), 2, 0), "{at}");
        // Without the find or refused: both are right.
        let found = reply.is_ok_and(|r| r.body.to_string().contains(&reason.id));
        assert_eq!(found, at == "none", "{at}");
    }
}
