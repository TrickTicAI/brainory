use super::*;
pub(super) fn sql_statements(content: &str) -> Vec<SqlStatement> {
    let bytes = content.as_bytes();
    let mut statements = Vec::new();
    let mut start = 0;
    let mut line = 1;
    let mut start_line = 1;
    let mut index = 0;
    let mut single_quote = false;
    let mut dollar_tag: Option<Vec<u8>> = None;
    let mut line_comment = false;
    while index < bytes.len() {
        if line_comment {
            if bytes[index] == b'\n' {
                line_comment = false;
                line += 1;
            }
            index += 1;
            continue;
        }
        if let Some(tag) = dollar_tag.as_ref() {
            if bytes[index..].starts_with(tag) {
                index += tag.len();
                dollar_tag = None;
            } else {
                if bytes[index] == b'\n' {
                    line += 1;
                }
                index += 1;
            }
            continue;
        }
        if single_quote {
            if bytes[index] == b'\'' {
                if bytes.get(index + 1) == Some(&b'\'') {
                    index += 2;
                    continue;
                }
                single_quote = false;
            }
            if bytes[index] == b'\n' {
                line += 1;
            }
            index += 1;
            continue;
        }
        if bytes[index..].starts_with(b"--") {
            line_comment = true;
            index += 2;
            continue;
        }
        if bytes[index] == b'\'' {
            single_quote = true;
            index += 1;
            continue;
        }
        if bytes[index] == b'$' {
            if let Some(end) = bytes[index + 1..].iter().position(|byte| *byte == b'$') {
                let tag_end = index + end + 2;
                let tag = &bytes[index..tag_end];
                if tag[1..tag.len() - 1]
                    .iter()
                    .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                {
                    dollar_tag = Some(tag.to_vec());
                    index = tag_end;
                    continue;
                }
            }
        }
        if bytes[index] == b';' {
            let text = content[start..index].trim();
            if !text.is_empty() {
                statements.push(SqlStatement {
                    text: text.to_string(),
                    start_line,
                });
            }
            start = index + 1;
            start_line = line;
        }
        if bytes[index] == b'\n' {
            line += 1;
        }
        index += 1;
    }
    let tail = content[start..].trim();
    if !tail.is_empty() {
        statements.push(SqlStatement {
            text: tail.to_string(),
            start_line,
        });
    }
    statements
}

pub(super) fn apply_schema_statement(
    migration_path: &str,
    statement: &SqlStatement,
    tables: &mut BTreeMap<String, SchemaTable>,
) {
    let statement = SqlStatement {
        text: strip_sql_line_comments(&statement.text),
        start_line: statement.start_line,
    };
    let normalized = collapse_sql_whitespace(&statement.text);
    let lower = normalized.to_ascii_lowercase();
    if lower.starts_with("create table ") {
        parse_create_table(migration_path, &statement, tables);
    } else if lower.starts_with("alter table ") {
        parse_alter_table(migration_path, &statement, tables);
    } else if lower.starts_with("drop table ") {
        if let Some(name) = table_name_after(&normalized, "drop table") {
            tables.remove(&name);
        }
    }
}

pub(super) fn strip_sql_line_comments(input: &str) -> String {
    input
        .lines()
        .map(|line| line.split_once("--").map_or(line, |(sql, _)| sql))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn parse_create_table(
    migration_path: &str,
    statement: &SqlStatement,
    tables: &mut BTreeMap<String, SchemaTable>,
) {
    let normalized = collapse_sql_whitespace(&statement.text);
    let lower = normalized.to_ascii_lowercase();
    let Some(open) = lower.find('(') else { return };
    let header = normalized[..open].trim();
    let Some(mut table_name) = table_name_after(header, "create table") else {
        return;
    };
    if table_name == "if" {
        table_name = header
            .split_whitespace()
            .skip_while(|part| !part.eq_ignore_ascii_case("exists"))
            .nth(1)
            .map(clean_identifier)
            .unwrap_or_default();
    }
    if table_name.is_empty() {
        return;
    }
    let Some(close) = matching_sql_delimiter(&normalized, open, b'(', b')') else {
        return;
    };
    let body = &normalized[open + 1..close];
    let table = tables
        .entry(table_name.clone())
        .or_insert_with(|| SchemaTable {
            name: table_name.clone(),
            anchor: ReferenceAnchor::new(
                migration_path,
                statement.start_line,
                statement.start_line,
            ),
            columns: BTreeMap::new(),
            foreign_keys: Vec::new(),
        });
    for clause in split_sql_top_level(body, ',') {
        parse_table_clause(migration_path, statement.start_line, clause.trim(), table);
    }
}

pub(super) fn parse_table_clause(path: &str, line: usize, clause: &str, table: &mut SchemaTable) {
    let lower = clause.to_ascii_lowercase();
    if lower.starts_with("constraint ") || lower.starts_with("foreign key") {
        if let Some(foreign_key) = parse_foreign_key(clause, ReferenceAnchor::new(path, line, line))
        {
            push_unique_foreign_key(&mut table.foreign_keys, foreign_key);
        }
        return;
    }
    if lower.starts_with("primary key")
        || lower.starts_with("unique ")
        || lower.starts_with("check ")
        || lower.starts_with("exclude ")
    {
        return;
    }
    if let Some(column) = parse_column(clause, ReferenceAnchor::new(path, line, line)) {
        if let Some(foreign_key) = parse_inline_foreign_key(&table.name, clause, &column) {
            push_unique_foreign_key(&mut table.foreign_keys, foreign_key);
        }
        table.columns.insert(column.name.clone(), column);
    }
}
