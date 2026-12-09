//! Designation uses the existing owner edit, immutable version and receipt.
use super::*;
use memory_protocol::memory::standing::{DurableInstruction, FIELD};

pub(super) fn validate(record: &Record, scope: &Scope) -> Result<()> {
    if let Some(value) = record.extensions.get(FIELD) {
        let designation: DurableInstruction = serde_json::from_value(value.clone())?;
        if scope.actor_kind != memory_protocol::memory::ActorKind::Owner
            || !designation.valid()
            || !matches!(
                record.kind.as_str(),
                "semantic" | "decision" | "preference" | "constraint" | "note"
            )
            || record.content.len() > 4000
        {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}
