use super::*;
pub(super) struct RowProvenance<'a> {
    source_ref: &'a str,
    source_revision: &'a str,
    derived_from_commit: &'a str,
    anchor: ReferenceAnchor,
}

impl<'a> RowProvenance<'a> {
    pub(super) fn new(
        source_ref: &'a str,
        source_revision: &'a str,
        derived_from_commit: &'a str,
        anchor: ReferenceAnchor,
    ) -> Self {
        Self {
            source_ref,
            source_revision,
            derived_from_commit,
            anchor,
        }
    }
}

pub(super) fn make_row(
    index_kind: ReferenceIndexKind,
    source_kind: ReferenceSourceKind,
    provenance: RowProvenance<'_>,
    title: &str,
    summary: &str,
    metadata: Value,
) -> ReferenceRow {
    let identity = format!(
        "{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
        index_kind.as_str(),
        source_kind.as_str(),
        provenance.source_ref,
        provenance.anchor.path,
        provenance.anchor.line_start
    );
    ReferenceRow {
        id: format!("refrow_{}", stable_hash(&identity, 32)),
        index_kind,
        source_kind,
        source_ref: provenance.source_ref.to_string(),
        source_revision: provenance.source_revision.to_string(),
        derived_from_commit: provenance.derived_from_commit.to_string(),
        anchor: provenance.anchor,
        title: one_line(title, 500),
        summary: one_line(summary, 2_000),
        summary_provenance: "deterministic_source".to_string(),
        metadata: object_or_empty(metadata),
    }
}

pub(super) fn make_edge(
    index_kind: ReferenceIndexKind,
    edge_kind: &str,
    from_ref: &str,
    to_ref: &str,
    commit: &str,
    anchor: ReferenceAnchor,
    metadata: Value,
) -> ReferenceEdge {
    let identity = format!(
        "{}\u{1f}{}\u{1f}{}\u{1f}{}",
        index_kind.as_str(),
        edge_kind,
        from_ref,
        to_ref
    );
    ReferenceEdge {
        id: format!("refedge_{}", stable_hash(&identity, 32)),
        index_kind,
        edge_kind: edge_kind.to_string(),
        from_ref: from_ref.to_string(),
        to_ref: to_ref.to_string(),
        derived_from_commit: commit.to_string(),
        anchor,
        metadata: object_or_empty(metadata),
    }
}

pub(super) fn sort_rows_and_edges(rows: &mut Vec<ReferenceRow>, edges: &mut Vec<ReferenceEdge>) {
    rows.sort_by(|left, right| left.id.cmp(&right.id));
    rows.dedup_by(|left, right| left.id == right.id);
    edges.sort_by(|left, right| left.id.cmp(&right.id));
    edges.dedup_by(|left, right| left.id == right.id);
}

pub(super) fn validate_commit(commit: &str) -> Result<(), ReferenceIndexError> {
    if matches!(commit.len(), 40 | 64)
        && commit
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        Ok(())
    } else {
        Err(ReferenceIndexError(
            "derived_from_commit must be a lowercase 40-character Git commit".to_string(),
        ))
    }
}

pub(super) fn stable_hash(input: &str, length: usize) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let encoded = format!("{digest:x}");
    encoded[..length.min(encoded.len())].to_string()
}

pub(super) fn normalize_path(input: &str) -> String {
    input
        .replace('\\', "/")
        .trim()
        .trim_start_matches("./")
        .trim_start_matches('/')
        .trim_end_matches('/')
        .to_string()
}

pub(super) fn normalize_paths(paths: Vec<String>) -> Vec<String> {
    let mut paths = paths
        .into_iter()
        .map(|path| normalize_path(&path))
        .filter(|path| !path.is_empty() && !path.split('/').any(|part| part == ".."))
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    paths
}

pub(super) fn path_scope_matches(scope: &str, path: &str) -> bool {
    let scope = normalize_path(scope)
        .trim_end_matches("/**")
        .trim_end_matches("/*")
        .to_string();
    let path = normalize_path(path);
    path == scope
        || path.starts_with(&format!("{scope}/"))
        || scope.starts_with(&format!("{path}/"))
}

pub(super) fn object_or_empty(value: Value) -> Value {
    if value.is_object() {
        value
    } else {
        json!({})
    }
}

pub(super) fn one_line(input: &str, max_chars: usize) -> String {
    let collapsed = input.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        "Excerpt omitted: read the anchored source for complete qualifications.".to_string()
    }
}

pub(super) fn first_prose_paragraph(content: &str) -> Option<String> {
    let mut paragraph = Vec::new();
    let mut started = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if started && !paragraph.is_empty() {
                break;
            }
            continue;
        }
        if trimmed.starts_with('#')
            || trimmed.starts_with('-')
            || trimmed.starts_with("**Status:")
            || trimmed.starts_with("Status:")
            || trimmed.starts_with('|')
            || trimmed.starts_with("```")
        {
            if started && !paragraph.is_empty() {
                break;
            }
            continue;
        }
        started = true;
        paragraph.push(trimmed);
    }
    (!paragraph.is_empty()).then(|| paragraph.join(" "))
}

