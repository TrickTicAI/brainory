use super::*;
use memory_protocol::memory::{ActorKind, Mode};
use std::os::unix::fs::{symlink, PermissionsExt};

fn fixture() -> (Principal, Receipt) {
    let p = Principal {
        scope: Scope {
            tenant_id: Uuid::new_v4(),
            actor_id: Uuid::new_v4(),
            installation_id: Uuid::new_v4(),
            authority_id: Uuid::new_v4(),
            authority_epoch: 1,
            binding_id: Uuid::new_v4(),
            binding_revision: 1,
            repository_id: None,
            scope_type: "global_user".into(),
            upstream_owner_id: "user_migrate_fixture".into(),
            upstream_project_id: "user_migrate_fixture".into(),
            actor_kind: ActorKind::Owner,
            grant_revision: 1,
            capabilities: vec!["recall".into()],
            sensitivities: vec!["normal".into()],
            read_only: false,
        },
        fence: Fence {
            policy_epochs: vec![1, 1, 1],
            permission_revision: 1,
            deletion_watermark: 0,
            mode: Mode::Off,
            paused: true,
        },
    };
    let mut r = flow::fresh(&p);
    r.source = Uuid::new_v4();
    r.client = Uuid::new_v4();
    r.agent_grant = Uuid::new_v4();
    r.agent_actor = Uuid::new_v4();
    r.owner_grants = vec![Uuid::new_v4(), Uuid::new_v4()];
    r.handoff = Uuid::new_v4();
    r.command = Uuid::new_v4();
    r.job = Uuid::new_v4();
    r.admission = Uuid::new_v4();
    r.pending_admission = Uuid::new_v4();
    r.end = 20;
    r.cursor = 40;
    (p, r)
}

#[test]
fn independent_receipt_digest_and_logical_identity_are_required() {
    let (p, r) = fixture();
    assert!(evidence::identity(&p, &r).is_ok());
    let bytes = serde_json::to_vec(&r).unwrap();
    let digest = guard::hash(&bytes);
    assert!(guard::digest(&bytes, &digest).is_ok());
    let mut changed = bytes.clone();
    changed.push(b' ');
    assert!(guard::digest(&changed, &digest).is_err());
    assert!(guard::digest(&bytes, "").is_err());
    let mut other = p.clone();
    other.scope.binding_id = Uuid::new_v4();
    assert!(evidence::identity(&other, &r).is_err());
    for (start, end, cursor) in [(i64::MIN, i64::MAX, 0), (0, i64::MAX, 0), (-1, 19, 39)] {
        let mut altered = r.clone();
        altered.start = start;
        altered.end = end;
        altered.cursor = cursor;
        assert!(evidence::identity(&p, &altered).is_err());
    }
}

