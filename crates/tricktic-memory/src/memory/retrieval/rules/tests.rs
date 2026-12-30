use super::*;
use std::collections::HashMap;

fn theme(name: &str) -> Theme {
    Theme {
        name: name.into(),
        description: "d".into(),
    }
}

#[test]
fn task_themes_take_the_closest_and_never_every_task() {
    let themes = vec![
        ("UI design".to_string(), vec![1.0, 0.0, 0.0]),
        ("Git".to_string(), vec![0.6, 0.8, 0.0]),
        ("Deploy".to_string(), vec![0.0, 0.0, 1.0]),
        (EVERY.to_string(), vec![1.0, 0.0, 0.0]),
    ];
    assert_eq!(
        task_themes(&[1.0, 0.1, 0.0], &themes),
        vec!["UI design", "Git"]
    );
}

#[test]
fn choose_orders_by_score_and_drops_rules_below_the_floor() {
    let scores = vec![
        ("a".to_string(), 0.1),
        ("b".to_string(), 0.6),
        ("c".to_string(), 0.4),
    ];
    let out = choose(&scores, 0.3, MAX_BYTES, 0, |id| Some(format!("- {id}")));
    assert_eq!(
        out.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        vec!["b", "c"]
    );
    // A task no rule applies to gets nothing.
    assert!(choose(&scores, 0.7, MAX_BYTES, 0, |id| Some(format!("- {id}"))).is_empty());
}

#[test]
fn choose_respects_item_and_byte_limits_and_the_owner_allowance() {
    let scores: Vec<_> = (0..40)
        .map(|i| (format!("r{i:02}"), 1.0 - i as f64 / 100.0))
        .collect();
    let out = choose(&scores, 0.0, MAX_BYTES, 0, |id| {
        Some(format!("- {id} {}", "x".repeat(100)))
    });
    assert_eq!(out.len(), MAX_RULES);
    let big = choose(&scores, 0.0, MAX_BYTES, 60, |id| {
        Some(format!("- {id} {}", "x".repeat(1500)))
    });
    let bytes: usize = 60 + big.iter().map(|(_, l)| l.len() + 1).sum::<usize>();
    assert!(bytes <= MAX_BYTES && big.len() == 5);
    // EX-203: twelve rules shown whole (about 600 characters) fit the allowance.
    let reserved = header(Some(&memory_protocol::Uuid::nil().to_string())).len() + 1;
    let whole = choose(&scores, 0.0, MAX_BYTES, reserved, |id| {
        Some(format!("- {id} {} (mem_39c4ff)", "x".repeat(600)))
    });
    assert_eq!(whole.len(), MAX_RULES);
    let small = choose(&scores, 0.0, 1000, 60, |id| {
        Some(format!("- {id} {}", "x".repeat(400)))
    });
    assert_eq!(small.len(), 2);
}

#[test]
fn lines_show_the_whole_rule_with_a_short_handle() {
    assert_eq!(
        render_line(
            "m1",
            "Title ",
            "Short  summary.",
            "Short summary. Why: it broke twice."
        ),
        "- Title: Short summary. Why: it broke twice. (m1)"
    );
    let long: String = (0..60)
        .map(|n| format!("Rule part {n} matters here. "))
        .collect();
    let line = render_line("mem_0f320fe8-26ea-4ee2-94e6-41592339c4ff", "T", "", &long);
    let body = line
        .strip_prefix("- T: ")
        .unwrap()
        .strip_suffix(" (mem_39c4ff)")
        .unwrap();
    assert!(body.ends_with("here.") && body.chars().count() <= 600 && body.chars().count() > 300);
}

#[test]
fn the_header_carries_the_recall_id_for_marks() {
    assert_eq!(header(None), HEADER);
    assert!(header(Some("r-1")).contains("recall_id=r-1"));
}

#[test]
fn the_hint_names_other_themes_when_it_fits() {
    let other = vec!["Git".to_string(), "Deploy".to_string()];
    assert!(hint(&other, 1000).unwrap().contains("Git; Deploy"));
    assert!(hint(&other, 70).unwrap().contains("\"?\""));
    assert!(hint(&other, 10).is_none());
    assert!(hint(&[], 1000).is_none());
}

