use super::*;
use axum::routing::post;
use std::sync::{Arc, Mutex};
use tokio::{sync::Notify, task::JoinHandle};

#[derive(Clone)]
pub(super) struct Backend(Arc<Mutex<Data>>, Arc<Notify>, Arc<Notify>);
pub(super) struct Data {
    pub fence: Fence,
    pub seen: Vec<Dispatch>,
    pub writes: usize,
    pub old: bool,
    pub delay: bool,
    pub complete: bool,
    pub failure: bool,
    pub failure_code: Option<&'static str>,
    pub receipts: std::collections::HashMap<String, (Value, Uuid)>,
}
impl Backend {
    pub fn change(&self, f: impl FnOnce(&mut Data)) {
        f(&mut self.0.lock().unwrap());
    }
    pub async fn started(&self) {
        self.1.notified().await;
    }
    pub fn release(&self) {
        self.2.notify_one();
    }
}
pub(super) struct Server {
    pub backend: Backend,
    pub url: String,
    task: JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
pub(super) async fn server() -> Server {
    let backend = Backend(
        Arc::new(Mutex::new(Data {
            fence: fence(),
            seen: vec![],
            writes: 0,
            old: false,
            delay: false,
            complete: true,
            failure: false,
            failure_code: None,
            receipts: Default::default(),
        })),
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
    );
    let app = Router::new()
        .route("/api/v1/memory/ade/negotiate", post(negotiate))
        .route("/api/v1/memory/ade/dispatch", post(dispatch))
        .with_state(backend.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Server { backend, url, task }
}
fn headers(h: &HeaderMap) {
    assert!(h.get("cookie").is_none());
    assert_eq!(
        h.get("authorization").unwrap(),
        "Bearer synthetic-scoped-authority-credential"
    );
    assert!(h.get("x-memory-binding").is_none());
}
async fn negotiate(State(b): State<Backend>, h: HeaderMap, Json(n): Json<Negotiation>) -> Response {
    headers(&h);
    let d = b.0.lock().unwrap();
    if d.old {
        return StatusCode::NOT_FOUND.into_response();
    }
    let caps = AuthorityCapabilities {
        business_context_version: None,
        contract_version: ADAPTER_VERSION.into(),
        controls_version: Some(CONTROLS_VERSION.into()),
        scope: n.scope,
        fence: d.fence.clone(),
        operations: catalog::registry().iter().map(|r| r.operation()).collect(),
        expires_at: time::OffsetDateTime::now_utc().unix_timestamp() + 30,
        atomic_idempotency: true,
        commit_fencing: true,
        scoped_resources: true,
        inventory_complete: true,
        required_components: vec![Uuid::nil()],
        coverage: vec![Coverage {
            component_id: Uuid::nil(),
            state: if d.complete {
                CoverageState::Verified
            } else {
                CoverageState::Pending
            },
            observed_policy_epochs: d.fence.policy_epochs.clone(),
            expires_at: time::OffsetDateTime::now_utc().unix_timestamp() + 30,
        }],
    };
    Json(caps).into_response()
}
async fn dispatch(
    State(b): State<Backend>,
    h: HeaderMap,
    Json(request): Json<Dispatch>,
) -> Response {
    headers(&h);
    let (reply, delay) = {
        let mut d = b.0.lock().unwrap();
        d.seen.push(request.clone());
        let mut reply = DispatchReply {
            contract_version: ADAPTER_VERSION.into(),
            request_id: request.request_id,
            scope: request.scope.clone(),
            fence: d.fence.clone(),
            status: 200,
            body: json!({"items":[{"id":"synthetic-item"}],"next_cursor":"opaque-cursor","as_of":"2026-01-01"}),
            retry_after_seconds: None,
            receipt_id: None,
            download: None,
        };
        if request.path.contains("/mcp") {
            reply.body = json!({"jsonrpc":"2.0","id":request.body.get("id"),"result":{"tools":[{"name":"recall"},{"name":"remember"},{"name":"memory.execute_promotion"}]}});
        }
        if request.path.ends_with("/tools") {
            reply.body = json!({"tools":[{"name":"recall"},{"name":"remember"},{"name":"memory.execute_promotion"}]});
        }
        if request.path.contains("/data/downloads/") {
            use base64::Engine;
            let second = request.stream_cursor.is_some();
            reply.body = Value::Null;
            reply.download = Some(DownloadChunk {
                data_base64: base64::engine::general_purpose::STANDARD.encode(if second {
                    b"part-two"
                } else {
                    b"part-one"
                }),
                next_cursor: if second { None } else { Some("second".into()) },
            });
        }
        if d.failure {
            reply.status = 429;
            reply.body =
                json!({"code":d.failure_code.unwrap_or("rate_limited"),"message":"synthetic-scoped-authority-credential"});
            reply.retry_after_seconds = Some(500);
        }
        if request.fence != d.fence {
            reply.status = 409;
            reply.body = json!({"code":"policy_changed"});
        } else if let Some(key) = &request.idempotency_key {
            let digest = json!({"scope":request.scope,"method":request.method,"path":request.path,"query":request.query,"body":request.body});
            if let Some((old, id)) = d.receipts.get(key) {
                if old != &digest {
                    reply.status = 409;
                    reply.body = json!({"code":"idempotency_conflict"});
                } else {
                    reply.receipt_id = Some(*id);
                }
            } else {
                d.writes += 1;
                d.receipts.insert(key.clone(), (digest, request.request_id));
                reply.receipt_id = Some(request.request_id);
            }
        }
        (reply, d.delay)
    };
    if delay {
        b.1.notify_one();
        b.2.notified().await;
    }
    Json(reply).into_response()
}
