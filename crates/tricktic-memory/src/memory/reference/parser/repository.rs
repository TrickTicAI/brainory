use super::*;
pub fn index_repository_modules(
    commit: &str,
    files: &[ReferenceSourceFile],
    boards: &[BoardReferenceRecord],
) -> IndexResult {
    validate_commit(commit)?;
    let mut modules = Vec::<ModuleRecord>::new();
    for file in files {
        if file.path == "Cargo.toml" || file.path.ends_with("/Cargo.toml") {
            if let Some((name, line)) = cargo_package_name(&file.content) {
                modules.push(ModuleRecord {
                    name,
                    root: file.path.trim_end_matches("/Cargo.toml").to_string(),
                    manifest: file.path.clone(),
                    manifest_line: line,
                    workspace_kind: "cargo".to_string(),
                    imports: cargo_dependencies(&file.content),
                });
            }
        } else if file.path == "package.json" || file.path.ends_with("/package.json") {
            if let Ok(value) = serde_json::from_str::<Value>(&file.content) {
                if let Some(name) = value.get("name").and_then(Value::as_str) {
                    let root = file.path.trim_end_matches("/package.json").to_string();
                    if !root.is_empty() {
                        let mut imports = BTreeSet::new();
                        for field in ["dependencies", "devDependencies", "peerDependencies"] {
                            if let Some(object) = value.get(field).and_then(Value::as_object) {
                                imports.extend(
                                    object
                                        .keys()
                                        .filter(|name| {
                                            name.starts_with("@metrix/")
                                                || name.starts_with("@remote-session/")
                                        })
                                        .cloned(),
                                );
                            }
                        }
                        modules.push(ModuleRecord {
                            name: name.to_string(),
                            root,
                            manifest: file.path.clone(),
                            manifest_line: line_of(&file.content, &format!("\"{name}\""))
                                .unwrap_or(1),
                            workspace_kind: "pnpm".to_string(),
                            imports: imports.into_iter().collect(),
                        });
                    }
                }
            }
        }
    }
    if modules.is_empty() {
        return Err(ReferenceIndexError(
            "repository manifests are unavailable".to_string(),
        ));
    }
    modules.sort_by(|left, right| left.root.cmp(&right.root).then(left.name.cmp(&right.name)));

    let package_refs = modules
        .iter()
        .map(|module| (module.name.clone(), format!("module:{}", module.root)))
        .collect::<BTreeMap<_, _>>();
    let mut rows = Vec::new();
    let mut edges = Vec::new();
    for module in &modules {
        let source_ref = format!("module:{}", module.root);
        let owners = boards
            .iter()
            .filter(|board| {
                board
                    .owned_paths
                    .iter()
                    .any(|owned| path_scope_matches(owned, &module.root))
            })
            .map(|board| board.unit_id.clone())
            .collect::<Vec<_>>();
        let file_count = files
            .iter()
            .filter(|file| {
                file.path == module.root || file.path.starts_with(&format!("{}/", module.root))
            })
            .count();
        rows.push(make_row(
            ReferenceIndexKind::Repository,
            ReferenceSourceKind::Module,
            RowProvenance::new(
                &source_ref,
                commit,
                commit,
                ReferenceAnchor::new(&module.manifest, module.manifest_line, module.manifest_line),
            ),
            &module.name,
            &format!(
                "{} workspace module rooted at {}.",
                module.workspace_kind, module.root
            ),
            json!({
                "module_root": module.root,
                "workspace_kind": module.workspace_kind,
                "workspace_member": true,
                "file_count": file_count,
                "owner_units": owners,
            }),
        ));
        for imported in &module.imports {
            if let Some(target) = package_refs.get(imported) {
                edges.push(make_edge(
                    ReferenceIndexKind::Repository,
                    "module_imports",
                    &source_ref,
                    target,
                    commit,
                    ReferenceAnchor::new(
                        &module.manifest,
                        module.manifest_line,
                        module.manifest_line,
                    ),
                    json!({"dependency": imported}),
                ));
            }
        }
        for owner in boards.iter().filter(|board| {
            board
                .owned_paths
                .iter()
                .any(|owned| path_scope_matches(owned, &module.root))
        }) {
            edges.push(make_edge(
                ReferenceIndexKind::Repository,
                "module_owned_by",
                &source_ref,
                &format!("board_unit:{}", owner.unit_id),
                commit,
                owner.anchor.clone(),
                json!({}),
            ));
        }
    }
    Ok((rows, edges))
}

#[derive(Debug)]
pub(super) struct ModuleRecord {
    pub(super) name: String,
    pub(super) root: String,
    pub(super) manifest: String,
    pub(super) manifest_line: usize,
    pub(super) workspace_kind: String,
    pub(super) imports: Vec<String>,
}

pub(super) fn cargo_package_name(content: &str) -> Option<(String, usize)> {
    let mut in_package = false;
    for (index, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_package = trimmed == "[package]";
            continue;
        }
        if in_package && trimmed.starts_with("name") {
            let value = trimmed.split_once('=')?.1.trim().trim_matches('"');
            if !value.is_empty() {
                return Some((value.to_string(), index + 1));
            }
        }
    }
    None
}

pub(super) fn cargo_dependencies(content: &str) -> Vec<String> {
    let mut in_dependencies = false;
    let mut dependencies = BTreeSet::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_dependencies = matches!(
                trimmed,
                "[dependencies]" | "[dev-dependencies]" | "[build-dependencies]"
            );
            continue;
        }
        if !in_dependencies || trimmed.starts_with('#') {
            continue;
        }
        if let Some((name, _)) = trimmed.split_once('=') {
            let name = name.trim();
            // Only dependencies resolving to a manifest in this admitted snapshot
            // become edges; package naming is not repository identity.
            dependencies.insert(name.to_string());
        }
    }
    dependencies.into_iter().collect()
}
