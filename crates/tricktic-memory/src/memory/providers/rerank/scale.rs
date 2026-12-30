//! EX-310: `rerank-3-lite` on the scale every floor was calibrated for.
//!
//! The rule floor (0.30), the operating point (0.75) with the floors derived
//! from it, and the corrections channel were all measured on `rerank-3`. The
//! cheaper model orders the same documents well, but its numbers mean
//! something else, and by how much depends on what is asked. Each kind of
//! query therefore has its own monotone table. It is applied once, to the
//! ranking outcome; the usage row keeps the provider's own scores.
//!
//! The measurement and the switch: docs/ops/ranking-model.md.
use super::*;

/// What the ranking model is asked. Chosen by the caller that built the query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::memory) enum QueryKind {
    /// Owner rules against the raw task text.
    OwnerRules,
    /// The global or project lookup of a task start (`focus::task_question`).
    TaskStart,
    /// An agent's own question, and everything else.
    Asked,
}

/// Names the tables in every report. Once released, a changed number needs a new one.
pub const MAPPING: &str = "rerank-3-lite.to.rerank-3.v1";
/// `rerank-3-lite` ranks this many owner rules per task start.
pub const LITE_OWNER_RULES: usize = 36;
/// `rerank-3-lite` ranks this many candidates of a task start's global lookup.
pub const LITE_GLOBAL_CANDIDATES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Mapping {
    pub query: &'static str,
    points: &'static [(f64, f64)],
}

#[rustfmt::skip]
const OWNER_RULES: &[(f64, f64)] = &[
    (0.0, 0.0), (0.2, 0.174), (0.25, 0.218), (0.275, 0.239), (0.3, 0.278),
    (0.325, 0.295), (0.35, 0.313), (0.375, 0.332), (0.4, 0.353), (0.45, 0.396),
    (0.5, 0.439), (0.55, 0.486), (0.6, 0.541), (0.65, 0.598), (0.7, 0.656),
    (0.75, 0.713), (0.8, 0.77), (0.85, 0.828), (0.9, 0.885), (1.0, 1.0),
];
#[rustfmt::skip]
const TASK_START: &[(f64, f64)] = &[
    (0.0, 0.0), (0.2, 0.177), (0.25, 0.221), (0.275, 0.243), (0.3, 0.295),
    (0.325, 0.314), (0.35, 0.339), (0.375, 0.361), (0.4, 0.382), (0.45, 0.432),
    (0.5, 0.479), (0.55, 0.53), (0.6, 0.582), (0.65, 0.624), (0.7, 0.681),
    (0.75, 0.763), (0.8, 0.837), (0.85, 0.893), (0.9, 0.929), (1.0, 1.0),
];
/// The lowest raw score measured was 0.284; the points below extend the line.
#[rustfmt::skip]
const ASKED: &[(f64, f64)] = &[
    (0.0, 0.0), (0.2, 0.172), (0.25, 0.215), (0.275, 0.237), (0.3, 0.275),
    (0.325, 0.299), (0.35, 0.32), (0.375, 0.34), (0.4, 0.369), (0.45, 0.411),
    (0.5, 0.468), (0.55, 0.517), (0.6, 0.575), (0.65, 0.623), (0.7, 0.696),
    (0.75, 0.774), (0.8, 0.833), (0.85, 0.879), (0.9, 0.926), (1.0, 1.0),
];

impl QueryKind {
    pub(super) fn mapping(self) -> Mapping {
        let (query, points) = match self {
            Self::OwnerRules => ("owner_rules", OWNER_RULES),
            Self::TaskStart => ("task_start_lookup", TASK_START),
            Self::Asked => ("asked_recall", ASKED),
        };
        Mapping { query, points }
    }
    /// The most candidates any model gets in one call of this kind.
    pub(super) fn widest(self) -> usize {
        match self {
            Self::TaskStart => MAX_CANDIDATES,
            Self::OwnerRules | Self::Asked => DEFAULT_CANDIDATES,
        }
    }
    /// The candidates `m` gets in one call of this kind. Those after them stay
    /// unscored, as candidates after the window always were.
    pub(super) fn window(self, m: &Model, global: bool) -> usize {
        if self == Self::TaskStart && global && lite(m) {
            LITE_GLOBAL_CANDIDATES
        } else {
            self.widest()
        }
    }
}

impl Mapping {
    /// `raw` on the `rerank-3` scale: straight lines between the points.
    /// Order is kept, so a raw limit and a raw score that are both mapped
    /// compare as they did before.
    pub fn apply(&self, raw: f64) -> f64 {
        self.points
            .windows(2)
            .find(|w| raw <= w[1].0)
            .map_or(raw, |w| {
                let ((x0, y0), (x1, y1)) = (w[0], w[1]);
                if raw >= x1 {
                    y1
                } else {
                    y0 + (raw - x0) / (x1 - x0) * (y1 - y0)
                }
            })
    }
    pub fn report(&self) -> Value {
        json!({"version":MAPPING,"query":self.query})
    }
    #[cfg(test)]
    pub fn points(&self) -> &'static [(f64, f64)] {
        self.points
    }
}

/// The exact score contract the tables were measured on. Literal pins, as in
/// `operating_point`: a later revision needs its own measurement.
pub(super) fn lite(m: &Model) -> bool {
    m.provider == "openrouter-voyage-rerank"
        && m.model == "voyageai/rerank-3-lite"
        && m.model_revision == "rerank-3-lite.openrouter-contract.v1"
        && m.catalog_revision == "ade.rerank.2026-09-30.v1"
        && m.capability == Capability::Rerank
        && m.parameters.is_empty()
}

/// The table for a model's scores; `None` when they are used as they come.
pub(super) fn mapping(s: Surface, m: &Model, kind: QueryKind) -> Option<Mapping> {
    (s == Surface::Rerank && lite(m)).then(|| kind.mapping())
}

/// Whether one ordinary call can carry these documents with this query.
pub(in crate::memory) fn fits<'a>(
    query: &str,
    records: impl Iterator<Item = &'a domain::Record>,
) -> bool {
    let request = Request {
        query: query.into(),
        documents: records
            .map(|r| Document {
                id: r.id.clone(),
                text: source::text_for_query(query, r),
            })
            .collect(),
    };
    request.documents.len() <= DEFAULT_CANDIDATES
        && serde_json::to_vec(&request).is_ok_and(|v| v.len() <= MAX_REQUEST_BYTES)
}

impl Rerank {
    /// How many owner rules the project's ranking model gets at a task start;
    /// `None` when the release's ordinary number applies.
    pub(in crate::memory) async fn owner_rule_limit(&self, a: &mut Access) -> Option<usize> {
        let (_, model) = self
            .providers
            .rerank_selection(a, Surface::Rerank)
            .await
            .ok()?;
        lite(&model).then_some(LITE_OWNER_RULES)
    }
}
