//! The four model roles the owner chooses (EX-31). Each role maps onto the
//! engine's model surfaces and generation modes; one role uses one model.
use super::{generation::Mode, Capability, Surface};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Search,
    Ranking,
    Writer,
    Judge,
}
impl Role {
    pub const ALL: [Self; 4] = [Self::Search, Self::Ranking, Self::Writer, Self::Judge];
    pub fn key(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Ranking => "ranking",
            Self::Writer => "writer",
            Self::Judge => "judge",
        }
    }
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.key() == key)
    }
    pub fn title(self) -> &'static str {
        match self {
            Self::Search => "Search model",
            Self::Ranking => "Ranking model",
            Self::Writer => "Writer",
            Self::Judge => "Judge",
        }
    }
    pub fn summary(self) -> &'static str {
        match self {
            Self::Search => "Finds memories by meaning.",
            Self::Ranking => "Orders what was found.",
            Self::Writer => "Turns session notes into memories.",
            Self::Judge => "Decides what is kept and grades whether memory helped.",
        }
    }
    /// The engine surfaces this role's model is assigned to.
    pub fn surfaces(self) -> &'static [Surface] {
        match self {
            Self::Search => &[Surface::Embedding],
            Self::Ranking => &[Surface::Rerank],
            Self::Writer => &[Surface::Distill],
            Self::Judge => &[
                Surface::DistillQualityJudge,
                Surface::UsefulnessJudge,
                Surface::PromotionAuditJudge,
            ],
        }
    }
    /// The generation modes the role's model must support (none for Search
    /// and Ranking, which are not structured generation).
    pub fn modes(self) -> Vec<Mode> {
        Mode::ALL
            .into_iter()
            .filter(|m| self.surfaces().contains(&m.surface()))
            .collect()
    }
    pub fn capability(self) -> Capability {
        match self {
            Self::Search => Capability::Embedding,
            Self::Ranking => Capability::Rerank,
            Self::Writer | Self::Judge => Capability::StructuredGeneration,
        }
    }
    /// The role a surface belongs to. Query expansion and the optional
    /// trained reranker are not offered as roles.
    pub fn of(surface: Surface) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|r| r.surfaces().contains(&surface))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_roles_map_onto_the_engine_as_documented() {
        assert_eq!(Role::Search.surfaces(), [Surface::Embedding]);
        assert_eq!(Role::Ranking.surfaces(), [Surface::Rerank]);
        assert!(Role::Search.modes().is_empty() && Role::Ranking.modes().is_empty());
        assert_eq!(
            Role::Writer.modes(),
            [Mode::Distill, Mode::Reflection, Mode::Entities]
        );
        assert_eq!(
            Role::Judge.modes(),
            [
                Mode::Usefulness,
                Mode::Quality,
                Mode::ReflectionQuality,
                Mode::Correction,
                Mode::PromotionAudit
            ]
        );
        // Every generation mode belongs to exactly one role.
        for mode in Mode::ALL {
            let owners = Role::ALL
                .into_iter()
                .filter(|r| r.modes().contains(&mode))
                .count();
            assert_eq!(owners, 1, "{mode:?}");
        }
        // Every surface belongs to at most one role; two are not offered.
        for surface in Surface::ALL {
            let owners = Role::ALL
                .into_iter()
                .filter(|r| r.surfaces().contains(&surface))
                .count();
            let offered = !matches!(surface, Surface::LearnedRerank | Surface::QueryExpansion);
            assert_eq!(owners, usize::from(offered), "{surface:?}");
            assert_eq!(Role::of(surface).is_some(), offered);
        }
        for role in Role::ALL {
            assert_eq!(Role::from_key(role.key()), Some(role));
            assert_eq!(
                serde_json::to_value(role).unwrap(),
                serde_json::json!(role.key())
            );
        }
        assert_eq!(Role::from_key("embedding"), None);
    }
}
