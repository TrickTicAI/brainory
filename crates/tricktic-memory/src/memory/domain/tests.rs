use super::*;
pub(crate) fn record() -> Record {
    Record {
        id: format!("mem_{}", Uuid::new_v4()),
        lineage_id: Uuid::new_v4(),
        revision: 1,
        lineage_parents: vec![],
        originating_candidate_id: Some("candidate-1".into()),
        predecessor_id: None,
        scope_type: "project".into(),
        scope_id: "fixture-project".into(),
        kind: "semantic".into(),
        entity_id: None,
        entity_label: None,
        attribute_key: None,
        title: "Fixture title".into(),
        content: "Synthetic durable fact".into(),
        summary: "Synthetic summary".into(),
        confidence: "confirmed".into(),
        sensitivity: "internal".into(),
        trust_tier: "owner".into(),
        source_authority: "owner".into(),
        instruction_risk: "none".into(),
        review_status: "approved".into(),
        verified_at: Some("2026-01-01T00:00:00Z".into()),
        read_only: true,
        pinned: true,
        status: "active".into(),
        deleted_at: None,
        valid_from: "2026-01-01T00:00:00Z".into(),
        valid_until: None,
        expires_at: None,
        recorded_from: "2026-01-01T00:00:00Z".into(),
        created_at: "2026-01-01T00:00:00Z".into(),
        created_by_actor_type: "user".into(),
        created_by_actor_id: Some("source-owner".into()),
        tags: serde_json::json!(["fixture"]),
        metadata: serde_json::json!({"retired_label":"implicit.v1"}),
        applicability: Applicability::Project {
            repository_id: Uuid::new_v4(),
        },
        applicability_revision: 1,
        provenance_completeness: Completeness::Legacy,
        policy_epochs: vec![1, 1, 1],
        aliases: vec![ExternalAlias {
            origin_system: "metrix".into(),
            object_type: "item".into(),
            object_id: "source-item-1".into(),
            unavailable_reason: Some("source_not_connected".into()),
        }],
        extensions: BTreeMap::from([("usefulness_score".into(), serde_json::json!(0.7))]),
    }
}
#[test]
fn source_policy_values_and_protection_are_preserved() {
    let mut r = record();
    r.validate().unwrap();
    assert!(r.requires_owner());
    r.read_only = false;
    r.pinned = false;
    r.trust_tier = "derived_trusted".into();
    r.source_authority = "agent".into();
    assert!(!r.requires_owner());
    for value in ["owner", "trusted_system", "agent", "external", "unknown"] {
        r.source_authority = value.into();
        r.validate().unwrap();
    }
    r.sensitivity = "secret_prohibited".into();
    assert!(r.validate().is_err());
    assert_eq!(
        serde_json::from_value::<Record>(serde_json::to_value(record()).unwrap())
            .unwrap()
            .metadata["retired_label"],
        "implicit.v1"
    );
}
#[test]
fn workspaces_use_exact_observations_never_branch_names() {
    let mut r = record();
    let observation = Observation {
        id: Uuid::new_v4(),
        repository_id: Uuid::new_v4(),
        workspace_id: Uuid::new_v4(),
        host_id: Uuid::new_v4(),
        commit_oid: Some("a".repeat(40)),
        branch_ref: Some("refs/heads/topic".into()),
        dirty: false,
        source_sequence: 1,
    };
    r.applicability = Applicability::Workspace {
        observation: observation.clone(),
    };
    r.provenance_completeness = Completeness::Verified;
    r.validate().unwrap();
    let selected = policy::Selection {
        business_context_id: None,
        workspace_id: Some(observation.workspace_id),
        observation_id: Some(observation.id),
        include_historical_workspaces: false,
    };
    assert!(policy::applicable(&r, &selected));
    let mut other = selected.clone();
    other.workspace_id = Some(Uuid::new_v4());
    assert!(!policy::applicable(&r, &other));
    other = selected.clone();
    other.observation_id = Some(Uuid::new_v4());
    assert!(!policy::applicable(&r, &other));
    for branch in [None, Some("refs/heads/renamed".into())] {
        let mut obs = observation.clone();
        obs.branch_ref = branch;
        r.applicability = Applicability::Workspace { observation: obs };
        assert!(policy::applicable(&r, &selected));
    }
    r.applicability = Applicability::Quarantine;
    assert!(!policy::applicable(&r, &selected));
}
#[test]
fn recall_time_bounds_and_legacy_scope_are_conservative() {
    let mut r = record();
    let now = timestamp("2026-02-01T00:00:00Z").unwrap();
    assert!(policy::recallable(&r, &Default::default(), now));
    r.valid_until = Some(formatted_for_test(now));
    assert!(!policy::recallable(&r, &Default::default(), now));
    r.valid_until = None;
    r.instruction_risk = "high".into();
    r.verified_at = None;
    assert!(!policy::recallable(&r, &Default::default(), now));
}
fn formatted_for_test(t: time::OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

#[test]
fn extracted_secret_backstop_keeps_the_exact_provenance_digest_exception() {
    let mut r = record();
    for text in [
        "token=synthetic-fixture",
        "authorization: bearer synthetic-fixture",
        "postgres://fixture:synthetic@localhost/fixture",
    ] {
        r.content = text.into();
        assert!(validate_owner_edit(&r).is_err());
    }
    r.content = "Synthetic fact".into();
    let digest = "0123456789abcdef".repeat(4);
    r.metadata = serde_json::json!({"document_ingest":{"source_sha256":digest,"excerpt_sha256":digest,"document_fingerprint":format!("sha256:{digest}")}});
    validate_owner_edit(&r).unwrap();
    r.metadata = serde_json::json!({"nested":{"source_sha256":digest}});
    assert!(validate_owner_edit(&r).is_err());
    r.metadata = serde_json::json!({"document_ingest":{"excerpt":"token=synthetic-fixture"}});
    assert!(validate_owner_edit(&r).is_err());
}

#[test]
fn library_paths_are_not_mistaken_for_encoded_keys() {
    let mut r = record();
    for text in [
        "Query production read-only with LD_LIBRARY_PATH=/opt/postgresql-16/usr/lib/x86_64-linux-gnu psql",
        "LD_LIBRARY_PATH=/home/user/.local/pg/lib/x86_64-linux-gnu:/usr/lib/x86_64-linux-gnu",
        "Set PKG_CONFIG_PATH=~/Build/Fixture-2026/lib/x86_64-linux-gnu/pkgconfig first",
    ] {
        r.content = text.into();
        validate_owner_edit(&r).unwrap();
    }
    // A secret still stands out as an env value or a path segment.
    let key = "Xq7Lm2Pz9Rt4Vb8Nc1Kd6Hf3Jg5Ws0Ye7Ua2Ti9Ok";
    for text in [
        format!("FIXTURE_KEY={key}"),
        format!("{key}=="),
        format!("/srv/fixture/{key}/data"),
        format!("CACHE=/srv/{key}/x"),
    ] {
        r.content = text;
        assert!(validate_owner_edit(&r).is_err());
    }
}

#[test]
fn secret_detection_shared_corpus() {
    let cases: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/tests/fixtures/memory-secret-detection.json"
    )))
    .unwrap();
    for case in cases.as_array().unwrap() {
        let text = case["text"].as_str().unwrap();
        let expected = case["secret"].as_bool().unwrap();
        assert_eq!(
            raw_secret_signal(text).is_some(),
            expected,
            "case {}",
            case["name"]
        );
        let mut r = record();
        r.content = text.into();
        let result = validate_owner_edit(&r);
        assert_eq!(result.is_err(), expected, "case {}", case["name"]);
        if let Err(error) = result {
            assert!(matches!(
                crate::memory::store::items::Error::from(error),
                crate::memory::store::items::Error::SecretProhibited
            ));
        }
    }
}

