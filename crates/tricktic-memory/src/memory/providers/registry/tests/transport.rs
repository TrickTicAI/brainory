use super::*;
#[tokio::test]
async fn ssrf_dns_address_and_redirect_checks() {
    for url in [
        "http://example.com/",
        "https://user:password@example.com/",
        "https://example.com/?secret=hidden",
        "https://example.com/#fragment",
    ] {
        assert!(adapters::endpoint(url, Placement::Cloud).is_err());
    }
    let mut model = Model {
        provider: "fixture".into(),
        model: "fixture".into(),
        model_revision: "r1".into(),
        catalog_revision: "c1".into(),
        parameters: BTreeMap::new(),
        capability: Capability::Embedding,
        placement: Placement::Cloud,
        endpoint: "https://127.0.0.1/".into(),
        region: "fixture".into(),
        credential: None,
        space: None,
    };
    for endpoint in [
        "https://127.0.0.1/",
        "https://169.254.169.254/",
        "https://[::ffff:127.0.0.1]/",
        "https://10.0.0.1/",
    ] {
        model.endpoint = endpoint.into();
        assert!(adapters::client(&model).await.is_err());
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new().route(
        "/",
        axum::routing::get(|| async {
            axum::response::Redirect::temporary("http://169.254.169.254/")
        }),
    );
    let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    model.endpoint = format!("http://{addr}/");
    model.placement = Placement::SelfHosted;
    let client = adapters::client(&model).await.unwrap();
    assert_eq!(
        client.get(&model.endpoint).send().await.unwrap().status(),
        307
    );
    handle.abort();
}
#[test]
fn custody_requires_private_regular_key_file() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let dir = std::env::temp_dir().join(format!("provider-key-{}", Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("key");
    assert!(Custody::load(&path).is_err());
    std::fs::write(&path, [7; 32]).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(Custody::load(&path).is_ok());
    let link = dir.join("link");
    symlink(&path, &link).unwrap();
    assert!(Custody::load(&link).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Custody::load(&path).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}
