use super::*;
pub fn index_database_schema(commit: &str, files: &[ReferenceSourceFile]) -> IndexResult {
    validate_commit(commit)?;
    let mut migrations = files
        .iter()
        .filter(|file| file.path.starts_with("migrations/") && file.path.ends_with(".sql"))
        .collect::<Vec<_>>();
    migrations.sort_by(|left, right| left.path.cmp(&right.path));
    if migrations.is_empty() {
        return Err(ReferenceIndexError(
            "ordered migrations are unavailable".to_string(),
        ));
    }

    let mut tables = BTreeMap::<String, SchemaTable>::new();
    for migration in migrations {
        for statement in sql_statements(&migration.content) {
            apply_schema_statement(&migration.path, &statement, &mut tables);
        }
    }
    if tables.is_empty() {
        return Err(ReferenceIndexError(
            "no database tables were derived from migrations".to_string(),
        ));
    }

    let mut rows = Vec::new();
    let mut edges = Vec::new();
    for table in tables.values() {
        let table_ref = format!("table:{}", table.name);
        rows.push(make_row(
            ReferenceIndexKind::Database,
            ReferenceSourceKind::DatabaseTable,
            RowProvenance::new(&table_ref, commit, commit, table.anchor.clone()),
            &table.name,
            &format!("PostgreSQL table {}.", table.name),
            json!({"table": table.name}),
        ));
        for column in table.columns.values() {
            let column_ref = format!("column:{}.{}", table.name, column.name);
            rows.push(make_row(
                ReferenceIndexKind::Database,
                ReferenceSourceKind::DatabaseColumn,
                RowProvenance::new(&column_ref, commit, commit, column.anchor.clone()),
                &format!("{}.{}", table.name, column.name),
                &format!(
                    "Column {}.{} has type {} and is {}.",
                    table.name,
                    column.name,
                    column.data_type,
                    if column.nullable {
                        "nullable"
                    } else {
                        "not nullable"
                    }
                ),
                json!({
                    "table": table.name,
                    "column": column.name,
                    "data_type": column.data_type,
                    "nullable": column.nullable,
                }),
            ));
            edges.push(make_edge(
                ReferenceIndexKind::Database,
                "table_has_column",
                &table_ref,
                &column_ref,
                commit,
                column.anchor.clone(),
                json!({}),
            ));
        }
        for foreign_key in &table.foreign_keys {
            let fk_ref = format!(
                "foreign_key:{}.{}->{}.{}",
                table.name,
                foreign_key.columns.join(","),
                foreign_key.target_table,
                foreign_key.target_columns.join(",")
            );
            rows.push(make_row(
                ReferenceIndexKind::Database,
                ReferenceSourceKind::DatabaseForeignKey,
                RowProvenance::new(&fk_ref, commit, commit, foreign_key.anchor.clone()),
                &fk_ref,
                &format!(
                    "Foreign key from {}({}) to {}({}).",
                    table.name,
                    foreign_key.columns.join(", "),
                    foreign_key.target_table,
                    foreign_key.target_columns.join(", ")
                ),
                json!({
                    "table": table.name,
                    "columns": foreign_key.columns,
                    "target_table": foreign_key.target_table,
                    "target_columns": foreign_key.target_columns,
                }),
            ));
            for (source, target) in foreign_key
                .columns
                .iter()
                .zip(foreign_key.target_columns.iter())
            {
                edges.push(make_edge(
                    ReferenceIndexKind::Database,
                    "column_foreign_key",
                    &format!("column:{}.{}", table.name, source),
                    &format!("column:{}.{}", foreign_key.target_table, target),
                    commit,
                    foreign_key.anchor.clone(),
                    json!({"foreign_key_ref": fk_ref}),
                ));
            }
        }
    }
    Ok((rows, edges))
}

#[derive(Debug, Clone)]
pub(super) struct SchemaTable {
    pub(super) name: String,
    pub(super) anchor: ReferenceAnchor,
    pub(super) columns: BTreeMap<String, SchemaColumn>,
    pub(super) foreign_keys: Vec<SchemaForeignKey>,
}

#[derive(Debug, Clone)]
pub(super) struct SchemaColumn {
    pub(super) name: String,
    pub(super) data_type: String,
    pub(super) nullable: bool,
    pub(super) anchor: ReferenceAnchor,
}

#[derive(Debug, Clone)]
pub(super) struct SchemaForeignKey {
    /// Explicit `constraint <name>` when declared, or the PostgreSQL default
    /// `<table>_<column>_fkey` synthesized for inline `references` columns,
    /// so a later `alter table … drop constraint` can remove the edge.
    pub(super) name: Option<String>,
    pub(super) columns: Vec<String>,
    pub(super) target_table: String,
    pub(super) target_columns: Vec<String>,
    pub(super) anchor: ReferenceAnchor,
}

#[derive(Debug)]
pub(super) struct SqlStatement {
    pub(super) text: String,
    pub(super) start_line: usize,
}