pub(super) fn markdown_frontmatter(content: &str) -> Option<BTreeMap<String, String>> {
    let mut lines = content.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut values = BTreeMap::new();
    for line in lines {
        if line.trim() == "---" {
            return Some(values);
        }
        if line.starts_with(' ') || line.starts_with('-') {
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            values.insert(key.trim().to_string(), value.trim().to_string());
        }
    }
    None
}

pub(super) fn markdown_bullets_under(content: &str, heading: &str) -> Vec<String> {
    let Some(start) = content.find(heading) else {
        return Vec::new();
    };
    let mut output = Vec::new();
    for line in content[start + heading.len()..].lines().skip(1) {
        let trimmed = line.trim();
        if trimmed.starts_with("## ") {
            break;
        }
        let Some(value) = trimmed.strip_prefix("- ") else {
            continue;
        };
        let value = if let Some(after_tick) = value.strip_prefix('`') {
            after_tick.split('`').next().unwrap_or(after_tick)
        } else {
            value.split(" (").next().unwrap_or(value)
        };
        let normalized = normalize_path(value);
        if !normalized.is_empty() {
            output.push(normalized);
        }
    }
    normalize_paths(output)
}

pub(super) fn yaml_list_under(content: &str, key: &str) -> Vec<String> {
    let Some(start) = content.find(key) else {
        return Vec::new();
    };
    let mut output = Vec::new();
    for line in content[start + key.len()..].lines().skip(1) {
        if !line.starts_with("  - ") {
            break;
        }
        output.push(
            line.trim()
                .trim_start_matches("- ")
                .trim_matches('"')
                .to_string(),
        );
    }
    output
}

pub(super) fn parse_inline_array(input: &str) -> Vec<String> {
    input
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(|value| value.trim().trim_matches('"').to_string())
        .filter(|value| !value.is_empty())
        .collect()
}

pub(super) fn json_strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn line_of(content: &str, needle: &str) -> Option<usize> {
    content
        .lines()
        .position(|line| line.contains(needle))
        .map(|index| index + 1)
}

pub(super) fn line_number(content: &str, byte_offset: usize) -> usize {
    content.as_bytes()[..byte_offset.min(content.len())]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
        + 1
}

pub(super) fn first_string_literal(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let start = bytes.iter().position(|byte| *byte == b'"')?;
    let mut escaped = false;
    let mut output = String::new();
    for &byte in &bytes[start + 1..] {
        if escaped {
            output.push(byte as char);
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            return Some(output);
        } else {
            output.push(byte as char);
        }
    }
    None
}

pub(super) fn top_level_comma(input: &str) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut depths = (0_i32, 0_i32, 0_i32);
    let mut string = false;
    let mut escaped = false;
    for (index, byte) in bytes.iter().enumerate() {
        if string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                string = false;
            }
            continue;
        }
        match *byte {
            b'"' => string = true,
            b'(' => depths.0 += 1,
            b')' => depths.0 -= 1,
            b'[' => depths.1 += 1,
            b']' => depths.1 -= 1,
            b'{' => depths.2 += 1,
            b'}' => depths.2 -= 1,
            b',' if depths == (0, 0, 0) => return Some(index),
            _ => {}
        }
    }
    None
}

pub(super) fn matching_delimiter(
    input: &str,
    open: usize,
    open_byte: u8,
    close_byte: u8,
) -> Option<usize> {
    let bytes = input.as_bytes();
    if bytes.get(open) != Some(&open_byte) {
        return None;
    }
    let mut depth = 0_i32;
    let mut string: Option<u8> = None;
    let mut escaped = false;
    let mut line_comment = false;
    let mut block_comment = false;
    let mut index = open;
    while index < bytes.len() {
        let byte = bytes[index];
        if line_comment {
            if byte == b'\n' {
                line_comment = false;
            }
            index += 1;
            continue;
        }
        if block_comment {
            if bytes[index..].starts_with(b"*/") {
                block_comment = false;
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if let Some(quote) = string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == quote {
                string = None;
            }
            index += 1;
            continue;
        }
        if bytes[index..].starts_with(b"//") || bytes[index..].starts_with(b"--") {
            line_comment = true;
            index += 2;
            continue;
        }
        if bytes[index..].starts_with(b"/*") {
            block_comment = true;
            index += 2;
            continue;
        }
        if matches!(byte, b'"' | b'\'') {
            string = Some(byte);
        } else if byte == open_byte {
            depth += 1;
        } else if byte == close_byte {
            depth -= 1;
            if depth == 0 {
                return Some(index);
            }
        }
        index += 1;
    }
    None
}

pub(super) fn join_route(prefix: &str, path: &str) -> String {
    let prefix = prefix.trim_end_matches('/');
    let path = path.trim_start_matches('/');
    if prefix.is_empty() {
        format!("/{path}")
    } else if path.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}/{path}")
    }
}
