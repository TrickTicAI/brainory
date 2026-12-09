use super::*;

async fn hold_out(f: &Fixture, session: Uuid) {
    sqlx::query("INSERT INTO memory_causal_ab_sessions(binding_id,actor_id,session_id,revision,enrolled,holdout) VALUES($1,$2,$3,1,true,true)")
        .bind(f.scope.binding_id).bind(f.scope.actor_id).bind(session).execute(&f.pool).await.unwrap();
}

/// EX-153: a holdout withholds automatic memory only. A deliberate recall in
/// a holdout session was refused as capability_denied by its own event.
#[tokio::test]
async fn deliberate_recall_in_a_holdout_session_keeps_its_event() {
    let f = fixture().await;
    let session = Uuid::new_v4();
    hold_out(&f, session).await;
    let v = f
        .retrieval
        .event(
            &f.scope,
            &f.fence,
            json!({"action":"begin","event_id":Uuid::new_v4(),"automatic":false,"expected_legs":1}),
        )
        .await
        .unwrap();
    let mut q = query();
    q.session_id = Some(session);
    q.composition = Some(
        serde_json::from_value(json!({"event_id":v["event_id"],"ticket":v["ticket"]})).unwrap(),
    );
    let reply = f
        .retrieval
        .recall(&f.scope, &f.fence, q, false)
        .await
        .unwrap();
    assert!(!reply["items"].as_array().unwrap().is_empty());
    let legs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_recall_event_legs WHERE event_id=$1 AND session_id=$2",
    )
    .bind(v["event_id"].as_str().unwrap().parse::<Uuid>().unwrap())
    .bind(session)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(legs, 1);
}

#[tokio::test]
async fn automatic_event_in_a_holdout_session_still_fails_closed() {
    let f = empty_fixture().await;
    let session = Uuid::new_v4();
    hold_out(&f, session).await;
    let c = begin(&f, Uuid::new_v4()).await;
    let mut a = f.retrieval.gate(&f.scope, &f.fence).await.unwrap();
    assert!(matches!(
        Retrieval::attach_event(&mut a, &request(&c, session), true).await,
        Err(Error::Denied)
    ));
}
