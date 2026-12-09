//! Deployment-managed scope ceiling; malformed configuration disables all scopes.
use super::*;
use std::collections::BTreeSet;

pub(super) fn bindings(value: Option<&str>) -> BTreeSet<Uuid> {
    let Some(value) = value else {
        return BTreeSet::new();
    };
    let entries: Vec<_> = value.split(',').collect();
    if entries.len() > 16 {
        return BTreeSet::new();
    }
    entries
        .into_iter()
        .map(|entry| {
            let id = Uuid::parse_str(entry.trim()).ok()?;
            (!id.is_nil()).then_some(id)
        })
        .collect::<Option<BTreeSet<_>>>()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_recall_activation_fails_closed() {
        let id = Uuid::new_v4();
        for value in [
            None,
            Some(""),
            Some("*"),
            Some("00000000-0000-0000-0000-000000000000"),
        ] {
            assert!(bindings(value).is_empty());
        }
        assert_eq!(bindings(Some(&format!(" {id} "))), BTreeSet::from([id]));
        assert!(bindings(Some(&format!("{id},invalid"))).is_empty());
        assert!(bindings(Some(&format!("{id},"))).is_empty());
        assert!(bindings(Some(&vec![id.to_string(); 17].join(","))).is_empty());
    }
}
