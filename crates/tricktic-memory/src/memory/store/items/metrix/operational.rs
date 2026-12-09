//! Original operational history is data, never current execution authority.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Original {
    original: Value,
    sha256: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct History {
    relation: String,
    original: Value,
    sha256: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Operational {
    kind: String,
    source: Original,
    history: Vec<History>,
    execution_authorized: bool,
}
fn identifier(row: &Value, field: &str) -> Result<String> {
    row[field]
        .as_str()
        .filter(|v| !v.is_empty() && v.len() <= 256)
        .map(str::to_owned)
        .ok_or(Error::Invalid)
}
pub(super) fn validate(record: &Record, parent: &str, candidate: bool, owner: &str) -> Result<()> {
    let Some(value) = record.extensions.get("metrix_operational") else {
        // Free-text Metrix procedures never had structured steps; they import
        // as plain non-executable memories. Pointers always need a definition.
        let legacy = record.kind == "procedural"
            && record.extensions.get("metrix_legacy_unstructured") == Some(&Value::Bool(true));
        return if legacy || !["pointer", "procedural"].contains(&record.kind.as_str()) {
            Ok(())
        } else {
            Err(Error::Incomplete)
        };
    };
    let source = &value["source"]["original"];
    let (field, other) = if candidate {
        ("memory_candidate_id", "memory_item_id")
    } else {
        ("memory_item_id", "memory_candidate_id")
    };
    if source[field] != parent || !source[other].is_null() {
        return Err(Error::Invalid);
    }
    validate_history(
        value,
        &record.kind,
        &record.scope_type,
        &record.scope_id,
        owner,
    )
}
pub(super) fn validate_standalone(value: &Value, scope: &Scope) -> Result<()> {
    let source = &value["source"]["original"];
    if !source["memory_item_id"].is_null() || !source["memory_candidate_id"].is_null() {
        return Err(Error::Invalid);
    }
    if source["status"] != "expired" || source["metadata_json"]["legacy_orphan"] != true {
        return Err(Error::Invalid);
    }
    validate_history(
        value,
        value["kind"].as_str().ok_or(Error::Invalid)?,
        &scope.scope_type,
        &scope.upstream_project_id,
        &scope.upstream_owner_id,
    )
}
fn validate_history(
    value: &Value,
    kind: &str,
    scope_type: &str,
    scope_id: &str,
    owner: &str,
) -> Result<()> {
    let h: Operational = serde_json::from_value(value.clone())?;
    let source = &h.source.original;
    let id = identifier(source, "id")?;
    if h.kind != kind
        || !["pointer", "procedural"].contains(&h.kind.as_str())
        || h.execution_authorized
        || !hash(&h.source.sha256)
        || h.history.len() > 1000
        || source["owner_id"] != owner
        || source["scope_type"] != scope_type
        || source["scope_id"] != scope_id
    {
        return Err(Error::Invalid);
    }
    let mut seen = BTreeSet::new();
    let mut revisions = BTreeMap::new();
    let mut procedures = BTreeMap::new();
    for row in &h.history {
        let key = identifier(&row.original, "id")?;
        if !hash(&row.sha256)
            || row.original["owner_id"] != owner
            || !seen.insert((row.relation.clone(), key.clone()))
        {
            return Err(Error::Invalid);
        }
        match (h.kind.as_str(), row.relation.as_str()) {
            ("pointer", "memory_pointer_revisions") => {
                if row.original["pointer_id"] != id {
                    return Err(Error::Invalid);
                }
                revisions.insert(key, &row.original);
            }
            ("pointer", "memory_pointer_validations") => {
                if row.original["pointer_id"] != id {
                    return Err(Error::Invalid);
                }
            }
            ("procedural", "memory_procedure_outcomes") => {
                if row.original["procedure_id"] != id {
                    return Err(Error::Invalid);
                }
            }
            ("procedural", "memory_procedures") => {
                if row.original["scope_type"] != scope_type
                    || row.original["scope_id"] != scope_id
                    || key == id
                {
                    return Err(Error::Invalid);
                }
                procedures.insert(key, &row.original);
            }
            _ => return Err(Error::Invalid),
        }
    }
    if h.kind == "procedural" {
        let mut cursor = source;
        let mut visited = BTreeSet::new();
        while !cursor["predecessor_procedure_id"].is_null() {
            let key = identifier(cursor, "predecessor_procedure_id")?;
            if !visited.insert(key.clone()) {
                return Err(Error::Invalid);
            }
            cursor = procedures.get(&key).ok_or(Error::Incomplete)?;
        }
        if visited.len() != procedures.len() {
            return Err(Error::Invalid);
        }
    }
    if h.kind == "pointer" {
        if !source["current_revision_id"].is_null() {
            let current = revisions
                .get(&identifier(source, "current_revision_id")?)
                .ok_or(Error::Incomplete)?;
            for field in [
                "resolver_kind",
                "resolver_target_id",
                "paths_json",
                "object_refs_json",
            ] {
                if source[field] != current[field] {
                    return Err(Error::Conflict);
                }
            }
        }
        for key in revisions.keys() {
            let mut cursor = Some(key.clone());
            let mut visited = BTreeSet::new();
            while let Some(key) = cursor {
                if !visited.insert(key.clone()) {
                    return Err(Error::Invalid);
                }
                let row = revisions.get(&key).ok_or(Error::Incomplete)?;
                cursor = if row["predecessor_revision_id"].is_null() {
                    None
                } else {
                    Some(identifier(row, "predecessor_revision_id")?)
                };
            }
        }
        for row in &h.history {
            if row.relation == "memory_pointer_validations"
                && !revisions.contains_key(&identifier(&row.original, "pointer_revision_id")?)
            {
                return Err(Error::Incomplete);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn operational_import_refuses_claimed_execution_and_cross_owner_history() {
        let mut record = crate::memory::domain::tests::record();
        record.kind = "procedural".into();
        let mut value = serde_json::json!({"kind":"procedural","execution_authorized":false,
        "source":{"sha256":"b".repeat(64),"original":{"id":"procedure","owner_id":"owner",
        "scope_type":record.scope_type,"scope_id":record.scope_id,"memory_item_id":record.id}},
        "history":[{"relation":"memory_procedure_outcomes","sha256":"c".repeat(64),
        "original":{"id":"outcome","owner_id":"owner","procedure_id":"procedure"}}]});
        record
            .extensions
            .insert("metrix_operational".into(), value.clone());
        let validate = |r: &Record| super::validate(r, &r.id, false, "owner");
        assert!(validate(&record).is_ok());
        value["execution_authorized"] = serde_json::json!(true);
        record
            .extensions
            .insert("metrix_operational".into(), value.clone());
        assert_eq!(validate(&record), Err(Error::Invalid));
        value["execution_authorized"] = serde_json::json!(false);
        value["history"][0]["original"]["owner_id"] = serde_json::json!("other-owner");
        record.extensions.insert("metrix_operational".into(), value);
        assert_eq!(validate(&record), Err(Error::Invalid));
    }
}
