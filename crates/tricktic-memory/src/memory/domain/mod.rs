//! Bounded extraction from Metrix 2f02e08c crates/memory/src/lib.rs and
//! crates/db/src/memory.rs. No upstream database crate or authority inference.
use memory_protocol::Uuid;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub mod policy;
mod secret_syntax;
mod secrets;
pub use secrets::validate_owner_edit;
pub(in crate::memory) use secrets::{embedded_handoff, handoff_secret_signal, raw_secret_signal};
#[cfg(test)]
pub(crate) mod tests;

pub const SOURCE_REVISION: &str = "2f02e08ced14cff89d53a04b19381af68ad8ec07";
pub const FIXTURE_SCHEMA: &str = "ade.memory.items.fixture.v1";
pub const SCOPE_TYPES: &[&str] = &[
    "global_user",
    "business_context",
    "project",
    "environment",
    "resource",
    "profile",
    "task",
    "run",
    "skill",
    "prompt",
];
pub const CONFIDENCE: &[&str] = &["confirmed", "likely", "uncertain", "outdated"];
pub const SENSITIVITY: &[&str] = &["normal", "internal", "sensitive"];
pub const STATUS: &[&str] = &["active", "archived", "deleted", "superseded", "expired"];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Completeness {
    Verified,
    Legacy,
    Unknown,
}

