//! Stable exact-content diversity after admission. No score changes, semantic
//! merging or loss of alternative claims; repeated facts move behind unique ones.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

pub(super) fn order(selected: &mut Vec<Ranked>, records: &[(Record, Option<f32>)]) {
    let keys: HashMap<_, _> = records
        .iter()
        .map(|(record, _)| {
            // Keep only a fixed-size digest, not a second retained corpus copy.
            // Include title, type and applicability to preserve alternative claims.
            // Preserve case and whitespace: both can change code semantics.
            let mut hash = Sha256::new();
            for text in [
                &record.kind,
                &serde_json::to_string(&record.applicability).unwrap_or_default(),
                &record.title,
                &record.summary,
                &record.content,
            ] {
                hash.update(text.len().to_le_bytes());
                hash.update(text.as_bytes());
            }
            (record.id.as_str(), <[u8; 32]>::from(hash.finalize()))
        })
        .collect();
    let mut seen = HashSet::new();
    let mut repeated = Vec::new();
    let mut unique = Vec::new();
    for row in selected.drain(..) {
        let duplicate = keys
            .get(row.id.as_str())
            .is_some_and(|key| !seen.insert(*key));
        if duplicate {
            repeated.push(row);
        } else {
            unique.push(row);
        }
    }
    unique.extend(repeated);
    *selected = unique;
}
