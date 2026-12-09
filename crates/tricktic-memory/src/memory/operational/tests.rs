use super::*;
#[test]
fn operational_definitions_reject_traversal_and_unbounded_steps() {
    let mut p = Pointer {
        host_id: Uuid::new_v4(),
        repository_id: Uuid::new_v4(),
        workspace_id: Uuid::new_v4(),
        observation_id: Uuid::new_v4(),
        targets: vec![Target {
            path: "docs/guide.md".into(),
            expected_type: "file".into(),
        }],
    };
    assert!(p.validate().is_ok());
    for bad in [
        "../secret",
        "/etc/passwd",
        "docs/../secret",
        "docs//file",
        "docs/./file",
        "C:\\file",
    ] {
        p.targets[0].path = bad.into();
        assert!(p.validate().is_err());
    }
    let mut procedure = Procedure {
        reference_kind: "workflow".into(),
        reference_id: "res_fixture".into(),
        reference_revision: "1".into(),
        steps: vec!["Inspect the service status".into()],
        success_criteria: vec!["Service responds".into()],
    };
    assert!(procedure.validate().is_ok());
    procedure.success_criteria.clear();
    assert!(procedure.validate().is_err());
}
