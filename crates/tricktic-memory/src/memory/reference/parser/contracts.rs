use super::*;
pub fn index_contracts(commit: &str, files: &[ReferenceSourceFile]) -> IndexResult {
    validate_commit(commit)?;
    let contract_files = files
        .iter()
        .filter(|file| {
            file.path.starts_with("packages/contracts/")
                || file.path.starts_with("crates/remote-session-protocol/src/")
                || file.path.starts_with("crates/memory-protocol/src/")
                || file.path.starts_with("docs/specs/")
        })
        .collect::<Vec<_>>();
    if contract_files.is_empty() {
        return Err(ReferenceIndexError(
            "packages/contracts surfaces are unavailable".to_string(),
        ));
    }
    let mut rows = Vec::new();
    let mut edges = Vec::new();
    let mut schemas = Vec::<(String, String, ReferenceAnchor)>::new();
    for file in &contract_files {
        if (file.path.contains("/schemas/") || file.path.contains("/openapi/"))
            && file.path.ends_with(".json")
        {
            let Ok(value) = serde_json::from_str::<Value>(&file.content) else {
                continue;
            };
            let source_ref = value
                .get("$id")
                .and_then(Value::as_str)
                .or_else(|| value.pointer("/info/title").and_then(Value::as_str))
                .unwrap_or(&file.path)
                .to_string();
            let title = value
                .get("title")
                .and_then(Value::as_str)
                .or_else(|| value.pointer("/info/title").and_then(Value::as_str))
                .unwrap_or(&source_ref);
            let summary = value
                .get("description")
                .and_then(Value::as_str)
                .or_else(|| value.pointer("/info/description").and_then(Value::as_str))
                .unwrap_or(title);
            let anchor = ReferenceAnchor::new(
                &file.path,
                line_of(&file.content, title).unwrap_or(1),
                line_of(&file.content, title).unwrap_or(1),
            );
            rows.push(make_row(
                ReferenceIndexKind::Contracts,
                ReferenceSourceKind::Contract,
                RowProvenance::new(&source_ref, commit, commit, anchor.clone()),
                title,
                &one_line(summary, 500),
                json!({
                    "contract_path": file.path,
                    "contract_version": contract_version(&source_ref, &file.path),
                    "surface_kind": if file.path.contains("/openapi/") { "openapi" } else { "json_schema" },
                }),
            ));
            schemas.push((source_ref, file.path.clone(), anchor));
        }
    }
    if let Some(index) = contract_files
        .iter()
        .find(|file| file.path == "packages/contracts/src/index.ts")
    {
        for (line_index, line) in index.content.lines().enumerate() {
            let trimmed = line.trim();
            if !trimmed.starts_with("export ") {
                continue;
            }
            let symbol = exported_symbol(trimmed);
            let Some(symbol) = symbol else { continue };
            let source_ref = format!("contract_symbol:{symbol}");
            let anchor = ReferenceAnchor::new(&index.path, line_index + 1, line_index + 1);
            rows.push(make_row(
                ReferenceIndexKind::Contracts,
                ReferenceSourceKind::ContractSymbol,
                RowProvenance::new(&source_ref, commit, commit, anchor.clone()),
                &symbol,
                &format!("Generated TypeScript contract symbol {symbol}."),
                json!({"generated_surface": index.path}),
            ));
            let normalized_symbol = normalize_contract_key(&symbol);
            for (schema_ref, schema_path, _) in &schemas {
                let schema_key = normalize_contract_key(schema_path);
                if normalized_symbol.len() >= 5 && schema_key.contains(&normalized_symbol) {
                    edges.push(make_edge(
                        ReferenceIndexKind::Contracts,
                        "contract_generates_symbol",
                        schema_ref,
                        &source_ref,
                        commit,
                        anchor.clone(),
                        json!({}),
                    ));
                }
            }
        }
    }
    for file in contract_files
        .iter()
        .filter(|f| f.path.ends_with(".rs") || f.path.ends_with(".md"))
    {
        let title = file
            .content
            .lines()
            .find_map(|l| l.strip_prefix("# "))
            .unwrap_or(&file.path);
        rows.push(make_row(
            ReferenceIndexKind::Contracts,
            ReferenceSourceKind::Contract,
            RowProvenance::new(
                &file.path,
                commit,
                commit,
                ReferenceAnchor::new(&file.path, 1, 1),
            ),
            title,
            &first_prose_paragraph(&file.content).unwrap_or_else(|| title.into()),
            json!({"contract_path":file.path,"surface_kind":"native_contract"}),
        ));
        for (n, line) in file.content.lines().enumerate() {
            let line = line.trim();
            if line.starts_with("pub struct ")
                || line.starts_with("pub enum ")
                || line.starts_with("pub trait ")
            {
                if let Some(symbol) = line.split_whitespace().nth(2) {
                    let symbol = symbol.trim_end_matches(['{', ';']);
                    rows.push(make_row(
                        ReferenceIndexKind::Contracts,
                        ReferenceSourceKind::ContractSymbol,
                        RowProvenance::new(
                            &format!("{}:{symbol}", file.path),
                            commit,
                            commit,
                            ReferenceAnchor::new(&file.path, n + 1, n + 1),
                        ),
                        symbol,
                        &format!("Public protocol symbol {symbol}."),
                        json!({}),
                    ));
                }
            }
        }
    }
    if rows.is_empty() {
        return Err(ReferenceIndexError(
            "no contract identities were derived".to_string(),
        ));
    }
    Ok((rows, edges))
}

pub(super) fn exported_symbol(line: &str) -> Option<String> {
    let tokens = line.split_whitespace().collect::<Vec<_>>();
    let kind_index = tokens
        .iter()
        .position(|token| matches!(*token, "const" | "type" | "interface" | "class" | "enum"))?;
    tokens
        .get(kind_index + 1)
        .map(|value| {
            value
                .trim_matches(|character: char| {
                    !character.is_ascii_alphanumeric() && character != '_'
                })
                .to_string()
        })
        .filter(|value| !value.is_empty())
}

pub(super) fn contract_version(source_ref: &str, path: &str) -> Option<String> {
    for input in [source_ref, path] {
        if let Some(index) = input.rfind("-v") {
            let version = input[index + 1..]
                .split(|character: char| !character.is_ascii_alphanumeric() && character != '.')
                .next()
                .unwrap_or("");
            if version.len() > 1 {
                return Some(version.to_string());
            }
        }
    }
    None
}

pub(super) fn normalize_contract_key(input: &str) -> String {
    input
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
