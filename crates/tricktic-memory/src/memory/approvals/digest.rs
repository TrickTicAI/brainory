//! Deterministic, exact-batch authority primitives for delegated memory promotion.
//!
//! This module deliberately has no HTTP, SQL, session, or bearer-token access.
//! It defines the digest and state-machine contract that those boundaries must
//! enforce. A transcript is representable only as untrusted evidence, never as
//! an approval transition.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub const MEMORY_PROMOTION_SNAPSHOT_SCHEMA_VERSION: &str =
    "metrix.memory.promotion-candidate-snapshot.v1";
pub const MEMORY_PROMOTION_BATCH_DIGEST_VERSION: &str = "metrix.memory.promotion-batch-digest.v1";
pub const MAX_DELEGATED_PROMOTION_CANDIDATES: usize = 50;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryPromotionCandidateSnapshot {
    pub schema_version: String,
    pub candidate_id: String,
    pub candidate: Value,
    pub sources: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtype: Option<Value>,
}

impl MemoryPromotionCandidateSnapshot {
    pub fn new(
        candidate_id: impl Into<String>,
        candidate: Value,
        mut sources: Vec<Value>,
        subtype: Option<Value>,
    ) -> Self {
        sources.sort_by_key(canonical_json);
        Self {
            schema_version: MEMORY_PROMOTION_SNAPSHOT_SCHEMA_VERSION.to_string(),
            candidate_id: candidate_id.into(),
            candidate: canonical_value(candidate),
            sources: sources.into_iter().map(canonical_value).collect(),
            subtype: subtype.map(canonical_value),
        }
    }

