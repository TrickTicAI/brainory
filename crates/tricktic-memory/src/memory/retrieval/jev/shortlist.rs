//! Candidate ordering only. Near-duplicate wording cannot consume every slot.
//! No fact is merged, scored, promoted or discarded by this ordering.
use super::*;

pub(super) fn order<'a>(
    candidates: Vec<&'a Ranked>,
    records: &[(Record, Option<f32>)],
    q: &Recall,
    limit: usize,
) -> Vec<&'a Ranked> {
    let mut representatives: Vec<HashSet<String>> = Vec::new();
    let mut distinct = Vec::new();
    let mut deferred = Vec::new();
    for candidate in candidates {
        let Some((r, _)) = records.iter().find(|(r, _)| r.id == candidate.id) else {
            continue;
        };
        // At most the existing SQL union and 128 terms per bounded document.
        let terms: HashSet<_> = query::tokens(&format!("{} {} {}", r.title, r.summary, r.content))
            .into_iter()
            .take(128)
            .collect();
        let repeated = representatives.iter().any(|prior| {
            let shared = terms.intersection(prior).count();
            let union = terms.len() + prior.len() - shared;
            union > 0 && shared * 10 >= union * 7
        });
        // Exact identifier evidence retains its existing priority. Similarity
        // never declares competing claims equivalent or resolves a conflict.
        let exact = identifiers::match_for(q, r) == identifiers::MemoryIdentifierMatch::Exact;
        if distinct.len() < limit && (exact || !repeated) {
            representatives.push(terms);
            distinct.push(candidate);
        } else {
            deferred.push(candidate);
        }
    }
    distinct.extend(deferred);
    distinct
}
