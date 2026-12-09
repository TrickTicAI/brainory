use super::*;
use memory_protocol::memory::{Dispatch, ADAPTER_VERSION};

#[tokio::test]
async fn write_rejections_reach_current_and_legacy_mcp_without_persisting_secrets() {
    let (f, agent, admission) = agents::agent_fixture().await;
    let retrieval = crate::memory::retrieval::Retrieval {
        store: f.store.clone(),
        provider: None,
    };
    for method in ["tools/call", "remember"] {
        let args = json!({"content":"password=synthetic-fixture","kind":"semantic","scope":{"type":"project","id":"fixture-project"},"admission_id":admission});
        let body = if method == "tools/call" {
            json!({"jsonrpc":"2.0","id":17,"method":method,"params":{"name":"remember","arguments":args}})
        } else {
            json!({"jsonrpc":"2.0","id":17,"method":method,"params":args})
        };
        let r = Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            scope: agent.clone(),
            fence: f.fence.clone(),
            method: "POST".into(),
            path: "/api/v1/memory/mcp".into(),
            query: None,
            body,
            idempotency_key: Some(format!("secret-{method}")),
            expected_revision: None,
            stream_cursor: None,
        };
        let reply = retrieval.dispatch_retrieval(r).await.unwrap().body;
        assert_eq!(reply["id"], 17);
        assert_eq!(reply["error"]["data"]["code"], "secret_prohibited");
        assert_eq!(reply["error"]["data"]["retryable"], false);
        assert!(reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("named references"));
        assert!(!reply.to_string().contains("synthetic-fixture"));
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM memory_write_candidates WHERE binding_id=$1")
                .bind(agent.binding_id)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(count, 0);
    }
}
