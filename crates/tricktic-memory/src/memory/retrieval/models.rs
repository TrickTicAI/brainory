//! Search and Ranking models this release was calibrated for (EX-09,
//! EX-32). Recall cutoffs depend on the model: cosine and rerank scores sit
//! on different scales, so a model without its own calibration returns worse
//! results and cannot be selected. Adding a model here means running the
//! recall evaluation (docs/ops/ex-05-model-activation.md) and shipping its
//! cutoffs in the same release.
use super::rank::{SpaceCalibration, VOYAGE_4_LARGE_SPACE_CALIBRATION};
use memory_protocol::memory::providers::{Model, Surface};

pub struct Calibrated {
    pub surface: Surface,
    pub provider: &'static str,
    pub model: &'static str,
    pub revision: &'static str,
    /// `ModelSpace::model` of the read space the cutoffs were measured on.
    pub space_model: &'static str,
    pub calibration: SpaceCalibration,
    /// Where the provider lists this model (`catalog` source, id): its name,
    /// and its price when the list has one. The release ships no price, and
    /// a model runs without one (ADR 0005).
    pub listed_as: Option<(&'static str, &'static str)>,
}
pub const SHIPPED: &[Calibrated] = &[
    Calibrated {
        surface: Surface::Embedding,
        provider: "openrouter-voyage",
        model: "voyageai/voyage-4-large",
        revision: "voyage-4-large.openrouter-contract.v1",
        space_model: "openrouter-voyage:voyageai/voyage-4-large",
        calibration: VOYAGE_4_LARGE_SPACE_CALIBRATION,
        listed_as: Some(("openrouter", "voyageai/voyage-4-large")),
    },
    // Measured together with the Search model above. OpenRouter lists no
    // rerank price; each reply reports what the call cost.
    Calibrated {
        surface: Surface::Rerank,
        provider: "openrouter-voyage-rerank",
        model: "voyageai/rerank-3",
        revision: "rerank-3.openrouter-contract.v1",
        space_model: "openrouter-voyage:voyageai/voyage-4-large",
        calibration: VOYAGE_4_LARGE_SPACE_CALIBRATION,
        listed_as: None,
    },
    // EX-310: the cheaper model. Its scores reach every cutoff on the scale
    // of the model above (providers/rerank/scale.rs, docs/ops/ranking-model.md).
    Calibrated {
        surface: Surface::Rerank,
        provider: "openrouter-voyage-rerank",
        model: "voyageai/rerank-3-lite",
        revision: "rerank-3-lite.openrouter-contract.v1",
        space_model: "openrouter-voyage:voyageai/voyage-4-large",
        calibration: VOYAGE_4_LARGE_SPACE_CALIBRATION,
        listed_as: None,
    },
];
/// The first entry of a provider is the one a new install is set up with.
pub fn shipped(surface: Surface, provider: &str) -> Option<&'static Calibrated> {
    SHIPPED
        .iter()
        .find(|c| c.surface == surface && c.provider == provider)
}
pub fn calibrated(surface: Surface, m: &Model) -> Option<&'static Calibrated> {
    SHIPPED.iter().find(|c| {
        c.surface == surface
            && c.provider == m.provider
            && c.model == m.model
            && c.revision == m.model_revision
    })
}
/// Cutoffs for a read space; `None` when the release has none for it.
pub fn space(space_model: &str) -> Option<SpaceCalibration> {
    SHIPPED
        .iter()
        .find(|c| c.surface == Surface::Embedding && c.space_model == space_model)
        .map(|c| c.calibration)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::providers::{embeddings, rerank};
    use memory_protocol::memory::providers::{Capability, Placement};
    #[test]
    fn shipped_entries_name_the_installed_adapters_and_carry_cutoffs_and_no_price() {
        let search = shipped(Surface::Embedding, embeddings::OPENROUTER_VOYAGE).unwrap();
        assert_eq!(search.model, embeddings::OPENROUTER_VOYAGE_MODEL);
        assert_eq!(
            search.revision,
            embeddings::revision(embeddings::OPENROUTER_VOYAGE).unwrap()
        );
        assert_eq!(
            search.space_model,
            format!("{}:{}", search.provider, search.model)
        );
        let ranking = shipped(Surface::Rerank, rerank::OPENROUTER_PROVIDER).unwrap();
        assert_eq!(ranking.model, rerank::OPENROUTER_MODEL);
        assert_eq!(ranking.revision, rerank::OPENROUTER_REVISION);
        // EX-310: the cheaper model is a second choice, never the first.
        let mut m = Model {
            provider: rerank::OPENROUTER_PROVIDER.into(),
            model: rerank::OPENROUTER_LITE_MODEL.into(),
            model_revision: rerank::OPENROUTER_LITE_REVISION.into(),
            catalog_revision: rerank::CATALOG.into(),
            parameters: Default::default(),
            capability: Capability::Rerank,
            placement: Placement::Cloud,
            endpoint: rerank::OPENROUTER_ENDPOINT.into(),
            region: rerank::REGION.into(),
            credential: None,
            space: None,
        };
        assert!(calibrated(Surface::Rerank, &m).is_some());
        assert!(calibrated(Surface::Embedding, &m).is_none());
        m.model_revision = rerank::OPENROUTER_REVISION.into();
        assert!(calibrated(Surface::Rerank, &m).is_none());
        for c in SHIPPED {
            assert!(c.calibration.threshold > 0.0 && c.calibration.noise_floor > 0.0);
            assert_eq!(space(c.space_model), Some(search.calibration));
        }
        // Other adapters in the code base were never calibrated.
        assert!(shipped(Surface::Embedding, embeddings::VOYAGE).is_none());
        assert!(shipped(Surface::Embedding, embeddings::OPENROUTER).is_none());
        assert!(shipped(Surface::Rerank, "voyage-rerank").is_none());
        assert!(space("voyage:voyage-4").is_none());
    }
}
