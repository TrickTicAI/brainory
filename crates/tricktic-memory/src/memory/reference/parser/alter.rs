use super::*;
pub(super) fn parse_alter_table(
    migration_path: &str,
    statement: &SqlStatement,
    tables: &mut BTreeMap<String, SchemaTable>,
) {
    let normalized = collapse_sql_whitespace(&statement.text);
    let Some(table_name) = table_name_after(&normalized, "alter table") else {
        return;
    };
    let lower = normalized.to_ascii_lowercase();
    let Some(name_position) = lower.find(&table_name.to_ascii_lowercase()) else {
        return;
    };
    let actions = normalized[name_position + table_name.len()..].trim();
    let anchor = ReferenceAnchor::new(migration_path, statement.start_line, statement.start_line);
    if let Some(new_name) = actions
        .strip_prefix("rename to ")
        .or_else(|| actions.strip_prefix("RENAME TO "))
        .map(clean_identifier)
        .filter(|name| !name.is_empty())
    {
        if let Some(mut table) = tables.remove(&table_name) {
            table.name = new_name.clone();
            table.anchor = anchor;
            tables.insert(new_name.clone(), table);
            for existing in tables.values_mut() {
                for foreign_key in &mut existing.foreign_keys {
                    if foreign_key.target_table == table_name {
                        foreign_key.target_table = new_name.clone();
                    }
                }
            }
        }
        return;
    }
    let table = tables
        .entry(table_name.clone())
        .or_insert_with(|| SchemaTable {
            name: table_name.clone(),
            anchor: anchor.clone(),
            columns: BTreeMap::new(),
            foreign_keys: Vec::new(),
        });
    for action in split_sql_top_level(actions, ',') {
        let action = action.trim();
        let lower_action = action.to_ascii_lowercase();
        if lower_action.starts_with("add constraint") || lower_action.starts_with("add foreign key")
        {
            if let Some(foreign_key) = parse_foreign_key(
                action.strip_prefix("add ").unwrap_or(action),
                anchor.clone(),
            ) {
                push_unique_foreign_key(&mut table.foreign_keys, foreign_key);
            }
        } else if lower_action.starts_with("add column ") || lower_action.starts_with("add ") {
            let definition = action
                .strip_prefix("add column ")
                .or_else(|| action.strip_prefix("ADD COLUMN "))
                .or_else(|| action.strip_prefix("add "))
                .or_else(|| action.strip_prefix("ADD "))
                .unwrap_or(action)
                .trim_start_matches("if not exists ");
            if let Some(column) = parse_column(definition, anchor.clone()) {
                if let Some(foreign_key) =
                    parse_inline_foreign_key(&table.name, definition, &column)
                {
                    push_unique_foreign_key(&mut table.foreign_keys, foreign_key);
                }
                table.columns.insert(column.name.clone(), column);
            }
        } else if lower_action.starts_with("drop constraint") {
            let name = action
                .split_whitespace()
                .skip(2)
                .find(|token| {
                    !token.eq_ignore_ascii_case("if") && !token.eq_ignore_ascii_case("exists")
                })
                .map(clean_identifier)
                .unwrap_or_default();
            if !name.is_empty() {
                // Match the declared or synthesized constraint name; for
                // unnamed table-level constraints fall back to PostgreSQL's
                // `<table>_<column>_fkey` default-naming convention.
                let conventional_column = name
                    .strip_prefix(&format!("{}_", table.name))
                    .and_then(|rest| rest.strip_suffix("_fkey"))
                    .map(str::to_string);
                table.foreign_keys.retain(|foreign_key| {
                    let named = foreign_key.name.as_deref() == Some(name.as_str());
                    let conventional = foreign_key.name.is_none()
                        && conventional_column.as_deref().is_some_and(|column| {
                            foreign_key.columns.len() == 1 && foreign_key.columns[0] == column
                        });
                    !(named || conventional)
                });
            }
        } else if lower_action.starts_with("drop column ") {
            let name = action
                .split_whitespace()
                .nth(2)
                .map(clean_identifier)
                .unwrap_or_default();
            table.columns.remove(&name);
            table
                .foreign_keys
                .retain(|foreign_key| !foreign_key.columns.contains(&name));
        } else if lower_action.starts_with("rename column ") {
            let parts = action.split_whitespace().collect::<Vec<_>>();
            if parts.len() >= 5 {
                let old = clean_identifier(parts[2]);
                let new = clean_identifier(parts[4]);
                if let Some(mut column) = table.columns.remove(&old) {
                    column.name = new.clone();
                    column.anchor = anchor.clone();
                    table.columns.insert(new.clone(), column);
                    for foreign_key in &mut table.foreign_keys {
                        for source in &mut foreign_key.columns {
                            if *source == old {
                                *source = new.clone();
                            }
                        }
                    }
                }
            }
        }
    }
}

pub(super) fn parse_column(definition: &str, anchor: ReferenceAnchor) -> Option<SchemaColumn> {
    let tokens = definition.split_whitespace().collect::<Vec<_>>();
    if tokens.len() < 2 {
        return None;
    }
    let name = clean_identifier(tokens[0]);
    if name.is_empty()
        || matches!(
            name.as_str(),
            "constraint" | "primary" | "foreign" | "check" | "unique"
        )
    {
        return None;
    }
    let mut type_tokens = Vec::new();
    for token in tokens.iter().skip(1) {
        let lower = token.trim_matches(',').to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "not"
                | "null"
                | "default"
                | "references"
                | "primary"
                | "unique"
                | "check"
                | "generated"
                | "constraint"
                | "collate"
        ) {
            break;
        }
        type_tokens.push(token.trim_matches(',').to_string());
    }
    if type_tokens.is_empty() {
        return None;
    }
    let lower = definition.to_ascii_lowercase();
    Some(SchemaColumn {
        name,
        data_type: type_tokens.join(" ").to_ascii_lowercase(),
        nullable: !lower.contains("not null") && !lower.contains("primary key"),
        anchor,
    })
}

