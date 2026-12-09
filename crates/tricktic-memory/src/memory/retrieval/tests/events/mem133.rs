use super::*;

#[tokio::test]
async fn mem133_event_leg_missingness_and_deliberate_ack_are_distinct() {
    let f = empty_fixture().await;
    let g = leg(&f, true, f.scope.actor_id).await;
    // Exercise the actual deliberate endpoint, including a missing global leg
    // and an event that never reached any leg. No invented delivery ACK.
    for scenario in [
        "success",
        "degraded",
        "both_degraded",
        "timeout",
        "configuration",
        "absent",
        "unknown",
    ] {
        let v = f.retrieval.event(&f.scope, &f.fence,
            json!({"action":"begin","event_id":Uuid::new_v4(),"automatic":false,"expected_legs":2}))
            .await.unwrap();
        let c: Composition =
            serde_json::from_value(json!({"event_id":v["event_id"],"ticket":v["ticket"]})).unwrap();
        for (index, scope) in [&f.scope, &g].into_iter().enumerate() {
            if scenario == "unknown" || (scenario == "absent" && index == 1) {
                continue;
            }
            let q = Recall {
                automatic: false,
                composition: Some(c.clone()),
                session_id: Some(Uuid::new_v4()),
                ..query()
            };
            if index == 0 && matches!(scenario, "timeout" | "configuration") {
                let id = f
                    .retrieval
                    .observe_start(scope, &f.fence, &q, false, ASKED_MS)
                    .await
                    .unwrap();
                let error = if scenario == "timeout" {
                    Error::Timeout
                } else {
                    Error::Conflict
                };
                f.retrieval.observe_end(id, &Err(error), &json!({})).await;
            } else {
                let reply = f.retrieval.recall(scope, &f.fence, q, false).await.unwrap();
                assert_eq!(reply["degradation"]["reason"], "backend_unavailable");
                // Reducer fixture: supply terminal labels explicitly. Provider-free
                // recall is correctly degraded; tests/mem133.rs checks timeouts.
                sqlx::query("UPDATE memory_recall_observations SET outcome='succeeded',failure_class=NULL WHERE composition_id=$1 AND binding_id=$2")
                    .bind(c.event_id).bind(scope.binding_id).execute(&f.pool).await.unwrap();
                if scenario == "both_degraded" || (scenario == "degraded" && index == 0) {
                    sqlx::query("UPDATE memory_recall_observations SET outcome='degraded',failure_class='latency_budget_exceeded' WHERE composition_id=$1 AND binding_id=$2")
                        .bind(c.event_id).bind(scope.binding_id).execute(&f.pool).await.unwrap();
                }
            }
        }
        let unit: Value = sqlx::query_scalar("SELECT to_jsonb(u)-'event_id' FROM memory_recall_event_units($1,clock_timestamp()) u WHERE event_id=$2")
            .bind(f.scope.binding_id).bind(c.event_id).fetch_one(&f.pool).await.unwrap();
        let expected = match scenario {
            "success" => "succeeded",
            "degraded" | "both_degraded" => "degraded",
            "timeout" | "configuration" => "failed",
            "absent" => "unfinished",
            _ => "unknown",
        };
        assert_eq!(unit["outcome"], expected, "{scenario}: {unit}");
        assert_eq!(unit["acknowledged"], false);
        assert_eq!(
            unit["degraded_legs"],
            if scenario == "both_degraded" {
                2
            } else {
                i32::from(scenario == "degraded")
            }
        );
        assert_eq!(
            unit["observed_legs"],
            match scenario {
                "unknown" => 0,
                "absent" => 1,
                _ => 2,
            }
        );
        if matches!(expected, "succeeded" | "degraded") {
            acknowledge(&f, &c).await.unwrap();
            acknowledge(&f, &c).await.unwrap(); // idempotent, empty is still empty
            sqlx::query(
                "UPDATE memory_retrieval_receipts SET invalidated=true WHERE composition_id=$1",
            )
            .bind(c.event_id)
            .execute(&f.pool)
            .await
            .unwrap();
            assert!(acknowledge(&f, &c).await.is_err());
        } else {
            assert!(acknowledge(&f, &c).await.is_err());
        }
    }
    assert_eq!(
        health(&f).await["composed_events"],
        0,
        "deliberate events diluted automatic rates"
    );
}
