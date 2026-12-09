use super::*;
pub fn index_api_routes(commit: &str, files: &[ReferenceSourceFile]) -> IndexResult {
    validate_commit(commit)?;
    let file_map = files
        .iter()
        .filter(|file| {
            (file.path.starts_with("apps/api/src/")
                || file.path.starts_with("crates/remote-session-server/src/")
                || file.path.starts_with("crates/tricktic-memory/src/"))
                && file.path.ends_with(".rs")
        })
        .map(|file| (file.path.clone(), file.content.as_str()))
        .collect::<BTreeMap<_, _>>();
    let entry = if file_map.contains_key("crates/tricktic-memory/src/memory/service/mod.rs") {
        "crates/tricktic-memory/src/memory/service/mod.rs"
    } else if file_map.contains_key("crates/remote-session-server/src/routes.rs") {
        "crates/remote-session-server/src/routes.rs"
    } else {
        "apps/api/src/routes.rs"
    };
    if !file_map.contains_key(entry) {
        return Err(ReferenceIndexError(
            "apps/api/src/routes.rs is unavailable".to_string(),
        ));
    }

    let mut discovered = Vec::new();
    let mut visited = BTreeSet::new();
    walk_router(
        entry,
        "",
        "router",
        &file_map,
        &mut visited,
        &mut discovered,
    );
    discovered.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then(left.method.cmp(&right.method))
            .then(left.handler.cmp(&right.handler))
    });
    discovered.dedup_by(|left, right| {
        left.path == right.path && left.method == right.method && left.handler == right.handler
    });
    if discovered.is_empty() {
        return Err(ReferenceIndexError(
            "no mounted Axum routes were derived".to_string(),
        ));
    }

    let mut rows = Vec::new();
    let mut edges = Vec::new();
    for route in discovered {
        let source_ref = format!("{} {}", route.method, route.path);
        let handler_ref = format!("handler:{}::{}", route.handler_file, route.handler);
        let anchor = ReferenceAnchor::new(
            &route.handler_file,
            route.handler_line.unwrap_or(route.route_line),
            route.handler_line.unwrap_or(route.route_line),
        );
        rows.push(make_row(
            ReferenceIndexKind::Api,
            ReferenceSourceKind::ApiRoute,
            RowProvenance::new(&source_ref, commit, commit, anchor.clone()),
            &source_ref,
            &format!(
                "{} {} is handled by {}.",
                route.method, route.path, route.handler
            ),
            json!({
                "method": route.method,
                "path": route.path,
                "handler": route.handler,
                "handler_file": route.handler_file,
                "handler_line": route.handler_line,
                "route_file": route.route_file,
                "route_line": route.route_line,
            }),
        ));
        edges.push(make_edge(
            ReferenceIndexKind::Api,
            "route_handled_by",
            &source_ref,
            &handler_ref,
            commit,
            anchor,
            json!({}),
        ));
    }
    Ok((rows, edges))
}

#[derive(Debug, Clone)]
pub(super) struct ApiRouteRecord {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) handler: String,
    pub(super) handler_file: String,
    pub(super) handler_line: Option<usize>,
    pub(super) route_file: String,
    pub(super) route_line: usize,
}