#[test]
fn receipts_require_private_regular_files_and_never_replace_existing_files() {
    let dir = Temp::new();
    let path = dir.path().join("receipt");
    guard::write(&path, b"synthetic").unwrap();
    assert_eq!(guard::private(&path).unwrap(), b"synthetic");
    assert!(guard::write(&path, b"replacement").is_err());
    let link = dir.path().join("link");
    symlink(&path, &link).unwrap();
    assert!(guard::private(&link).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(guard::private(&path).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::hard_link(&path, dir.path().join("hardlink")).unwrap();
    assert!(guard::private(&path).is_err());
    assert!(guard::write(&dir.path().join("large"), &vec![0; 65537]).is_err());
}

#[test]
fn allowed_tables_do_not_allow_rewriting_acknowledged_or_unrelated_rows() {
    let (_, old) = fixture();
    let mut new = old.clone();
    new.agent_actor = Uuid::new_v4();
    new.agent_grant = Uuid::new_v4();
    new.generation = Uuid::new_v4();
    new.start = 60;
    new.end = 80;
    new.cursor = 100;
    let source = json!({"id":old.source,"actor_id":old.agent_actor,"generation":old.generation,
        "cursor":old.cursor,"fence":null,"last_seen":"earlier","observation":{"preserved":true}});
    let mut moved = source.clone();
    moved["actor_id"] = json!(new.agent_actor);
    moved["generation"] = json!(new.generation);
    moved["cursor"] = json!(new.cursor);
    moved["last_seen"] = json!("later");
    assert!(rows::existing_allowed(
        "memory_capture_sources",
        &source,
        &moved,
        &old,
        &new
    ));
    moved["observation"]["preserved"] = json!(false);
    assert!(!rows::existing_allowed(
        "memory_capture_sources",
        &source,
        &moved,
        &old,
        &new
    ));
    for table in [
        "memory_capture_handoffs",
        "memory_capture_requests",
        "memory_jobs",
        "memory_facade_grants",
    ] {
        assert!(!rows::existing_allowed(
            table,
            &json!({"id":old.handoff,"payload":"acknowledged"}),
            &json!({"id":old.handoff,"payload":null}),
            &old,
            &new
        ));
    }
    assert!(!rows::same_except(
        &json!({"cursor":1,"private":"original"}),
        &json!({"cursor":2,"private":"changed"}),
        &["cursor"]
    ));
}

#[test]
fn queued_or_completed_learning_is_never_accepted_as_cancelled_evidence() {
    let (_, r) = fixture();
    let cancelled = json!({"id":r.job,"binding_id":r.capture_binding,"actor_id":r.agent_actor,
        "state":"cancelled","reason":"policy","attempts":0,"checkpoint":0,
        "dispatched":false,"payload":null,"reference":null,"request_mac":null});
    assert!(rows::new_allowed("memory_jobs", &cancelled, &r));
    for state in ["queued", "running", "completed", "failed"] {
        let mut changed = cancelled.clone();
        changed["state"] = json!(state);
        assert!(!rows::new_allowed("memory_jobs", &changed, &r));
    }
    let mut changed = cancelled;
    changed["dispatched"] = json!(true);
    assert!(!rows::new_allowed("memory_jobs", &changed, &r));
}

#[test]
fn seed_cannot_delete_or_rewrite_existing_revoked_grants() {
    let (before, after, binding) = seed_census();
    assert!(rows::seed_existing(&before, &after, binding).is_ok());
    let mut removed = after.clone();
    removed.get_mut("memory_facade_grants").unwrap().clear();
    assert!(rows::seed_existing(&before, &removed, binding).is_err());
    for (field, replacement) in [
        ("revoked_at", Value::Null),
        ("revision", json!(3)),
        ("capabilities", json!(["memory.erase"])),
    ] {
        let mut changed = after.clone();
        changed
            .get_mut("memory_facade_grants")
            .unwrap()
            .get_mut("grant")
            .unwrap()[field] = replacement;
        assert!(rows::seed_existing(&before, &changed, binding).is_err());
    }
}

#[test]
fn seed_state_requires_exact_epoch_pair_and_preserves_all_other_fields() {
    let (before, after, binding) = seed_census();
    for (field, replacement) in [
        ("snapshot_revision", json!(10)),
        ("permission_revision", json!(4)),
        ("deletion_watermark", json!(0)),
        ("idempotency_secret", json!(Uuid::new_v4())),
        ("restore_ready", json!(true)),
        ("policy_epochs", json!([4, 1, 1])),
        ("policy_epochs", json!([5, 2, 1])),
    ] {
        let mut changed = after.clone();
        changed
            .get_mut("memory_item_store_state")
            .unwrap()
            .get_mut("state")
            .unwrap()[field] = replacement;
        assert!(rows::seed_existing(&before, &changed, binding).is_err());
    }
    assert!(rows::seed_existing(&before, &before, binding).is_err());
    assert!(rows::seed_existing(&before, &after, Uuid::new_v4()).is_err());
}

fn seed_census() -> (rows::Census, rows::Census, Uuid) {
    let binding = Uuid::new_v4();
    let mut before: rows::Census = evidence::CHANGED_TABLES
        .iter()
        .map(|t| (t.to_string(), BTreeMap::new()))
        .collect();
    before.get_mut("memory_facade_grants").unwrap().insert(
        "grant".into(),
        json!({"id":Uuid::new_v4(),"revoked_at":"closed","revision":2,"capabilities":["recall"]}),
    );
    before.get_mut("memory_item_store_state").unwrap().insert(
        "state".into(),
        json!({"binding_id":binding,"policy_epochs":[3,1,1],"snapshot_revision":9,
            "permission_revision":3,"deletion_watermark":2,"idempotency_secret":Uuid::new_v4(),
            "restore_ready":false,"paused":true,"mode":"off","fixture_only":true}),
    );
    let mut after = before.clone();
    after
        .get_mut("memory_item_store_state")
        .unwrap()
        .get_mut("state")
        .unwrap()["policy_epochs"] = json!([5, 1, 1]);
    (before, after, binding)
}

struct Temp(std::path::PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("memory-capture-test-{}", Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