pub(super) fn parse_foreign_key(clause: &str, anchor: ReferenceAnchor) -> Option<SchemaForeignKey> {
    let lower = clause.to_ascii_lowercase();
    let name = lower
        .starts_with("constraint ")
        .then(|| clause.split_whitespace().nth(1).map(clean_identifier))
        .flatten()
        .filter(|name| !name.is_empty());
    let foreign = lower.find("foreign key")?;
    let source_open = clause[foreign..].find('(')? + foreign;
    let source_close = matching_delimiter(clause, source_open, b'(', b')')?;
    let references = find_sql_keyword(&lower[source_close..], "references")? + source_close;
    let after = clause[references + "references".len()..].trim();
    let target_open = after.find('(')?;
    let target_close = matching_delimiter(after, target_open, b'(', b')')?;
    Some(SchemaForeignKey {
        name,
        columns: identifier_list(&clause[source_open + 1..source_close]),
        target_table: clean_identifier(after[..target_open].trim()),
        target_columns: identifier_list(&after[target_open + 1..target_close]),
        anchor,
    })
}

pub(super) fn parse_inline_foreign_key(
    table_name: &str,
    clause: &str,
    column: &SchemaColumn,
) -> Option<SchemaForeignKey> {
    let lower = clause.to_ascii_lowercase();
    let references = find_sql_keyword(&lower, "references")?;
    let after = clause[references + "references".len()..].trim();
    let open = after.find('(')?;
    let close = matching_delimiter(after, open, b'(', b')')?;
    Some(SchemaForeignKey {
        // PostgreSQL names inline references constraints
        // `<table>_<column>_fkey` by default.
        name: Some(format!("{table_name}_{}_fkey", column.name)),
        columns: vec![column.name.clone()],
        target_table: clean_identifier(after[..open].trim()),
        target_columns: identifier_list(&after[open + 1..close]),
        anchor: column.anchor.clone(),
    })
}

pub(super) fn push_unique_foreign_key(
    target: &mut Vec<SchemaForeignKey>,
    foreign_key: SchemaForeignKey,
) {
    if !target.iter().any(|existing| {
        existing.columns == foreign_key.columns
            && existing.target_table == foreign_key.target_table
            && existing.target_columns == foreign_key.target_columns
    }) {
        target.push(foreign_key);
    }
}

pub(super) fn find_sql_keyword(input: &str, keyword: &str) -> Option<usize> {
    let mut cursor = 0;
    while let Some(relative) = input[cursor..].find(keyword) {
        let start = cursor + relative;
        let end = start + keyword.len();
        let boundary = |byte: Option<&u8>| {
            byte.is_none_or(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_')
        };
        let before = start
            .checked_sub(1)
            .and_then(|index| input.as_bytes().get(index));
        if boundary(before) && boundary(input.as_bytes().get(end)) {
            return Some(start);
        }
        cursor = end;
    }
    None
}

pub(super) fn table_name_after(statement: &str, prefix: &str) -> Option<String> {
    let lower = statement.to_ascii_lowercase();
    let start = lower.find(prefix)? + prefix.len();
    let rest = statement[start..].trim();
    let rest = rest
        .strip_prefix("if exists ")
        .or_else(|| rest.strip_prefix("IF EXISTS "))
        .or_else(|| rest.strip_prefix("if not exists "))
        .or_else(|| rest.strip_prefix("IF NOT EXISTS "))
        .unwrap_or(rest);
    rest.split_whitespace().next().map(clean_identifier)
}

pub(super) fn identifier_list(input: &str) -> Vec<String> {
    input
        .split(',')
        .map(clean_identifier)
        .filter(|value| !value.is_empty())
        .collect()
}

pub(super) fn clean_identifier(input: &str) -> String {
    input
        .trim()
        .trim_matches(|character: char| matches!(character, '"' | '`' | ',' | ';'))
        .trim_start_matches("public.")
        .to_ascii_lowercase()
}

pub(super) fn collapse_sql_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn matching_sql_delimiter(
    input: &str,
    open: usize,
    open_byte: u8,
    close_byte: u8,
) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut depth = 0_i32;
    let mut quote = None;
    let mut index = open;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active_quote) = quote {
            if byte == active_quote {
                if bytes.get(index + 1) == Some(&active_quote) {
                    index += 2;
                    continue;
                }
                quote = None;
            }
        } else if matches!(byte, b'\'' | b'"') {
            quote = Some(byte);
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

pub(super) fn split_sql_top_level(input: &str, separator: char) -> Vec<&str> {
    let mut output = Vec::new();
    let mut start = 0;
    let mut depth = 0_i32;
    let mut quote = None;
    let mut characters = input.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        if let Some(active_quote) = quote {
            if character == active_quote {
                if characters
                    .peek()
                    .is_some_and(|(_, next)| *next == active_quote)
                {
                    characters.next();
                } else {
                    quote = None;
                }
            }
            continue;
        }
        match character {
            '\'' | '"' => quote = Some(character),
            '(' => depth += 1,
            ')' => depth -= 1,
            value if value == separator && depth == 0 => {
                output.push(&input[start..index]);
                start = index + value.len_utf8();
            }
            _ => {}
        }
    }
    output.push(&input[start..]);
    output
}