pub(super) fn walk_router(
    file_path: &str,
    prefix: &str,
    function_name: &str,
    files: &BTreeMap<String, &str>,
    visited: &mut BTreeSet<(String, String, String)>,
    output: &mut Vec<ApiRouteRecord>,
) {
    if !visited.insert((
        file_path.to_string(),
        prefix.to_string(),
        function_name.to_string(),
    )) {
        return;
    }
    let Some(content) = files.get(file_path).copied() else {
        return;
    };
    let Some((body_offset, body)) = function_body(content, function_name) else {
        return;
    };

    for call in find_method_calls(body, ".route") {
        let Some(path) = first_string_literal(call.arguments) else {
            continue;
        };
        let full_path = join_route(prefix, &path);
        let Some(comma) = top_level_comma(call.arguments) else {
            continue;
        };
        let route_expression = &call.arguments[comma + 1..];
        let route_line = line_number(content, body_offset + call.start);
        for (method, handler) in route_methods(route_expression) {
            let handler_line = handler_definition_line(content, &handler);
            output.push(ApiRouteRecord {
                method,
                path: full_path.clone(),
                handler,
                handler_file: file_path.to_string(),
                handler_line,
                route_file: file_path.to_string(),
                route_line,
            });
        }
    }

    for call in find_method_calls(body, ".nest") {
        let Some(nested_prefix) = first_string_literal(call.arguments) else {
            continue;
        };
        let Some(comma) = top_level_comma(call.arguments) else {
            continue;
        };
        let target = call.arguments[comma + 1..].trim();
        if let Some(target_file) = resolve_router_target(file_path, content, target, files) {
            walk_router(
                &target_file,
                &join_route(prefix, &nested_prefix),
                "router",
                files,
                visited,
                output,
            );
        }
    }
    for call in find_method_calls(body, ".merge") {
        if let Some(target_file) = resolve_router_target(file_path, content, call.arguments, files)
        {
            walk_router(&target_file, prefix, "router", files, visited, output);
        }
    }

    for helper in local_router_helper_calls(body) {
        walk_router(file_path, prefix, &helper, files, visited, output);
    }
}

#[derive(Debug)]
pub(super) struct MethodCall<'a> {
    pub(super) start: usize,
    pub(super) arguments: &'a str,
}

pub(super) fn find_method_calls<'a>(input: &'a str, method: &str) -> Vec<MethodCall<'a>> {
    let mut calls = Vec::new();
    let mut cursor = 0;
    while let Some(relative) = input[cursor..].find(method) {
        let start = cursor + relative;
        let mut open = start + method.len();
        while input
            .as_bytes()
            .get(open)
            .is_some_and(u8::is_ascii_whitespace)
        {
            open += 1;
        }
        if input.as_bytes().get(open) != Some(&b'(') {
            cursor = open;
            continue;
        }
        if let Some(close) = matching_delimiter(input, open, b'(', b')') {
            calls.push(MethodCall {
                start,
                arguments: &input[open + 1..close],
            });
            cursor = close + 1;
        } else {
            break;
        }
    }
    calls
}

pub(super) fn function_body<'a>(content: &'a str, name: &str) -> Option<(usize, &'a str)> {
    let needle = format!("fn {name}");
    let mut cursor = 0;
    while let Some(relative) = content[cursor..].find(&needle) {
        let start = cursor + relative;
        let name_end = start + needle.len();
        if content
            .as_bytes()
            .get(name_end)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        {
            cursor = name_end;
            continue;
        }
        let open = content[start..].find('{')? + start;
        let close = matching_delimiter(content, open, b'{', b'}')?;
        return Some((open + 1, &content[open + 1..close]));
    }
    None
}

pub(super) fn local_router_helper_calls(input: &str) -> BTreeSet<String> {
    let mut helpers = BTreeSet::new();
    let mut cursor = 0;
    while let Some(relative) = input[cursor..].find("router_") {
        let start = cursor + relative;
        let before = input.as_bytes().get(start.wrapping_sub(1)).copied();
        if before.is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b':') {
            cursor = start + "router_".len();
            continue;
        }
        let mut end = start + "router_".len();
        while input
            .as_bytes()
            .get(end)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        {
            end += 1;
        }
        let mut open = end;
        while input
            .as_bytes()
            .get(open)
            .is_some_and(u8::is_ascii_whitespace)
        {
            open += 1;
        }
        if input.as_bytes().get(open) == Some(&b'(') {
            helpers.insert(input[start..end].to_string());
        }
        cursor = end;
    }
    helpers
}

