use super::*;
use serde_json::json;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Mutex,
};

struct Fake {
    caps: Mutex<AuthorityCapabilities>,
    seen: Mutex<Vec<Dispatch>>,
    checks: AtomicUsize,
    fail_before_dispatch: AtomicBool,
    revoke_after: AtomicBool,
    change_fence: AtomicBool,
    missing_receipt: AtomicBool,
    uncertain: AtomicBool,
    oversized: AtomicBool,
}
#[async_trait]
impl Boundary for Fake {
    async fn before(&self) -> Result<(), ()> {
        let count = self.checks.fetch_add(1, Ordering::SeqCst);
        if count > 0 && self.fail_before_dispatch.load(Ordering::SeqCst) {
            Err(())
        } else {
            Ok(())
        }
    }
    async fn after(&self) -> Result<(), ()> {
        if self.revoke_after.load(Ordering::SeqCst) {
            Err(())
        } else {
            Ok(())
        }
    }
    async fn negotiate(&self) -> Result<AuthorityCapabilities, ()> {
        Ok(self.caps.lock().unwrap().clone())
    }
    async fn dispatch(&self, r: &Dispatch) -> Result<DispatchReply, ()> {
        self.seen.lock().unwrap().push(r.clone());
        if self.uncertain.load(Ordering::SeqCst) {
            return Err(());
        }
        if self.change_fence.load(Ordering::SeqCst) {
            self.caps.lock().unwrap().fence.deletion_watermark += 1;
        }
        Ok(DispatchReply {
            contract_version: ADAPTER_VERSION.into(),
            request_id: r.request_id,
            scope: r.scope.clone(),
            fence: r.fence.clone(),
            status: 200,
            body: json!({"jsonrpc":"2.0","id":r.body["id"],"result":
                if r.body["params"]["name"] == "recall" {
                    json!({"structuredContent":{"recall":{"items":[{"content":if self.oversized.load(Ordering::SeqCst) { "x".repeat(65537) } else { "fixture".into() }}]}}})
                } else { json!({"status":"queued_for_review"}) }
            }),
            receipt_id: (!self.missing_receipt.load(Ordering::SeqCst)).then_some(r.request_id),
            retry_after_seconds: None,
            download: None,
        })
    }
}
fn fixture() -> (store::Binding, Fake, Value) {
    let context = Uuid::new_v4();
    let scope = Scope {
        tenant_id: Uuid::new_v4(),
        actor_id: Uuid::new_v4(),
        installation_id: Uuid::new_v4(),
        authority_id: Uuid::new_v4(),
        authority_epoch: 1,
        binding_id: Uuid::new_v4(),
        binding_revision: 1,
        repository_id: None,
        scope_type: "business_context".into(),
        upstream_owner_id: "fixture-owner".into(),
        upstream_project_id: context.to_string(),
        actor_kind: ActorKind::Owner,
        grant_revision: 1,
        capabilities: vec!["remember".into(), "recall".into()],
        sensitivities: vec!["normal".into()],
        read_only: false,
    };
    let caps = AuthorityCapabilities {
        business_context_version: Some(BUSINESS_CONTEXT_VERSION.into()),
        contract_version: ADAPTER_VERSION.into(),
        controls_version: Some(CONTROLS_VERSION.into()),
        scope: scope.clone(),
        fence: Fence {
            policy_epochs: vec![1],
            permission_revision: 1,
            deletion_watermark: 0,
            mode: Mode::Learn,
            paused: false,
        },
        operations: vec!["POST /api/v1/memory/mcp".into()],
        expires_at: time::OffsetDateTime::now_utc().unix_timestamp() + 30,
        atomic_idempotency: true,
        commit_fencing: true,
        scoped_resources: true,
        inventory_complete: true,
        required_components: vec![],
        coverage: vec![],
    };
    let b = store::Binding {
        scope,
        base_url: "http://127.0.0.1:1".into(),
        grant_id: Uuid::new_v4(),
        credential_id: Uuid::new_v4(),
        expires_at: time::OffsetDateTime::now_utc() + time::Duration::minutes(5),
    };
    let f = Fake {
        caps: Mutex::new(caps),
        seen: Mutex::new(vec![]),
        checks: AtomicUsize::new(0),
        fail_before_dispatch: AtomicBool::new(false),
        revoke_after: AtomicBool::new(false),
        change_fence: AtomicBool::new(false),
        missing_receipt: AtomicBool::new(false),
        uncertain: AtomicBool::new(false),
        oversized: AtomicBool::new(false),
    };
    let payload = json!({"jsonrpc":"2.0","id":"approved","method":"tools/call","params":{"name":"remember","arguments":{"content":"fixture","kind":"note","scope":{"type":"business_context","id":context},"sources":[{"type":"fixture","id":"fixture"}]}}});
    (b, f, payload)
}
async fn run(b: &store::Binding, f: &Fake, p: &Value) -> Result<Reply, ()> {
    execute(
        f,
        b,
        Call {
            tool: "remember",
            payload: p,
            source_revision: Some("7"),
            idempotency_key: "fixture-key",
            request_id: Uuid::new_v4(),
        },
    )
    .await
}
#[tokio::test]
async fn dispatch_preserves_payload_key_and_revision_with_two_admission_checks() {
    let (b, f, p) = fixture();
    let reply = run(&b, &f, &p).await.unwrap();
    assert!(reply.mutation && reply.receipt_id.is_some());
    assert_eq!(f.checks.load(Ordering::SeqCst), 2);
    let seen = f.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].body, p);
    assert_eq!(seen[0].idempotency_key.as_deref(), Some("fixture-key"));
    assert_eq!(seen[0].expected_revision.as_deref(), Some("7"));
    assert_eq!(seen[0].scope, b.scope);
}
#[tokio::test]
async fn business_support_missing_wrong_or_unadvertised_operation_never_dispatches() {
    for version in [None, Some("future-version")] {
        let (b, f, p) = fixture();
        f.caps.lock().unwrap().business_context_version = version.map(str::to_owned);
        assert!(run(&b, &f, &p).await.is_err());
        assert!(f.seen.lock().unwrap().is_empty());
    }
    let (b, f, p) = fixture();
    f.caps.lock().unwrap().operations.clear();
    assert!(run(&b, &f, &p).await.is_err());
    assert!(f.seen.lock().unwrap().is_empty());
}
#[tokio::test]
async fn wrong_scope_capability_or_live_revocation_never_dispatches() {
    let (b, f, mut p) = fixture();
    p["params"]["arguments"]["scope"]["id"] = json!(Uuid::new_v4());
    assert!(run(&b, &f, &p).await.is_err());
    assert!(f.seen.lock().unwrap().is_empty());
    let (mut b, f, p) = fixture();
    b.scope.capabilities = vec!["recall".into()];
    assert!(run(&b, &f, &p).await.is_err());
    assert!(f.seen.lock().unwrap().is_empty());
    let (b, f, p) = fixture();
    f.fail_before_dispatch.store(true, Ordering::SeqCst);
    assert!(run(&b, &f, &p).await.is_err());
    assert!(f.seen.lock().unwrap().is_empty());
}
#[tokio::test]
async fn post_response_fences_missing_receipts_and_transport_loss_remain_unknown() {
    for mode in 0..4 {
        let (b, f, p) = fixture();
        match mode {
            0 => f.revoke_after.store(true, Ordering::SeqCst),
            1 => f.change_fence.store(true, Ordering::SeqCst),
            2 => f.missing_receipt.store(true, Ordering::SeqCst),
            _ => f.uncertain.store(true, Ordering::SeqCst),
        }
        assert!(run(&b, &f, &p).await.is_err());
        assert_eq!(f.seen.lock().unwrap().len(), 1);
    }
}
#[test]
fn optional_business_negotiation_preserves_legacy_coding_roundtrip() {
    let (_, f, _) = fixture();
    let mut v = serde_json::to_value(f.caps.into_inner().unwrap()).unwrap();
    v.as_object_mut()
        .unwrap()
        .remove("business_context_version");
    let legacy: AuthorityCapabilities = serde_json::from_value(v.clone()).unwrap();
    assert!(legacy.business_context_version.is_none());
    assert_eq!(serde_json::to_value(legacy).unwrap(), v);
    v["business_context_version"] = json!(BUSINESS_CONTEXT_VERSION);
    let current: AuthorityCapabilities = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(serde_json::to_value(current).unwrap(), v);
}

#[tokio::test]
async fn recall_exposes_bounded_content_only_after_final_authority_check() {
    for oversized in [false, true] {
        let (b, f, _) = fixture();
        f.oversized.store(oversized, Ordering::SeqCst);
        let p = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"recall","arguments":{"query":"fixture"}}});
        let result = execute(
            &f,
            &b,
            Call {
                tool: "recall",
                payload: &p,
                source_revision: None,
                idempotency_key: "read",
                request_id: Uuid::new_v4(),
            },
        )
        .await;
        if oversized {
            assert!(result.is_err());
        } else {
            let result = result.unwrap();
            assert!(!result.mutation);
            assert_eq!(
                result.result.unwrap()["recall"]["items"][0]["content"],
                "fixture"
            );
            assert_eq!(f.checks.load(Ordering::SeqCst), 3);
            assert!(f.seen.lock().unwrap()[0].idempotency_key.is_none());
        }
    }
}
