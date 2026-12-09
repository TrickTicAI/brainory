use super::*;
pub(super) fn sort_and_limit<T, F>(entries: &mut Vec<T>, score_and_id: F)
where
    F: for<'a> Fn(&'a T) -> (f32, &'a str),
{
    entries.sort_by(|left, right| {
        let (left_score, left_id) = score_and_id(left);
        let (right_score, right_id) = score_and_id(right);
        right_score
            .total_cmp(&left_score)
            .then(left_id.cmp(right_id))
    });
    entries.truncate(MAX_SECTION_ENTRIES);
}

pub(super) fn compare_reference(
    left: &TaskContextReferenceCandidate,
    right: &TaskContextReferenceCandidate,
) -> std::cmp::Ordering {
    right
        .relevance_score
        .total_cmp(&left.relevance_score)
        .then(left.index_kind.cmp(&right.index_kind))
        .then(left.source_ref.cmp(&right.source_ref))
        .then(left.path.cmp(&right.path))
        .then(left.line_start.cmp(&right.line_start))
}

pub(super) fn estimate_tokens(parts: &[&str]) -> u32 {
    let chars = parts
        .iter()
        .map(|part| part.chars().count() as u32)
        .sum::<u32>()
        .saturating_add(48);
    chars.saturating_add(3) / 4
}

pub(super) fn normalized_score(score: f32) -> f32 {
    if score.is_finite() {
        score.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

pub(super) fn stable_entry_id(prefix: &str, identity: &str) -> String {
    let digest = hex::encode(Sha256::digest(identity.as_bytes()));
    format!("{prefix}_{}", &digest[..32])
}

pub(super) fn normalize_path(value: &str) -> Result<String, TaskContextPackError> {
    let normalized = value.trim().trim_start_matches("./").replace('\\', "/");
    if !safe_path(&normalized) {
        return Err(TaskContextPackError::InvalidInput("path_hint"));
    }
    Ok(normalized)
}

pub(super) fn safe_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.split('/').any(|part| part == "..")
        && path.chars().count() <= 4_096
}

pub(super) fn valid_prefixed_id(value: &str, prefix: &str) -> bool {
    value.starts_with(prefix)
        && value.len() > prefix.len()
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
}

pub(super) fn valid_commit(value: &str) -> bool {
    value.len() == 40
        && value
            .chars()
            .all(|character| character.is_ascii_hexdigit() && !character.is_ascii_uppercase())
}

pub(super) fn json_string_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect()
}

pub(super) fn leading_rfc3339(value: &str) -> Option<&str> {
    let candidate = value.split_whitespace().next()?;
    (candidate.len() >= 20
        && candidate.as_bytes().get(4) == Some(&b'-')
        && candidate.as_bytes().get(10) == Some(&b'T')
        && (candidate.ends_with('Z') || candidate.contains('+')))
    .then_some(candidate)
}
