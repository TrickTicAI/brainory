use super::*;
use memory_protocol::memory::{ActorKind, Mode};

struct Fixture {
    snapshot: TrustedSnapshot,
    available: bool,
}
impl sealed::Sealed for Fixture {}
impl TrustedInventorySource for Fixture {
    fn current(&self) -> Result<TrustedSnapshot, Unavailable> {
        if self.available {
            Ok(self.snapshot.clone())
        } else {
            Err(Unavailable)
        }
    }
}
fn fixture() -> Fixture {
    let scope = Scope {
        tenant_id: Uuid::from_u128(1),
        actor_id: Uuid::from_u128(2),
        installation_id: Uuid::from_u128(3),
        authority_id: Uuid::from_u128(4),
        authority_epoch: 1,
        binding_id: Uuid::from_u128(5),
        binding_revision: 1,
        repository_id: None,
        scope_type: "global_user".into(),
        upstream_owner_id: "synthetic-owner".into(),
        upstream_project_id: "synthetic-owner".into(),
        actor_kind: ActorKind::Owner,
        grant_revision: 1,
        capabilities: vec!["memory.inspect".into()],
        sensitivities: vec!["normal".into()],
        read_only: true,
    };
    let mut pin = Pin {
        scope,
        fence: Fence {
            policy_epochs: vec![1, 1, 1],
            permission_revision: 1,
            deletion_watermark: 0,
            mode: Mode::Off,
            paused: true,
        },
        inventory_revision: 1,
        configuration_revision: 1,
        membership_revision: 1,
        trust_root_id: Uuid::from_u128(6),
        trust_root_revision: 1,
        source_receipt_sha256: "a".repeat(64),
        inventory_sha256: String::new(),
    };
    let expected: Vec<_> = [
        Role::Api,
        Role::Worker,
        Role::Ade,
        Role::Hook,
        Role::Cli,
        Role::Mcp,
        Role::LocalCopy,
        Role::Provider,
        Role::DirectProducer,
    ]
    .into_iter()
    .enumerate()
    .map(|(index, role)| Component {
        id: Uuid::from_u128(100 + index as u128),
        role,
        principal_id: Uuid::from_u128(200 + index as u128),
        principal_revision: 1,
        security_generation: 1,
        installation_generation: 1,
        configuration_sha256: "b".repeat(64),
        implementation_sha256: "c".repeat(64),
        required_contracts: BTreeSet::from(["fixture.enforcement.v1".into()]),
    })
    .collect();
    pin.inventory_sha256 = seal(&pin, &expected).unwrap();
    let current_members = expected
        .iter()
        .cloned()
        .map(|component| Member {
            component,
            connected: true,
            revoked: false,
            connection_revision: 1,
        })
        .collect();
    let acknowledgements = expected
        .iter()
        .cloned()
        .map(|component| Acknowledgement {
            component,
            pin: pin.clone(),
            connection_revision: 1,
            observed_at: 100,
            expires_at: 160,
            enforced_contracts: BTreeSet::from(["fixture.enforcement.v1".into()]),
            enforcement_receipt_sha256: "d".repeat(64),
        })
        .collect();
    Fixture {
        available: true,
        snapshot: TrustedSnapshot {
            pin,
            checked_at: 100,
            expires_at: 160,
            source_revoked: false,
            expected,
            current_members,
            acknowledgements,
        },
    }
}

#[test]
fn exact_sealed_membership_checks_all_roles_without_claiming_inventory_or_activation() {
    let mut f = fixture();
    let expected = f.snapshot.pin.clone();
    let result = verify(&f, &expected, 110).unwrap();
    assert_eq!(result.verified_components, 9);
    assert!(result.expected_acknowledgements_current);
    assert!(!result.inventory_complete);
    assert!(!result.production_ready);
    f.snapshot.expected.reverse();
    f.snapshot.acknowledgements.reverse();
    assert!(verify(&f, &expected, 110).is_ok());
    // Source unavailability cannot reuse the previous successful proof.
    f.available = false;
    assert_eq!(verify(&f, &expected, 110).unwrap_err(), Unavailable);
}

