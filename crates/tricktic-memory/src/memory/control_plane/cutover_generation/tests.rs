use super::*;
use crate::memory::control_plane::cutover_roster;
use memory_protocol::{
    memory::{Fence, Mode},
    Uuid,
};
use std::collections::BTreeMap;
fn candidate() -> Manifest {
    let binding = Uuid::new_v4();
    Manifest {
        contract: VERSION.into(),
        root_id: Uuid::new_v4(),
        revision: 1,
        publication_id: Uuid::new_v4(),
        previous: None,
        restore_generation: Uuid::new_v4(),
        imports: BTreeMap::from([(
            binding,
            ImportPin {
                identity: cutover_roster::Identity {
                    installation_id: Uuid::new_v4(),
                    authority_id: Uuid::new_v4(),
                    authority_epoch: 1,
                    tenant_id: Uuid::new_v4(),
                    binding_id: binding,
                    binding_revision: 1,
                    origin: "https://memory.example".into(),
                },
                roster: cutover_roster::Head {
                    root_id: Uuid::new_v4(),
                    revision: 1,
                    manifest_sha256: "a".repeat(64),
                    publication_id: Uuid::new_v4(),
                },
                admission_fence: Fence {
                    policy_epochs: vec![1],
                    permission_revision: 1,
                    deletion_watermark: 0,
                    mode: Mode::Off,
                    paused: true,
                },
                target_snapshot_revision: 1,
                source_head: "b".repeat(40),
                snapshot_id: Uuid::new_v4(),
                inventory_sha256: "c".repeat(64),
                source_snapshot_sha256: None,
                archive_manifest_sha256: "d".repeat(64),
                native_plan_sha256: BTreeMap::from([("fixture-shape-only".into(), "e".repeat(64))]),
                native_families_verified: 1,
                preserved_tombstones: 2,
            },
        )]),
        missing: types::missing(),
    }
}
#[test]
fn incomplete_inputs_can_never_form_an_activation_permit() {
    let mut value = candidate();
    assert!(value.canonical().is_ok());
    assert!(matches!(
        activation_unavailable(&value),
        Err(Error::MissingEvidence)
    ));
    value.missing.clear();
    assert!(value.canonical().is_err());
}
#[test]
fn caller_activation_flag_or_open_import_state_is_rejected() {
    let value = candidate();
    let mut json = serde_json::to_value(&value).unwrap();
    json["production_ready"] = true.into();
    assert!(Manifest::decode(&serde_json::to_vec(&json).unwrap()).is_err());
    let mut value = value;
    value
        .imports
        .values_mut()
        .next()
        .unwrap()
        .admission_fence
        .mode = Mode::Learn;
    assert!(value.canonical().is_err());
}
#[test]
fn different_generation_or_identity_changes_exact_content_address() {
    let value = candidate();
    let original = value.head().unwrap();
    let mut changed = value.clone();
    changed.restore_generation = Uuid::new_v4();
    assert_ne!(original, changed.head().unwrap());
    changed = value;
    changed
        .imports
        .values_mut()
        .next()
        .unwrap()
        .identity
        .authority_epoch += 1;
    assert_ne!(original, changed.head().unwrap());
}

#[path = "tests/custody.rs"]
mod custody;
