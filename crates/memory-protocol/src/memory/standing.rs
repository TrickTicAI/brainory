//! Explicit owner-designated durable intent; never inferred from agent prose.
use serde::{Deserialize, Serialize};

pub const VERSION: &str = "tricktic.memory.standing.v1";
pub const FIELD: &str = "durable_instruction";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DurableInstruction {
    pub version: u32,
    /// A stable owner-chosen topic. Concurrent claims for a topic stay qualified.
    pub key: String,
    pub intent: Intent,
    pub reason: String,
    /// Complete caveats, exceptions and conditions; never truncate on delivery.
    pub qualifications: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    OwnerInstruction,
    OwnerDecision,
}

impl DurableInstruction {
    pub fn valid(&self) -> bool {
        self.version == 1
            && !self.key.is_empty()
            && self.key.len() <= 80
            && self
                .key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            && !self.reason.trim().is_empty()
            && self.reason.len() <= 1000
            && self.qualifications.len() <= 1000
            && !self.reason.contains('\0')
            && !self.qualifications.contains('\0')
    }
}
