//! EX-14: every agent or worker proposal gets a final automatic decision.
//! The owner never has to review one (owner decision, 2026-10-08); the review
//! routes stay as an optional undo. One judge vote decides a new memory, the
//! correction judge decides a replacement, and anything that cannot be judged
//! is rejected with a recorded reason, so it stays restorable.
use super::*;

/// Recorded on every automatic decision this policy makes.
pub const POLICY: &str = "tricktic.memory.automatic_decision.v1";
/// A vote at or above this goes live as a trusted memory.
pub const APPROVE: f64 = 0.70;
/// A vote at or above this, but below `APPROVE`, goes live at lower confidence:
/// it ranks below trusted memories and the daily promotion audit rechecks it.
pub const MIDBAND: f64 = 0.50;
/// Recall ranking weight of a lower-confidence memory.
pub const MIDBAND_WEIGHT: f32 = 0.8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Live,
    Midband,
    Reject,
}

/// One judge vote. `strict` proposals (instruction-like, sensitive or
/// document-derived text, or text an owner had to approve before) go live
/// only on a confident vote.
pub fn one_vote(score: f64, strict: bool) -> Outcome {
    if !score.is_finite() {
        Outcome::Reject
    } else if score >= APPROVE {
        Outcome::Live
    } else if score >= MIDBAND && !strict {
        Outcome::Midband
    } else {
        Outcome::Reject
    }
}

/// The correction judge applies a replacement only for an evidenced
/// contradiction or refinement with a confident score, protected target or not.
pub fn apply_correction(relationship: &str, score: f64) -> bool {
    matches!(relationship, "contradicts" | "refines") && score.is_finite() && score >= APPROVE
}

/// Text that needs a confident vote rather than a midband one.
pub fn strict(c: &Candidate) -> bool {
    c.owner_required
        || policy::risk(&c.proposal.record)
        || c.proposal.record.sensitivity == "sensitive"
        || c.proposal.sources.iter().any(policy::document_source)
}

/// A live memory that went live on a midband vote.
pub fn midband(record: &Record) -> bool {
    record.metadata.pointer("/automatic_decision/confidence") == Some(&json!("midband"))
}

/// What the judge cannot decide, and why. Everything else is queued for it.
pub fn unjudgeable(c: &Candidate) -> Option<&'static str> {
    let record = &c.proposal.record;
    if c.proposal.forget {
        // An unprotected forget archives at once; a protected one is the
        // owner's to make, from the review screen.
        Some("protected_forget_is_owner_only")
    } else if c.proposal.sources.is_empty() {
        Some("no_source_evidence")
    } else if !matches!(record.kind.as_str(), "semantic" | "note" | "episodic") {
        Some("kind_not_automatically_decided")
    } else if matches!(
        record.applicability,
        Applicability::Quarantine | Applicability::BusinessContext { .. }
    ) {
        Some("applicability_not_automatically_decided")
    } else {
        None
    }
}

/// Evidence for a decision made without a model call.
pub fn rejection(reason: &str) -> Value {
    json!({"policy":POLICY,"reason":reason,"terminal":true,"owner_undo":"promote"})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_vote_splits_midband_at_half_and_strict_text_needs_confidence() {
        assert_eq!(one_vote(0.9, false), Outcome::Live);
        assert_eq!(one_vote(0.7, true), Outcome::Live);
        assert_eq!(one_vote(0.6, false), Outcome::Midband);
        assert_eq!(one_vote(0.5, false), Outcome::Midband);
        assert_eq!(one_vote(0.6, true), Outcome::Reject);
        assert_eq!(one_vote(0.49, false), Outcome::Reject);
        assert_eq!(one_vote(0.1, false), Outcome::Reject);
        assert_eq!(one_vote(f64::NAN, false), Outcome::Reject);
        assert!(apply_correction("refines", 0.8));
        assert!(apply_correction("contradicts", 0.7));
        assert!(!apply_correction("contradicts", 0.6));
        assert!(!apply_correction("unrelated", 0.9));
        assert!(!apply_correction("unsure", 0.0));
    }
}
