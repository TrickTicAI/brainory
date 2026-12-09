use super::*;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn same_commit_produces_identical_sorted_rows_and_edges() {
    let files = vec![
        ReferenceSourceFile::new(
            "crates/example/Cargo.toml",
            "[package]\nname = \"metrix-example\"\n[dependencies]\nmetrix-memory = { workspace = true }\n",
        ),
        ReferenceSourceFile::new(
            "crates/memory/Cargo.toml",
            "[package]\nname = \"metrix-memory\"\n",
        ),
        ReferenceSourceFile::new(
            "apps/api/src/routes.rs",
            "pub fn router() { Router::new().nest(\"/api/v1\", crate::items::router()) }",
        ),
        ReferenceSourceFile::new(
            "apps/api/src/items.rs",
            "pub fn router() { Router::new().route(\"/items\", get(list_items).post(create_item)) }\nasync fn list_items() {}\nasync fn create_item() {}",
        ),
        ReferenceSourceFile::new(
            "migrations/0001.sql",
            "create table owners (id text primary key);\ncreate table items (id text primary key, owner_id text not null references owners(id));",
        ),
        ReferenceSourceFile::new(
            "packages/contracts/schemas/example-v1.schema.json",
            r#"{"$id":"https://metrix.local/example-v1","title":"Example","description":"Example contract"}"#,
        ),
        ReferenceSourceFile::new(
            "docs/adrs/ADR-999-example.md",
            "# ADR-999: Example\n\n- Status: accepted\n\nThis is the example decision.\n",
        ),
        ReferenceSourceFile::new(
            "orchestration/board/EXAMPLE.md",
            "---\nid: EXAMPLE\ntitle: Example\nstatus: ready\ndepends_on: []\n---\n\n## Owns these paths\n- `crates/example`\n\n## Must NOT touch\n- `apps/web`\n",
        ),
    ];
    let first = build_reference_batch(COMMIT, &files, &[], &[]).unwrap();
    let second = build_reference_batch(COMMIT, &files, &[], &[]).unwrap();
    assert_eq!(first, second);
    assert_eq!(first.status(), ReferenceIndexStatus::Complete);
    assert!(first.rows().all(|row| {
        row.derived_from_commit == COMMIT
            && !row.anchor.path.is_empty()
            && row.anchor.line_start > 0
    }));
}

#[test]
fn api_index_resolves_nested_prefix_methods_and_handler_lines() {
    let files = vec![
        ReferenceSourceFile::new(
            "apps/api/src/routes.rs",
            "pub fn router() { Router::new().nest(\"/api/v1\", crate::items::router()) }",
        ),
        ReferenceSourceFile::new(
            "apps/api/src/items.rs",
            "pub fn router() {\n Router::new().route(\"/items/{id}\", get(show).patch(update))\n}\nasync fn show() {}\nasync fn update() {}",
        ),
    ];
    let (rows, edges) = index_api_routes(COMMIT, &files).unwrap();
    let operations = rows
        .iter()
        .map(|row| row.source_ref.as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        operations,
        BTreeSet::from(["GET /api/v1/items/{id}", "PATCH /api/v1/items/{id}"])
    );
    assert_eq!(edges.len(), 2);
    assert!(rows.iter().all(|row| row.anchor.line_start >= 4));
}

#[test]
fn api_index_follows_local_router_builder_with_adjacent_layered_routes() {
    let files = vec![
        ReferenceSourceFile::new(
            "apps/api/src/routes.rs",
            "pub fn router() { Router::new().merge(crate::consent::router()) }",
        ),
        ReferenceSourceFile::new(
            "apps/api/src/consent.rs",
            r#"pub fn router() {
 router_with_exchange(exchange())
}
fn router_with_exchange(exchange: Exchange) {
 Router::new()
  .route("/api/v1/oauth/login/session", post(complete).layer(limit()))
  .route("/api/v1/oauth/login/session/preview", post(preview).layer(limit()))
}
async fn complete() {}
async fn preview() {}"#,
        ),
    ];
    let (rows, _) = index_api_routes(COMMIT, &files).unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row.source_ref.as_str())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "POST /api/v1/oauth/login/session",
            "POST /api/v1/oauth/login/session/preview",
        ])
    );
}

#[test]
fn schema_index_tracks_columns_and_foreign_keys_across_migrations() {
    let files = vec![
        ReferenceSourceFile::new(
            "migrations/0001.sql",
            "create table owners (id text primary key);\ncreate table items (id text primary key, owner_id text references owners(id));",
        ),
        ReferenceSourceFile::new(
            "migrations/0002.sql",
            "alter table items add column title text not null, add constraint items_owner_fkey foreign key (owner_id) references owners(id);",
        ),
    ];
    let (rows, edges) = index_database_schema(COMMIT, &files).unwrap();
    assert!(rows
        .iter()
        .any(|row| row.source_ref == "column:items.title"));
    assert!(rows
        .iter()
        .any(|row| row.source_ref.starts_with("foreign_key:items.owner_id")));
    assert!(edges.iter().any(|edge| {
        edge.edge_kind == "column_foreign_key"
            && edge.from_ref == "column:items.owner_id"
            && edge.to_ref == "column:owners.id"
    }));
}

#[test]
fn schema_index_drops_foreign_keys_removed_by_drop_constraint() {
    // An inline `references` column carries PostgreSQL's default
    // `<table>_<column>_fkey` name; an explicitly named table constraint
    // keeps its declared name. Both must disappear when a later migration
    // drops the constraint while the column itself survives.
    let files = vec![
        ReferenceSourceFile::new(
            "migrations/0001.sql",
            "create table owners (id text primary key);\n\
             create table items (\n\
               id text primary key,\n\
               owner_id text references owners(id),\n\
               editor_id text,\n\
               constraint items_editor_named_fkey foreign key (editor_id) references owners(id)\n\
             );",
        ),
        ReferenceSourceFile::new(
            "migrations/0002.sql",
            "alter table items drop constraint items_owner_id_fkey;\n\
             alter table items drop constraint if exists items_editor_named_fkey;\n\
             alter table items add constraint items_editor_check check (editor_id is null or btrim(editor_id) <> '');",
        ),
    ];
    let (rows, edges) = index_database_schema(COMMIT, &files).unwrap();
    assert!(
        rows.iter()
            .any(|row| row.source_ref == "column:items.owner_id"),
        "the column survives the constraint drop"
    );
    assert!(
        !rows
            .iter()
            .any(|row| row.source_ref.starts_with("foreign_key:items.")),
        "dropped constraints leave no foreign-key rows"
    );
    assert!(!edges
        .iter()
        .any(|edge| edge.edge_kind == "column_foreign_key"));
}

#[test]
fn long_source_excerpt_never_cuts_away_a_trailing_qualification() {
    let text = format!(
        "{} Do not run against a live database.",
        "Synthetic context. ".repeat(40)
    );
    let batch = build_reference_batch(
        &"a".repeat(40),
        &[ReferenceSourceFile::new(
            "docs/decisions/001-safe.md",
            format!("# Safe execution\n\n{text}"),
        )],
        &[],
        &[],
    )
    .unwrap();
    let row = batch
        .rows()
        .find(|r| r.anchor.path == "docs/decisions/001-safe.md")
        .unwrap();
    assert!(row.summary.starts_with("Excerpt omitted:"));
    assert!(!row.summary.contains("Synthetic context."));
}
