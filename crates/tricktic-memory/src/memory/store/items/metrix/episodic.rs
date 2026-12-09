//! Imported episode state is historical evidence, never a capture/job grant.
use super::*;
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Episode {
    sha256: String,
    original: Value,
    processing_authorized: bool,
}
pub(super) fn validate(record: &Record, owner: &str) -> Result<()> {
    let Some(value) = record.extensions.get("metrix_episodic") else {
        return Ok(());
    };
    let episodes: Vec<Episode> = serde_json::from_value(value.clone())?;
    if record.kind != "episodic" || episodes.is_empty() || episodes.len() > 1000 {
        return Err(Error::Invalid);
    }
    let mut seen = BTreeSet::new();
    for episode in episodes {
        let row = &episode.original;
        let id = row["id"]
            .as_str()
            .filter(|v| !v.is_empty() && v.len() <= 256)
            .ok_or(Error::Invalid)?;
        if !hash(&episode.sha256)
            || episode.processing_authorized
            || !seen.insert(id.to_owned())
            || row["memory_item_id"] != record.id
            || row["owner_id"] != owner
            || row["scope_type"] != record.scope_type
            || row["scope_id"] != record.scope_id
        {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn episode_history_keeps_parent_scope_and_cannot_become_processing_authority() {
        let mut record = crate::memory::domain::tests::record();
        record.kind = "episodic".into();
        let row = serde_json::json!({"id":"memevent_fixture", "memory_item_id":record.id,
            "scope_type":record.scope_type,"scope_id":record.scope_id,"owner_id":"owner"});
        let value = serde_json::json!([{"sha256":"a".repeat(64),"original":row,"processing_authorized":false}]);
        record
            .extensions
            .insert("metrix_episodic".into(), value.clone());
        assert!(validate(&record, "owner").is_ok());
        for field in ["owner_id", "scope_id", "memory_item_id"] {
            let mut wrong = value.clone();
            wrong[0]["original"][field] = serde_json::json!("another");
            record.extensions.insert("metrix_episodic".into(), wrong);
            assert!(validate(&record, "owner").is_err());
        }
        let mut active = value.clone();
        active[0]["processing_authorized"] = serde_json::json!(true);
        record.extensions.insert("metrix_episodic".into(), active);
        assert!(validate(&record, "owner").is_err());
        record.extensions.insert(
            "metrix_episodic".into(),
            serde_json::json!([value[0], value[0]]),
        );
        assert!(validate(&record, "owner").is_err());
    }
}