/// EX-228: a captured handoff is checked field by field, as capture admitted
/// it. Serialized, a line ending in "token:" reads as an assignment of the
/// next line (`\n` is two characters there); that refused whole session parts.
#[test]
fn a_serialized_handoff_is_screened_field_by_field() {
    let handoff = serde_json::json!({"summary":"Earlier user: rotate the deploy token:\nUse the vault entry from now on.","phase":"final"});
    let text = serde_json::to_string(&handoff).unwrap();
    assert!(raw_secret_signal(handoff["summary"].as_str().unwrap()).is_none());
    assert!(raw_secret_signal(&text).is_some(), "the old false positive");
    assert_eq!(
        handoff_secret_signal(&embedded_handoff(&text).unwrap()),
        None
    );
    // A secret in any field, or a credential field with a value, is still found.
    for bad in [
        serde_json::json!({"summary":"Earlier user: use token: abcd1234efgh5678 here"}),
        serde_json::json!({"summary":"ok","files":["ghp_abcdefghijklmnop1234"]}),
        serde_json::json!({"summary":"ok","api_key":"abcd1234efgh5678"}),
    ] {
        let text = serde_json::to_string(&bad).unwrap();
        assert!(
            handoff_secret_signal(&embedded_handoff(&text).unwrap()).is_some(),
            "{bad}"
        );
    }
    assert!(embedded_handoff("token: abcd1234efgh5678").is_none());
}