#[test]
fn freshness_expires_at_sixty_seconds_and_rejects_future_or_extended_acknowledgements() {
    let mut f = fixture();
    let pin = f.snapshot.pin.clone();
    assert!(verify(&f, &pin, 159).is_ok());
    assert!(verify(&f, &pin, 160).is_err());
    f.snapshot.acknowledgements[0].observed_at = 111;
    assert!(verify(&f, &pin, 110).is_err());
    f.snapshot.acknowledgements[0].observed_at = 100;
    f.snapshot.acknowledgements[0].expires_at = 161;
    assert!(verify(&f, &pin, 110).is_err());
    f.snapshot.acknowledgements[0].expires_at = 115;
    assert_eq!(verify(&f, &pin, 110).unwrap().expires_at, 115);
    f.snapshot.checked_at = 111;
    assert!(verify(&f, &pin, 110).is_err());
}

#[test]
fn membership_disconnect_revocation_generation_and_receipt_changes_invalidate_proof() {
    let changes: [fn(&mut TrustedSnapshot); 8] = [
        |s| s.source_revoked = true,
        |s| s.current_members[0].connected = false,
        |s| s.current_members[0].revoked = true,
        |s| s.current_members[0].connection_revision += 1,
        |s| s.current_members[0].component.principal_revision += 1,
        |s| s.current_members[0].component.security_generation += 1,
        |s| s.current_members[0].component.installation_generation += 1,
        |s| s.acknowledgements[0].enforcement_receipt_sha256.clear(),
    ];
    for change in changes {
        let mut f = fixture();
        let pin = f.snapshot.pin.clone();
        change(&mut f.snapshot);
        assert!(verify(&f, &pin, 110).is_err());
    }
}

#[test]
fn new_sealed_authority_fence_config_or_membership_cannot_reuse_old_acks() {
    let changes: [fn(&mut Pin); 9] = [
        |p| p.scope.authority_epoch += 1,
        |p| p.scope.binding_revision += 1,
        |p| p.scope.grant_revision += 1,
        |p| p.fence.policy_epochs[0] += 1,
        |p| p.fence.deletion_watermark += 1,
        |p| p.configuration_revision += 1,
        |p| p.membership_revision += 1,
        |p| p.inventory_revision += 1,
        |p| p.trust_root_revision += 1,
    ];
    for change in changes {
        let mut f = fixture();
        let previous = f.snapshot.pin.clone();
        change(&mut f.snapshot.pin);
        f.snapshot.pin.inventory_sha256 = seal(&f.snapshot.pin, &f.snapshot.expected).unwrap();
        assert!(verify(&f, &previous, 110).is_err());
        assert!(verify(&f, &f.snapshot.pin, 110).is_err());
    }
}

#[test]
fn missing_extra_duplicate_and_substituted_components_never_form_complete_proof() {
    let changes: [fn(&mut TrustedSnapshot); 7] = [
        |s| {
            s.expected.clear();
        },
        |s| {
            s.acknowledgements.pop();
        },
        |s| s.acknowledgements.push(s.acknowledgements[0].clone()),
        |s| s.acknowledgements[1] = s.acknowledgements[0].clone(),
        |s| s.current_members[1] = s.current_members[0].clone(),
        |s| s.acknowledgements[0].component.principal_id = s.pin.scope.actor_id,
        |s| {
            s.acknowledgements[0].enforced_contracts.clear();
        },
    ];
    for change in changes {
        let mut f = fixture();
        let pin = f.snapshot.pin.clone();
        change(&mut f.snapshot);
        assert!(verify(&f, &pin, 110).is_err());
    }
    let mut f = fixture();
    let old = f.snapshot.pin.clone();
    f.snapshot.expected[0].configuration_sha256 = "e".repeat(64);
    assert!(verify(&f, &old, 110).is_err()); // Seal itself fails before acknowledgement checks.
}
