use super::policy::*;
#[test]
fn feedback_policy_abstains_and_calibrates_only_independent_contrast() {
    assert_eq!(memory_query_cluster("the"), None);
    assert_eq!(memory_query_cluster("[REDACTED:secret]"), None);
    assert_eq!(
        memory_query_cluster("The rollout of EXR-17"),
        memory_query_cluster("rollout EXR 17")
    );
    assert!(!valid_signal("positive", -0.5));
    assert!(!valid_signal("unknown", 1.0));
    assert!(!valid_signal("negative", f64::NAN));
    assert_eq!(memory_judged_relevance_score(1.0, -1.0), 0.65);
    assert!(memory_hook_margin_allows(0.9, 0.86, 0.05));
    assert!(!memory_hook_margin_allows(0.9, 0.8, 0.05));
    assert_eq!(
        calibrate(&vec![(0.35, 1.0); 150])["status"],
        "insufficient_contrast"
    );
    let mut pairs = vec![(0.35, 1.0); 60];
    pairs.extend(vec![(0.25, -1.0); 40]);
    let result = calibrate(&pairs);
    assert_eq!(result["status"], "calibrated");
    assert_eq!(result["threshold"], 0.35);
    assert_eq!(result["f1"], 1.0);
    assert_eq!(result["automatic_activation"], false);
}