    pub fn digest(&self) -> String {
        digest_bytes(
            b"metrix.memory.promotion-candidate-snapshot.v1\0",
            canonical_json(&serde_json::to_value(self).expect("snapshot serializes")).as_bytes(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromotionBatchDigestError {
    Empty,
    TooMany,
    DuplicateCandidateId(String),
}

pub fn memory_promotion_batch_digest(
    snapshots: &[MemoryPromotionCandidateSnapshot],
) -> Result<String, PromotionBatchDigestError> {
    if snapshots.is_empty() {
        return Err(PromotionBatchDigestError::Empty);
    }
    if snapshots.len() > MAX_DELEGATED_PROMOTION_CANDIDATES {
        return Err(PromotionBatchDigestError::TooMany);
    }
    let mut components = snapshots
        .iter()
        .map(|snapshot| (snapshot.candidate_id.as_str(), snapshot.digest()))
        .collect::<Vec<_>>();
    components.sort_by(|left, right| left.0.cmp(right.0));
    for pair in components.windows(2) {
        if pair[0].0 == pair[1].0 {
            return Err(PromotionBatchDigestError::DuplicateCandidateId(
                pair[0].0.to_string(),
            ));
        }
    }
    let payload = serde_json::to_vec(&serde_json::json!({
        "schema_version": MEMORY_PROMOTION_BATCH_DIGEST_VERSION,
        "candidates": components
            .into_iter()
            .map(|(candidate_id, snapshot_digest)| serde_json::json!({
                "candidate_id": candidate_id,
                "snapshot_digest": snapshot_digest,
            }))
            .collect::<Vec<_>>(),
    }))
    .expect("batch digest payload serializes");
    Ok(digest_bytes(
        b"metrix.memory.promotion-batch-digest.v1\0",
        &payload,
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryPromotionRequestState {
    Pending,
    Approved,
    Executed,
    Rejected,
    Revoked,
    Expired,
    Stale,
}

impl MemoryPromotionRequestState {
    pub const ALL: [Self; 7] = [
        Self::Pending,
        Self::Approved,
        Self::Executed,
        Self::Rejected,
        Self::Revoked,
        Self::Expired,
        Self::Stale,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryPromotionRequestTransition {
    Approve,
    Execute,
    Reject,
    Revoke,
    Expire,
    MarkStale,
}

pub fn transition_memory_promotion_request(
    state: MemoryPromotionRequestState,
    transition: MemoryPromotionRequestTransition,
) -> Option<MemoryPromotionRequestState> {
    use MemoryPromotionRequestState as State;
    use MemoryPromotionRequestTransition as Transition;
    match (state, transition) {
        (State::Pending, Transition::Approve) => Some(State::Approved),
        (State::Approved, Transition::Execute) => Some(State::Executed),
        (State::Pending, Transition::Reject) => Some(State::Rejected),
        (State::Approved, Transition::Revoke) => Some(State::Revoked),
        (State::Pending | State::Approved, Transition::Expire) => Some(State::Expired),
        (State::Pending | State::Approved, Transition::MarkStale) => Some(State::Stale),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerApprovalEvidence<'a> {
    AuthenticatedOwnerSession {
        owner_id: &'a str,
    },
    CryptographicallyVerifiedOwnerPresence {
        owner_id: &'a str,
        request_id: &'a str,
        candidate_digest: &'a str,
        expires_at: &'a str,
        nonce: &'a str,
        session_id: &'a str,
        key_id: &'a str,
    },
    UntrustedText {
        text: &'a str,
    },
}

/// Checks only the authorization binding after transport authentication or
/// cryptographic signature verification has succeeded at the auth boundary.
/// Untrusted transcript/chat evidence can never satisfy this function.
pub fn owner_approval_evidence_matches(
    evidence: &OwnerApprovalEvidence<'_>,
    owner_id: &str,
    request_id: &str,
    candidate_digest: &str,
) -> bool {
    match evidence {
        OwnerApprovalEvidence::AuthenticatedOwnerSession {
            owner_id: authenticated_owner,
        } => *authenticated_owner == owner_id,
        OwnerApprovalEvidence::CryptographicallyVerifiedOwnerPresence {
            owner_id: authenticated_owner,
            request_id: signed_request,
            candidate_digest: signed_digest,
            expires_at,
            nonce,
            session_id,
            key_id,
        } => {
            *authenticated_owner == owner_id
                && *signed_request == request_id
                && *signed_digest == candidate_digest
                && !expires_at.trim().is_empty()
                && !nonce.trim().is_empty()
                && !session_id.trim().is_empty()
                && !key_id.trim().is_empty()
        }
        OwnerApprovalEvidence::UntrustedText { .. } => false,
    }
}

fn digest_bytes(domain: &[u8], payload: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(payload);
    hex_lower(&hasher.finalize())
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn canonical_json(value: &Value) -> String {
    serde_json::to_string(&canonical_value(value.clone())).expect("JSON value serializes")
}

fn canonical_value(value: Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut entries = object.into_iter().collect::<Vec<_>>();
            entries.sort_by(|left, right| left.0.cmp(&right.0));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, canonical_value(value)))
                    .collect::<Map<_, _>>(),
            )
        }
        Value::Array(values) => Value::Array(values.into_iter().map(canonical_value).collect()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snapshot(id: &str, title: &str) -> MemoryPromotionCandidateSnapshot {
        MemoryPromotionCandidateSnapshot::new(
            id,
            json!({"title": title, "scope": {"type": "project", "id": "metrix"}}),
            vec![json!({"id": "source_b"}), json!({"id": "source_a"})],
            None,
        )
    }

    #[test]
    fn batch_digest_is_order_independent_and_content_bound() {
        let first = snapshot("memcand_a", "A");
        let second = snapshot("memcand_b", "B");
        let forward = memory_promotion_batch_digest(&[first.clone(), second.clone()]).unwrap();
        let reverse = memory_promotion_batch_digest(&[second, first.clone()]).unwrap();
        assert_eq!(forward, reverse);
        assert_ne!(
            forward,
            memory_promotion_batch_digest(&[first, snapshot("memcand_b", "changed")]).unwrap()
        );
    }

    #[test]
    fn batch_digest_rejects_empty_duplicate_and_oversized_batches() {
        assert_eq!(
            memory_promotion_batch_digest(&[]),
            Err(PromotionBatchDigestError::Empty)
        );
        let duplicate = snapshot("memcand_same", "same");
        assert_eq!(
            memory_promotion_batch_digest(&[duplicate.clone(), duplicate]),
            Err(PromotionBatchDigestError::DuplicateCandidateId(
                "memcand_same".to_string()
            ))
        );
        let too_many = (0..=MAX_DELEGATED_PROMOTION_CANDIDATES)
            .map(|index| snapshot(&format!("memcand_{index}"), "candidate"))
            .collect::<Vec<_>>();
        assert_eq!(
            memory_promotion_batch_digest(&too_many),
            Err(PromotionBatchDigestError::TooMany)
        );
    }

    #[test]
    fn state_transition_matrix_is_exhaustive_and_terminal_states_stay_terminal() {
        use MemoryPromotionRequestState as State;
        use MemoryPromotionRequestTransition as Transition;
        let transitions = [
            Transition::Approve,
            Transition::Execute,
            Transition::Reject,
            Transition::Revoke,
            Transition::Expire,
            Transition::MarkStale,
        ];
        let allowed = [
            (State::Pending, Transition::Approve, State::Approved),
            (State::Approved, Transition::Execute, State::Executed),
            (State::Pending, Transition::Reject, State::Rejected),
            (State::Approved, Transition::Revoke, State::Revoked),
            (State::Pending, Transition::Expire, State::Expired),
            (State::Approved, Transition::Expire, State::Expired),
            (State::Pending, Transition::MarkStale, State::Stale),
            (State::Approved, Transition::MarkStale, State::Stale),
        ];
        for state in State::ALL {
            for transition in transitions {
                let expected = allowed
                    .iter()
                    .find(|(from, event, _)| *from == state && *event == transition)
                    .map(|(_, _, to)| *to);
                assert_eq!(
                    transition_memory_promotion_request(state, transition),
                    expected,
                    "unexpected {state:?} + {transition:?} transition"
                );
            }
        }
    }

    #[test]
    fn unsigned_chat_is_never_approval_and_verified_presence_binds_exact_digest() {
        assert!(!owner_approval_evidence_matches(
            &OwnerApprovalEvidence::UntrustedText {
                text: "yes, accept them"
            },
            "user_owner",
            "memreviewreq_one",
            "digest_one",
        ));
        let signed = OwnerApprovalEvidence::CryptographicallyVerifiedOwnerPresence {
            owner_id: "user_owner",
            request_id: "memreviewreq_one",
            candidate_digest: "digest_one",
            expires_at: "2026-07-18T12:00:00Z",
            nonce: "nonce_one",
            session_id: "session_one",
            key_id: "owner-presence-key-one",
        };
        assert!(owner_approval_evidence_matches(
            &signed,
            "user_owner",
            "memreviewreq_one",
            "digest_one",
        ));
        assert!(!owner_approval_evidence_matches(
            &signed,
            "user_owner",
            "memreviewreq_one",
            "digest_other",
        ));
    }
}
