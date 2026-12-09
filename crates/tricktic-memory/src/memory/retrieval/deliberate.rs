//! Reranking changes presentation, never deliberate admission or budget membership.
use serde_json::{json, Value};
use std::collections::HashMap;

pub(super) fn order(items: &mut [Value], scores: &HashMap<String, f32>) {
    let score = |item: &Value| item["id"].as_str().and_then(|id| scores.get(id));
    items.sort_by(|a, b| match (score(a), score(b)) {
        (Some(a), Some(b)) => b.total_cmp(a),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        // Stable sort retains baseline order for unscored rows and tied scores.
        (None, None) => std::cmp::Ordering::Equal,
    });
    for (i, item) in items.iter_mut().enumerate() {
        item["rank"] = json!(i + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scored_rows_precede_unscored_identifiers_without_mixing_scales() {
        let mut items = vec![
            json!({"id":"unscored-exact", "relevance_score":1.0}),
            json!({"id":"lower", "relevance_score":0.9}),
            json!({"id":"unscored-other", "relevance_score":0.8}),
            json!({"id":"higher", "relevance_score":0.2}),
        ];
        let scores = HashMap::from([("lower".into(), 0.01), ("higher".into(), 0.02)]);
        order(&mut items, &scores);
        assert_eq!(
            items.iter().map(|i| i["id"].clone()).collect::<Vec<_>>(),
            ["higher", "lower", "unscored-exact", "unscored-other"]
        );
        assert_eq!(items[3]["rank"], 4);
    }

    #[test]
    fn tied_scores_and_outages_preserve_baseline_order() {
        let mut items = vec![json!({"id":"b"}), json!({"id":"a"})];
        for scores in [
            HashMap::new(),
            HashMap::from([("a".into(), 0.1), ("b".into(), 0.1)]),
        ] {
            order(&mut items, &scores);
            assert_eq!(items[0]["id"], "b");
            assert_eq!(items[1]["id"], "a");
        }
    }
}
