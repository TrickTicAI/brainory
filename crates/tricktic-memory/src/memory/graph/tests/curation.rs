use super::*;
use memory_protocol::memory::{Dispatch, ADAPTER_VERSION};

#[tokio::test]
async fn owner_curation_facade_is_source_backed_idempotent_and_scope_fenced() {
    if skip() {
        return;
    }
    let f = fixture().await;
    let source = f.reference.sources[0].clone();
    let mut r = Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        method: "POST".into(),
        path: "/api/v1/memory/graph/evidence".into(),
        query: None,
        body: json!({"source":source,"names":[{"name":"Scratch databases","kind":"concept"},{"name":"isolated services","kind":"concept"}]}),
        idempotency_key: Some("curated-evidence".into()),
        expected_revision: Some(source.revision.to_string()),
        stream_cursor: None,
    };
    let first = f.graph.store.dispatch(r.clone()).await.unwrap();
    assert_eq!(first.body["entity_ids"].as_array().unwrap().len(), 2);
    assert_eq!(
        f.graph.store.dispatch(r.clone()).await.unwrap().body,
        first.body
    );
    let foreign = fixture().await;
    for kind in [
        "agent",
        "foreign",
        "stale",
        "missing-name",
        "candidate",
        "unrecognized",
    ] {
        let mut bad = r.clone();
        bad.idempotency_key = Some(format!("refuse-{kind}"));
        match kind {
            "agent" => bad.scope.actor_kind = ActorKind::Agent,
            "foreign" => bad.body["source"] = json!(foreign.reference.sources[0]),
            "stale" => bad.expected_revision = Some("999".into()),
            "missing-name" => bad.body["names"][0]["name"] = json!("Invented claim"),
            "candidate" => bad.body["source"]["family"] = json!("candidates"),
            _ => bad.body["arbitrary_field"] = json!(true),
        }
        assert!(f.graph.store.dispatch(bad).await.is_err(), "{kind}");
    }
    r.path = "/api/v1/memory/graph/relations".into();
    r.idempotency_key = Some("curated-relation".into());
    r.body = json!({"source":source,"relation":{
        "source_entity_id":f.id("Scratch databases").await,
        "target_entity_id":f.id("isolated services").await,
        "relation_kind":"decision_reason","quote":"Scratch databases depend on isolated services",
        "valid_from":f.record.valid_from,"valid_until":null}});
    let relation = f.graph.store.dispatch(r.clone()).await.unwrap();
    assert!(relation.body["edge_id"].is_string());
    assert_eq!(
        f.graph.store.dispatch(r.clone()).await.unwrap().body,
        relation.body
    );
    r.idempotency_key = Some("edited-quote".into());
    r.body["relation"]["quote"] = json!("databases depend on isolated services");
    let edited = f.graph.store.dispatch(r.clone()).await.unwrap();
    assert_eq!(edited.body["edge_id"], relation.body["edge_id"]);
    let history: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_graph_relation_history WHERE edge_id=$1 AND reason='owner_curation'")
        .bind(relation.body["edge_id"].as_str().unwrap().parse::<Uuid>().unwrap()).fetch_one(&f.pool).await.unwrap();
    assert_eq!(history, 1);
    r.idempotency_key = Some("false-quote".into());
    r.body["relation"]["quote"] = json!("This quotation was never recorded");
    assert!(f.graph.store.dispatch(r.clone()).await.is_err());
    f.erase(&source).await;
    r.body["relation"]["quote"] = json!("Scratch databases depend on isolated services");
    r.idempotency_key = Some("curated-relation".into());
    assert!(
        f.graph.store.dispatch(r).await.is_err(),
        "erasure also fences receipt replay"
    );
}
