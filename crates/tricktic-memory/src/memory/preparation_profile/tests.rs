use super::*;
use crate::memory::clients::tests::bootstrap::setup;
use serde_json::json;
use std::{fs, os::unix::fs::PermissionsExt};

#[tokio::test]
async fn protected_profile_loads_exact_root_but_never_opens_ordinary_admission() {
    let f = setup(true).await;
    let path = f.directory.join("closed-profile.json");
    let binding = json!({
        "roster_root": f.directory,
        "identity": f.manifest.identity,
        "head": f.manifest.head().unwrap(),
        "api_component_id": f.manifest.components[0].id,
        "service_component_id": f.manifest.components[2].id,
        "implementation_sha256": "a".repeat(64),
        "configuration_sha256": "b".repeat(64),
    });
    let profile = json!({"contract": VERSION, "bindings": [binding.clone()]});
    fs::write(&path, serde_json::to_vec(&profile).unwrap()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let context = load(f.pool.clone(), &path, uid).unwrap();
    context
        .store()
        .prepare_service_metadata(&f.scope, &f.fence, f.service)
        .await
        .unwrap()
        .commit()
        .await
        .unwrap();
    assert!(context
        .store()
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .is_err());

    let mut wrong = profile.clone();
    wrong["bindings"][0]["head"]["revision"] = json!(2);
    fs::write(&path, serde_json::to_vec(&wrong).unwrap()).unwrap();
    assert!(load(f.pool.clone(), &path, uid).is_err());
    let duplicate = json!({"contract": VERSION, "bindings": [binding.clone(), binding]});
    fs::write(&path, serde_json::to_vec(&duplicate).unwrap()).unwrap();
    assert!(load(f.pool.clone(), &path, uid).is_err());
    fs::write(&path, serde_json::to_vec(&profile).unwrap()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(load(f.pool.clone(), &path, uid).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let link = f.directory.join("profile-link.json");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(load(f.pool.clone(), &link, uid).is_err());
    // A profile containing attempted activation/credential configuration is
    // rejected rather than accepting unknown fields and continuing silently.
    let mut unknown = profile;
    unknown["activate"] = json!(true);
    fs::write(&path, serde_json::to_vec(&unknown).unwrap()).unwrap();
    assert!(load(f.pool.clone(), &path, uid).is_err());
}