pub(super) fn route_methods(expression: &str) -> Vec<(String, String)> {
    const METHODS: [(&str, &str); 8] = [
        ("get", "GET"),
        ("post", "POST"),
        ("put", "PUT"),
        ("patch", "PATCH"),
        ("delete", "DELETE"),
        ("head", "HEAD"),
        ("options", "OPTIONS"),
        ("trace", "TRACE"),
    ];
    let mut found = Vec::new();
    for (name, method) in METHODS {
        let needle = format!("{name}(");
        let mut cursor = 0;
        while let Some(relative) = expression[cursor..].find(&needle) {
            let start = cursor + relative;
            let before = expression[..start].chars().next_back();
            if before.is_some_and(|character| character.is_ascii_alphanumeric() || character == '_')
            {
                cursor = start + needle.len();
                continue;
            }
            let open = start + name.len();
            let Some(close) = matching_delimiter(expression, open, b'(', b')') else {
                break;
            };
            let arguments = expression[open + 1..close].trim();
            let handler = arguments
                .split(|character: char| character == ',' || character.is_whitespace())
                .next()
                .unwrap_or("")
                .trim_matches('&')
                .trim();
            if !handler.is_empty() {
                found.push((method.to_string(), handler.to_string()));
            }
            cursor = close + 1;
        }
    }
    found.sort();
    found
}

pub(super) fn resolve_router_target(
    current_path: &str,
    current_content: &str,
    target: &str,
    files: &BTreeMap<String, &str>,
) -> Option<String> {
    let target = target.trim();
    let router_at = target.find("::router")?;
    let module_expression = target[..router_at].trim().trim_start_matches('&').trim();
    let module = module_expression.rsplit("::").next()?;
    if module_expression.starts_with("crate::") {
        return existing_path(
            files,
            &[
                format!("apps/api/src/{module}.rs"),
                format!("crates/remote-session-server/src/{module}.rs"),
                format!("crates/tricktic-memory/src/{module}.rs"),
                format!("apps/api/src/{module}/mod.rs"),
                format!("crates/remote-session-server/src/{module}/mod.rs"),
                format!("crates/tricktic-memory/src/{module}/mod.rs"),
            ],
        );
    }

    if let Some(path) = path_attribute_for_module(current_content, module) {
        let directory = current_path
            .rsplit_once('/')
            .map(|(dir, _)| dir)
            .unwrap_or("");
        return existing_path(files, &[format!("{directory}/{path}")]);
    }
    let directory = current_path
        .rsplit_once('/')
        .map(|(dir, _)| dir)
        .unwrap_or("");
    let stem = current_path
        .rsplit_once('/')
        .map(|(_, file)| file)
        .unwrap_or(current_path)
        .trim_end_matches(".rs");
    let mut candidates = vec![
        format!("{directory}/{module}.rs"),
        format!("{directory}/{module}/mod.rs"),
    ];
    if stem != "mod" {
        candidates.insert(0, format!("{directory}/{stem}/{module}.rs"));
    }
    existing_path(files, &candidates)
}

pub(super) fn path_attribute_for_module(content: &str, module: &str) -> Option<String> {
    let module_marker = format!("mod {module};");
    let module_position = content.find(&module_marker)?;
    let before = &content[..module_position];
    let attribute_start = before.rfind("#[path")?;
    if before[attribute_start..].lines().count() > 3 {
        return None;
    }
    first_string_literal(&before[attribute_start..])
}

pub(super) fn existing_path(
    files: &BTreeMap<String, &str>,
    candidates: &[String],
) -> Option<String> {
    candidates
        .iter()
        .find(|path| files.contains_key(*path))
        .cloned()
}

pub(super) fn handler_definition_line(content: &str, handler: &str) -> Option<usize> {
    let name = handler.rsplit("::").next()?.trim();
    [format!("async fn {name}"), format!("fn {name}")]
        .iter()
        .find_map(|needle| line_of(content, needle))
}

pub fn openapi_operations(
    content: &str,
) -> Result<BTreeSet<(String, String)>, ReferenceIndexError> {
    let document = serde_json::from_str::<Value>(content)
        .map_err(|error| ReferenceIndexError(format!("invalid OpenAPI JSON: {error}")))?;
    let mut operations = BTreeSet::new();
    let Some(paths) = document.get("paths").and_then(Value::as_object) else {
        return Err(ReferenceIndexError(
            "OpenAPI paths are unavailable".to_string(),
        ));
    };
    for (path, item) in paths {
        let Some(item) = item.as_object() else {
            continue;
        };
        for method in [
            "get", "post", "put", "patch", "delete", "head", "options", "trace",
        ] {
            if item.contains_key(method) {
                operations.insert((method.to_ascii_uppercase(), path.clone()));
            }
        }
    }
    Ok(operations)
}
