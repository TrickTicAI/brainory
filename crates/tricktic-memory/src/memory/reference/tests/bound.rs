//! EX-67: the reference worker a service composition binds from the host's
//! checkout configuration.
use super::*;
use crate::memory::reference::checkouts::{Bound, Checkouts, CONTRACT};
use crate::memory::runtime_authority::RuntimeAuthority;
use memory_protocol::memory::{Dispatch, ADAPTER_VERSION};

fn config(root: &Path, binding: Uuid, checkout: &Path) -> Value {
    json!({
        "contract": CONTRACT,
        "allowed_root": root,
        "checkouts": [{"binding_id": binding, "root": checkout, "repository": "synthetic/repo",
                       "main_ref": "refs/heads/main", "board_ref": "refs/heads/board"}],
    })
}

#[test]
fn checkout_configuration_is_bounded_and_private() {
    let root = Path::new("/srv/checkouts");
    let binding = Uuid::new_v4();
    let good = config(root, binding, &root.join("repo"));
    assert!(Checkouts::parse(good.to_string().as_bytes()).is_ok());
    let mut bad = vec![];
    let mut v = good.clone();
    v["contract"] = json!("other");
    bad.push(v);
    let mut v = good.clone();
    v["allowed_root"] = json!("relative");
    bad.push(v);
    let mut v = good.clone();
    v["checkouts"][0]["root"] = json!("/elsewhere/repo");
    bad.push(v);
    let mut v = good.clone();
    v["checkouts"][0]["main_ref"] = json!("refs/../main");
    bad.push(v);
    let mut v = good.clone();
    v["checkouts"][0]["token"] = json!("secret");
    bad.push(v);
    let mut v = good.clone();
    let twice = v["checkouts"][0].clone();
    v["checkouts"].as_array_mut().unwrap().push(twice);
    bad.push(v);
    for v in bad {
        assert!(Checkouts::parse(v.to_string().as_bytes()).is_err(), "{v}");
    }
    // An unconfigured binding has no identity, so nothing is offered for it.
    let checkouts = Checkouts::parse(good.to_string().as_bytes()).unwrap();
    assert!(checkouts
        .identity_for(Uuid::new_v4(), Some(Uuid::new_v4()))
        .is_none());
    assert!(
        checkouts.identity_for(binding, None).is_none(),
        "a binding without a repository"
    );
    assert!(checkouts
        .identity_for(binding, Some(Uuid::new_v4()))
        .is_some());
}

#[tokio::test]
async fn a_configured_checkout_registers_and_refreshes_through_the_bound_worker() {
    if skip() {
        return;
    }
    let f = fixture().await;
    // Start from a binding whose checkout is configured but never registered.
    sqlx::query("DELETE FROM memory_reference_sources WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let checkouts = Checkouts::parse(
        config(
            f.root.path(),
            f.scope.binding_id,
            &f.root.path().join("repo"),
        )
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    let bound = Bound::compose(
        RuntimeAuthority::owned_fixture(f.pool.clone()),
        std::sync::Arc::new(checkouts),
    )
    .unwrap();
    let request = |method: &str, path: &str, revision: Option<&str>| Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        method: method.into(),
        path: path.into(),
        query: None,
        body: if method == "GET" {
            Value::Null
        } else {
            json!({})
        },
        idempotency_key: Some(Uuid::new_v4().to_string()),
        expected_revision: revision.map(str::to_owned),
        stream_cursor: None,
    };
    let status = f
        .refs
        .dispatch_bound(
            request("GET", "/api/v1/memory/references/status", None),
            &bound,
        )
        .await
        .unwrap()
        .body;
    assert_eq!(status["source_revision"], 0);
    assert_eq!(status["refresh_available"], true);
    assert!(!status
        .to_string()
        .contains(&f.root.path().to_string_lossy().to_string()));

    let queued = f
        .refs
        .dispatch_bound(
            request("POST", "/api/v1/memory/references/refresh", Some("\"0\"")),
            &bound,
        )
        .await
        .unwrap();
    assert_eq!(queued.status, 202);
    // The worker process runs the same job kind over the same checkout.
    f.finish(queued.receipt_id.unwrap()).await;
    let status = f
        .refs
        .dispatch_bound(
            request("GET", "/api/v1/memory/references/status", None),
            &bound,
        )
        .await
        .unwrap()
        .body;
    assert!(status["snapshot_id"].is_string(), "{status}");
    assert_eq!(status["indexed_commits"], status["observed_commits"]);
    assert_eq!(status["refresh_available"], true);
    // Registered now: revision 0 is stale and the current revision refreshes.
    assert!(matches!(
        f.refs
            .dispatch_bound(
                request("POST", "/api/v1/memory/references/refresh", Some("0")),
                &bound,
            )
            .await,
        Err(Error::Conflict)
    ));
    let revision = status["source_revision"].as_i64().unwrap().to_string();
    let again = f
        .refs
        .dispatch_bound(
            request("POST", "/api/v1/memory/references/refresh", Some(&revision)),
            &bound,
        )
        .await
        .unwrap();
    assert_eq!(again.status, 202);
}
