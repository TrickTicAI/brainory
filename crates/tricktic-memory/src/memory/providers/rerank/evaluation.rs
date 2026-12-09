//! Recompute operating points on frozen paired observations. No score-space defaults.
use super::*;
impl Rerank {
    pub(super) async fn calibrate(&self, a: &mut Access, r: CalibrationRequest) -> Result<Value> {
        if !hash(&r.fixture_sha256)
            || r.fixture_revision.is_empty()
            || r.fixture_revision.len() > 128
            || r.observations.len() > 50
        {
            return Err(Error::Invalid);
        }
        let (_, model) = self.providers.rerank_selection(a, Surface::Rerank).await?;
        if model != r.model {
            return Err(Error::Conflict);
        }
        let mut ids = std::collections::BTreeSet::new();
        if r.observations
            .iter()
            .any(|s| s.case_id.is_empty() || s.case_id.len() > 128 || !ids.insert(&s.case_id))
        {
            return Err(Error::Invalid);
        }
        let metrics = calibrate(
            &r.observations
                .iter()
                .map(|s| (s.expected, s.score, s.latency_ms))
                .collect::<Vec<_>>(),
        )?;
        let id = Uuid::new_v4();
        // Retain model-bound aggregates and the frozen corpus hash, not query,
        // candidate, case names or score recordings as another content cache.
        let evidence = json!({"fixture_sha256":r.fixture_sha256,"fixture_revision":r.fixture_revision,"pairs":r.observations.len(),
            "metrics":metrics,"evidence_source":"owner_supplied_offline_observations","claim":"This frozen fixture only; live quality remains unqualified."});
        sqlx::query("INSERT INTO memory_rerank_calibrations(id,binding_id,model,evidence) VALUES($1,$2,$3,$4)")
            .bind(id).bind(a.scope.binding_id).bind(serde_json::to_value(model)?).bind(&evidence).execute(&mut *a.tx).await?;
        Ok(json!({"id":id,"revision":1,"evidence":evidence}))
    }
}
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct Metrics {
    pub threshold: f64,
    pub precision: f64,
    pub recall: f64,
    pub f1: f64,
    pub false_injections: usize,
    pub abstentions: usize,
    pub p50_ms: u64,
    pub p95_ms: u64,
}
pub fn calibrate(scores: &[(bool, f64, u64)]) -> Result<Metrics> {
    if scores.len() < 4
        || scores.len() > 5000
        || scores.iter().filter(|s| s.0).count() < 2
        || scores.iter().filter(|s| !s.0).count() < 2
        || scores
            .iter()
            .any(|s| !s.1.is_finite() || !(0.0..=1.0).contains(&s.1) || s.2 > 30000)
    {
        return Err(Error::Invalid);
    }
    let mut thresholds = scores.iter().map(|s| s.1).collect::<Vec<_>>();
    thresholds.sort_by(f64::total_cmp);
    thresholds.dedup();
    let mut best = None;
    for t in thresholds {
        let tp = scores.iter().filter(|s| s.0 && s.1 >= t).count();
        let fp = scores.iter().filter(|s| !s.0 && s.1 >= t).count();
        if tp == 0 || fp != 0 {
            continue;
        }
        let recall = tp as f64 / scores.iter().filter(|s| s.0).count() as f64;
        let mut latency = scores.iter().map(|s| s.2).collect::<Vec<_>>();
        latency.sort();
        let metric = Metrics {
            threshold: t,
            precision: 1.0,
            recall,
            f1: 2.0 * recall / (1.0 + recall),
            false_injections: fp,
            abstentions: scores.iter().filter(|s| s.1 < t).count(),
            p50_ms: latency[(latency.len() * 50).div_ceil(100) - 1],
            p95_ms: latency[(latency.len() * 95).div_ceil(100) - 1],
        };
        if best.as_ref().is_none_or(|b: &Metrics| metric.f1 > b.f1) {
            best = Some(metric);
        }
    }
    best.ok_or(Error::Invalid)
}
pub(super) fn compare(r: &EvaluationRequest) -> Result<Value> {
    if !hash(&r.fixture_sha256)
        || r.fixture_revision.is_empty()
        || r.fixture_revision.len() > 128
        || r.observations.len() > 50
    {
        return Err(Error::Invalid);
    }
    let mut ids = std::collections::BTreeSet::new();
    if r.observations
        .iter()
        .any(|s| s.case_id.is_empty() || s.case_id.len() > 128 || !ids.insert(&s.case_id))
    {
        return Err(Error::Invalid);
    }
    let incumbent = calibrate(
        &r.observations
            .iter()
            .map(|s| (s.expected, s.incumbent, s.incumbent_ms))
            .collect::<Vec<_>>(),
    )?;
    let challenger = calibrate(
        &r.observations
            .iter()
            .map(|s| (s.expected, s.challenger, s.challenger_ms))
            .collect::<Vec<_>>(),
    )?;
    let promotable = challenger.f1 > incumbent.f1
        && challenger.p95_ms <= incumbent.p95_ms
        && challenger.p95_ms <= 750;
    Ok(
        json!({"fixture_sha256":r.fixture_sha256,"fixture_revision":r.fixture_revision,"incumbent_model":r.incumbent,
        "incumbent":incumbent,"challenger":challenger,"promotable":promotable,"pairs":r.observations.len(),
        "evidence_source":"owner_supplied_offline_observations","quality_claim":"Only this frozen fixture was evaluated. No live gain is inferred.",
        "message":if promotable{"The recorded challenger improves fixture F1 without false injections or p95 regression."}else{"Keep the incumbent: the challenger has not met the quality and latency gate."}}),
    )
}