#[test]
fn a_vocabulary_has_every_task_unique_names_and_bounds() {
    let ok = vec![theme(EVERY), theme("Git")];
    assert!(valid_vocabulary(&ok));
    assert!(!valid_vocabulary(&[theme("Git")]));
    assert!(!valid_vocabulary(&[
        theme(EVERY),
        theme("Git"),
        theme("Git")
    ]));
    assert!(!valid_vocabulary(&[theme(EVERY), theme(" Git")]));
    let long = Theme {
        name: "Git".into(),
        description: "x".repeat(MAX_THEME_DESCRIPTION + 1),
    };
    assert!(!valid_vocabulary(&[theme(EVERY), long]));
    let many: Vec<_> = std::iter::once(theme(EVERY))
        .chain((0..MAX_THEMES).map(|i| theme(&format!("t{i}"))))
        .collect();
    assert!(!valid_vocabulary(&many));
}

#[test]
fn a_section_needs_review_when_a_merged_rule_changes() {
    let a = memory_protocol::Uuid::new_v4();
    let b = memory_protocol::Uuid::new_v4();
    let c = memory_protocol::Uuid::new_v4();
    let members = vec![
        Member {
            lineage_id: a,
            revision: 1,
        },
        Member {
            lineage_id: b,
            revision: 2,
        },
        Member {
            lineage_id: c,
            revision: 1,
        },
    ];
    let current = HashMap::from([(a, 1), (b, 3)]);
    let reasons = review_reasons(&members, &current, false);
    assert_eq!(reasons.len(), 2);
    assert_eq!(reasons[0]["reason"], "member_changed");
    assert_eq!(reasons[1]["reason"], "member_removed");
    let unchanged = HashMap::from([(a, 1), (b, 2), (c, 1)]);
    assert!(review_reasons(&members, &unchanged, false).is_empty());
    assert_eq!(
        review_reasons(&members, &unchanged, true)[0]["reason"],
        "member_erased"
    );
}

#[test]
fn a_smaller_window_goes_out_in_the_fewest_equal_calls() {
    let rules: Vec<usize> = (0..36).collect();
    let sizes = |n: usize, most: usize| {
        let batches = deliver::even_batches(&rules[..n], |batch| batch.len() <= most);
        assert_eq!(batches.concat(), rules[..n], "every rule once, in order");
        batches.iter().map(|b| b.len()).collect::<Vec<_>>()
    };
    assert_eq!(sizes(36, CHUNK), [18, 18]);
    assert_eq!(sizes(25, CHUNK), [13, 12]);
    assert_eq!(sizes(24, CHUNK), [24]);
    assert_eq!(sizes(1, CHUNK), [1]);
    assert!(sizes(0, CHUNK).is_empty());
    // Long rules: more calls, never more than a task start may make.
    assert_eq!(sizes(36, 12), [12, 12, 12]);
    assert_eq!(sizes(36, 9), [9, 9, 9, 9]);
}

#[test]
fn rules_too_long_for_equal_calls_never_cost_the_closest_ones_their_score() {
    // The bytes of each rule, closest first, and what one call carries.
    let sizes = |rules: &[usize]| {
        let batches = deliver::even_batches(rules, |batch| {
            batch.len() <= CHUNK && batch.iter().sum::<usize>() <= 100
        });
        let sent = batches.concat();
        assert_eq!(sent, rules[..sent.len()], "the closest rules, in order");
        batches.iter().map(|b| b.len()).collect::<Vec<_>>()
    };
    // Four calls of nine would put 180 into the first one.
    let mut rules = vec![20; 9];
    rules.extend([1; 27]);
    assert_eq!(sizes(&rules), [5, 24, 7]);
    // More than four calls carry: the farthest rules stay out.
    assert_eq!(sizes(&[20; 36]), [5, 5, 5, 5]);
    // One that never fits goes alone, so the others keep their score.
    let mut rules = vec![1; 36];
    rules[1] = 101;
    assert_eq!(sizes(&rules), [1, 1, 24, 10]);
}
