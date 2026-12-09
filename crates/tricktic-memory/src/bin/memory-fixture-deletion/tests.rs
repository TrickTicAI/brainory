use super::*;
use memory_protocol::memory::{ActorKind, Mode};

fn fixture() -> (Principal, Ledger) {
    let tenant = Uuid::new_v4();
    let binding = Uuid::new_v4();
    let p = Principal {
        scope: Scope {
            tenant_id: tenant,
            actor_id: Uuid::new_v4(),
            installation_id: Uuid::new_v4(),
            authority_id: Uuid::new_v4(),
            authority_epoch: 1,
            binding_id: binding,
            binding_revision: 1,
            repository_id: None,
            scope_type: "global_user".into(),
            upstream_owner_id: "user_migrate_fixture".into(),
            upstream_project_id: "user_migrate_fixture".into(),
            actor_kind: ActorKind::Owner,
            grant_revision: 1,
            capabilities: vec!["memory.erase".into()],
            sensitivities: vec!["normal".into()],
            read_only: false,
        },
        fence: Fence {
            policy_epochs: vec![1],
            permission_revision: 1,
            deletion_watermark: 0,
            mode: Mode::Off,
            paused: true,
        },
    };
    let ledger = Ledger {
        contract: "tricktic.memory.fixture-deletion.v1".into(),
        tenant,
        binding,
        job: Uuid::new_v4(),
        sequence: 1,
        lineage: Uuid::new_v4(),
        item: "mem_migrate_episode".into(),
    };
    (p, ledger)
}

#[test]
fn independent_head_is_required_and_cannot_be_inferred_from_receipt() {
    let (p, ledger) = fixture();
    let bytes = serde_json::to_vec(&ledger).unwrap();
    let hash = hex::encode(Sha256::digest(&bytes));
    assert!(validate_receipt(&ledger, &p, &bytes, &hash, Some(1)).is_ok());
    for head in [None, Some(0), Some(2)] {
        assert!(validate_receipt(&ledger, &p, &bytes, &hash, head).is_err());
    }
    let mut modified = bytes.clone();
    modified.push(b' ');
    assert!(validate_receipt(&ledger, &p, &modified, &hash, Some(1)).is_err());
    assert!(validate_receipt(&ledger, &p, &bytes, "", Some(1)).is_err());
}

#[test]
fn valid_hash_does_not_authorize_another_scope_or_invented_deletion_identity() {
    let (mut p, ledger) = fixture();
    let bytes = serde_json::to_vec(&ledger).unwrap();
    let hash = hex::encode(Sha256::digest(&bytes));
    p.scope.binding_id = Uuid::new_v4();
    assert!(validate_receipt(&ledger, &p, &bytes, &hash, Some(1)).is_err());
    p.scope.binding_id = ledger.binding;
    p.scope.tenant_id = Uuid::new_v4();
    assert!(validate_receipt(&ledger, &p, &bytes, &hash, Some(1)).is_err());
    for field in ["job", "lineage", "contract", "item", "sequence"] {
        let (p, ledger) = fixture();
        let mut value = serde_json::to_value(&ledger).unwrap();
        value[field] = match field {
            "job" | "lineage" => serde_json::json!(Uuid::nil()),
            "sequence" => serde_json::json!(2),
            _ => serde_json::json!("unrelated"),
        };
        let bytes = serde_json::to_vec(&value).unwrap();
        let hash = hex::encode(Sha256::digest(&bytes));
        let changed = serde_json::from_value(value).unwrap();
        assert!(validate_receipt(&changed, &p, &bytes, &hash, Some(1)).is_err());
    }
}
