//! Owner-enabled, content-free serving evidence. Never changes selection.
use super::*;
use sha2::{Digest, Sha256};

mod candidates;
mod collection;
#[cfg(test)]
pub(super) use candidates::TEST_CANDIDATES;
pub(super) use candidates::{enabled as candidates_enabled, Trace as CandidateTrace};
pub(super) use collection::{deliberate_eligible, eligible, enabled, retain};
#[cfg(test)]
pub(super) use collection::{Budget, Window, BENCHMARK_SLOTS, TEST_WINDOW};

/// Reuse the exact authorized CTEs, including empty candidate sets. The
/// authorized SQL population precedes hydration/operational filtering; it is
/// explicitly not a complete semantically relevant corpus denominator.
pub(super) fn candidate_sql(sql: &str) -> String {
    let (ctes, rows) = sql
        .split_once("\nSELECT e.payload")
        .expect("candidate query shape");
    format!("{ctes}, candidate_rows AS (SELECT e.payload{rows}) \
        SELECT r.*, d.causal_counts FROM candidate_rows r RIGHT JOIN (SELECT \
        jsonb_build_object('authorized',true,'eligible_sql',(SELECT count(*) FROM prepared),\
        'indexed_sql',CASE WHEN $13::jsonb IS NULL THEN NULL ELSE (SELECT count(*) FROM prepared e \
        WHERE EXISTS(SELECT 1 FROM memory_retrieval_vectors v WHERE v.tenant_id=$1 \
        AND v.item_id=e.id AND v.item_revision=e.revision AND v.model_space=$13)) END,\
        'lexical_sql',(SELECT count(*) FROM lexical),'vector_sql',(SELECT count(*) FROM semantic WHERE score IS NOT NULL),\
        'exact_sql',(SELECT count(*) FROM exact),'union_sql',(SELECT count(*) FROM chosen)) \
        AS causal_counts) d ON true ORDER BY r.payload->>'id'")
}

pub(super) type Label = (f32, bool, Value);

pub(super) fn fit_evidence(rows: &[Label], cutoffs: Option<(f32, f32)>, space: &Value) -> Value {
    let mut lineage = rows.iter().map(|r| r.2.clone()).collect::<Vec<_>>();
    // SQL's LIMIT order remains unchanged. Canonicalize the admitted row set
    // only for identity, never for fitting or tie selection.
    lineage.sort_by_key(Value::to_string);
    let positive = rows.iter().filter(|r| r.1).count();
    let explicit = rows
        .iter()
        .filter(|r| r.2["source"] == "explicit.v1")
        .count();
    let rubric_known = rows
        .iter()
        .filter(|r| r.2["source"] == "judged.v1" && r.2["model"]["rubric_sha256"].is_string())
        .count();
    let threshold = |n: f32| if n.is_finite() { json!(n) } else { Value::Null };
    json!({"fit_id":format!("{:x}",Sha256::digest(json!([space,lineage,cutoffs.map(|c| [threshold(c.0),threshold(c.1)])]).to_string())),
        "score_space":space,"labels":rows.len(),"positive":positive,"negative":rows.len()-positive,
        "explicit":explicit,"judged":rows.len()-explicit,"rubric_known":rubric_known,
        "rubric_unknown":rows.len()-explicit-rubric_known,
        "state":if cutoffs.is_none(){"cold"}else{"calibrated"},
        "project_cutoff":cutoffs.map(|c|threshold(c.0)),"foreign_cutoff":cutoffs.map(|c|threshold(c.1)),
        "project_no_safe_cutoff":cutoffs.is_some_and(|c|!c.0.is_finite()),
        "foreign_no_safe_cutoff":cutoffs.is_some_and(|c|!c.1.is_finite()),
        "lineage_sha256":format!("{:x}",Sha256::digest(json!(lineage).to_string())),
        "selection":"delivered_eligible_explicit_then_judged_30d_limit10000/v1"})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mem110_fit_lineage_is_bounded_and_no_safe_cutoff_is_explicit() {
        let rows = (0..100).map(|i| (0.9, i < 20, json!({"vote":i,
            "source":"judged.v1","model":{"credential":"private-reference","rubric_sha256":"fixture-rubric"}}))).collect::<Vec<_>>();
        let a = fit_evidence(
            &rows,
            Some((f32::INFINITY, f32::INFINITY)),
            &json!({"model":"fixture"}),
        );
        assert_eq!(a["positive"], 20);
        assert_eq!(a["negative"], 80);
        assert_eq!(a["rubric_known"], 100);
        assert_eq!(a["project_no_safe_cutoff"], true);
        assert!(a["project_cutoff"].is_null());
        assert!(!a.to_string().contains("private-reference"));
        assert!(!a.to_string().contains("fixture-rubric"));
        let mut changed = rows.clone();
        changed[0].2["model"]["rubric_sha256"] = json!("next-rubric");
        let b = fit_evidence(
            &changed,
            Some((f32::INFINITY, f32::INFINITY)),
            &json!({"model":"fixture"}),
        );
        assert_ne!(a["fit_id"], b["fit_id"]);
        let cold = fit_evidence(&rows[..10], None, &json!({"model":"fixture"}));
        assert_eq!(cold["state"], "cold");
        assert_eq!(cold["project_no_safe_cutoff"], false);
        assert!(a.to_string().len() < 2048);
    }
}