/// Display branch/path is never a key or an authorization claim.
pub use memory_protocol::memory::integration::Observation;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Applicability {
    OwnerPreference,
    Project {
        repository_id: Uuid,
    },
    Workspace {
        observation: Observation,
    },
    /// Legacy ambiguous scopes are retained, never guessed into project truth.
    Quarantine,
    BusinessContext {
        scope: memory_protocol::memory::business_context::BusinessApplicability,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Source {
    pub id: String,
    /// Opaque incarnation used for erasure/derivation fences, not a source label.
    pub incarnation_id: Uuid,
    pub source_type: String,
    pub source_id: String,
    pub trust_tier: String,
    pub source_authority: String,
    pub excerpt_ref: Option<String>,
    pub evidence_note: Option<String>,
    pub metadata: Value,
    pub created_at: String,
    /// Preserve fields not owned by this slice, including revoked/deleted markers.
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ExternalAlias {
    pub origin_system: String,
    pub object_type: String,
    pub object_id: String,
    pub unavailable_reason: Option<String>,
}

/// Immutable snapshot; lifecycle projection is separate from the original payload.
/// Timestamps are RFC3339; fixture transfer preserves original strings/IDs.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Record {
    pub id: String,
    pub lineage_id: Uuid,
    pub revision: i64,
    pub lineage_parents: Vec<Uuid>,
    pub originating_candidate_id: Option<String>,
    pub predecessor_id: Option<String>,
    pub scope_type: String,
    pub scope_id: String,
    pub kind: String,
    pub entity_id: Option<String>,
    pub entity_label: Option<String>,
    pub attribute_key: Option<String>,
    pub title: String,
    pub content: String,
    pub summary: String,
    pub confidence: String,
    pub sensitivity: String,
    pub trust_tier: String,
    pub source_authority: String,
    pub instruction_risk: String,
    pub review_status: String,
    pub verified_at: Option<String>,
    pub read_only: bool,
    pub pinned: bool,
    pub status: String,
    pub deleted_at: Option<String>,
    pub valid_from: String,
    pub valid_until: Option<String>,
    pub expires_at: Option<String>,
    pub recorded_from: String,
    pub created_at: String,
    pub created_by_actor_type: String,
    pub created_by_actor_id: Option<String>,
    pub tags: Value,
    pub metadata: Value,
    pub applicability: Applicability,
    pub applicability_revision: i64,
    pub provenance_completeness: Completeness,
    pub policy_epochs: Vec<i64>,
    pub aliases: Vec<ExternalAlias>,
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Version {
    pub record: Record,
    pub sources: Vec<Source>,
    pub recorded_until: Option<String>,
    pub successor_id: Option<String>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("invalid memory field: {0}")]
pub struct Invalid(pub &'static str);

pub fn timestamp(value: &str) -> Result<time::OffsetDateTime, Invalid> {
    time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
        .map_err(|_| Invalid("timestamp"))
}

impl Record {
    /// Source protection policy: generic corrections never replace owner truth.
    pub fn requires_owner(&self) -> bool {
        self.pinned
            || self.read_only
            || self.trust_tier == "owner"
            || (self.created_by_actor_type == "user" && self.source_authority == "owner")
    }
    pub fn validate(&self) -> Result<(), Invalid> {
        for (value, field, max) in [
            (&self.id, "id", 256),
            (&self.scope_id, "scope_id", 256),
            (&self.title, "title", 500),
            (&self.content, "content", 100_000),
        ] {
            if value.trim().is_empty() || value.chars().count() > max || value.contains('\0') {
                return Err(Invalid(field));
            }
        }
        for (value, options, field) in [
            (self.scope_type.as_str(), SCOPE_TYPES, "scope_type"),
            (&self.confidence, CONFIDENCE, "confidence"),
            (&self.sensitivity, SENSITIVITY, "sensitivity"),
            (&self.status, STATUS, "status"),
            (
                &self.trust_tier,
                &["owner", "derived_trusted", "derived_untrusted"],
                "trust_tier",
            ),
            (
                &self.source_authority,
                &["owner", "trusted_system", "agent", "external", "unknown"],
                "source_authority",
            ),
            (
                &self.instruction_risk,
                &["none", "high"],
                "instruction_risk",
            ),
        ] {
            if !options.contains(&value) {
                return Err(Invalid(field));
            }
        }
        if self.revision < 1
            || self.applicability_revision < 1
            || self.policy_epochs.is_empty()
            || self.policy_epochs.iter().any(|e| *e < 0)
        {
            return Err(Invalid("revision"));
        }
        if self.lineage_parents.len() > 100
            || self.lineage_parents.contains(&self.lineage_id)
            || self.aliases.len() > 200
        {
            return Err(Invalid("lineage"));
        }
        let from = timestamp(&self.valid_from)?;
        timestamp(&self.recorded_from)?;
        timestamp(&self.created_at)?;
        for v in [
            &self.valid_until,
            &self.expires_at,
            &self.deleted_at,
            &self.verified_at,
        ]
        .into_iter()
        .flatten()
        {
            timestamp(v)?;
        }
        if self
            .valid_until
            .as_ref()
            .map(|v| timestamp(v).map(|t| t < from))
            .transpose()?
            .unwrap_or(false)
        {
            return Err(Invalid("valid_until"));
        }
        if self.status == "deleted" && self.deleted_at.is_none() {
            return Err(Invalid("deleted_at"));
        }
        if self.entity_id.is_some() != self.attribute_key.is_some() {
            return Err(Invalid("attribute_key"));
        }
        if let Some(key) = &self.attribute_key {
            if key.trim().is_empty() || key != &key.trim().to_lowercase() {
                return Err(Invalid("attribute_key"));
            }
        }
        if self.scope_type == "business_context"
            && !matches!(self.applicability, Applicability::BusinessContext { .. })
        {
            return Err(Invalid("business_applicability"));
        }
        if let Applicability::BusinessContext { scope } = &self.applicability {
            scope.validate().map_err(|_| Invalid("business_context"))?;
            if self.scope_type != "business_context"
                || self.scope_id != scope.context_id.0.to_string()
                || (self.provenance_completeness == Completeness::Verified
                    && !scope.revision_known())
            {
                return Err(Invalid("business_provenance"));
            }
        }
        if let Applicability::Workspace { observation } = &self.applicability {
            if self.provenance_completeness != Completeness::Verified
                || observation.source_sequence < 0
            {
                return Err(Invalid("observation"));
            }
            if let Some(oid) = &observation.commit_oid {
                if ![40, 64].contains(&oid.len()) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(Invalid("commit_oid"));
                }
            }
        }
        if serde_json::to_vec(self)
            .map_err(|_| Invalid("record"))?
            .len()
            > 256 * 1024
        {
            return Err(Invalid("record_size"));
        }
        Ok(())
    }
}
