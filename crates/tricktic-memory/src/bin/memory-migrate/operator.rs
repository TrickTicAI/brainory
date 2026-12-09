//! Private operator configuration for an explicitly inactive import process.
//! No token, arbitrary request DTO or completed rehearsal substitutes for the
//! exact independent source/plan pins and database/operator checks.
use super::*;
use memory_protocol::Uuid;
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use tricktic_memory::memory::{
    control_plane::cutover_roster::{Head, Identity, Root},
    store::items::metrix::operator::{ClosedImport, ImportAuthority, ImportPins},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    contract: String,
    roster_root: PathBuf,
    identity: Identity,
    head: Head,
    database_role: String,
    grant_id: Uuid,
    archive_manifest: PathBuf,
    archive_manifest_sha256: String,
    inventory_sha256: String,
    #[serde(default)]
    source_snapshot_sha256: Option<String>,
    snapshot_id: Uuid,
    #[serde(deserialize_with = "distinct_pins")]
    plans: BTreeMap<String, String>,
    native_plan_files: Vec<PathBuf>,
}

pub(super) fn load(pool: sqlx::PgPool) -> Result<ItemStore> {
    let path = std::env::var_os("TRICKTIC_MEMORY_IMPORT_PROFILE")
        .ok_or_else(|| anyhow!("operator import profile required"))?;
    let uid: u32 = std::env::var("TRICKTIC_MEMORY_ROSTER_OPERATOR_UID")
        .ok()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| anyhow!("operator identity required"))?;
    let profile: Profile =
        serde_json::from_slice(&Root::read_operator_configuration(Path::new(&path), uid)?)?;
    if profile.contract != "tricktic.memory.closed_import.v1"
        || !matches!(profile.native_plan_files.len(), 4 | 7)
    {
        bail!("unsupported operator import profile");
    }
    let root = Arc::new(Root::open(&profile.roster_root, uid, profile.head.root_id)?);
    let archive = Root::read_operator_import_input(&profile.archive_manifest, uid)?;
    let plans = profile
        .native_plan_files
        .iter()
        .map(|path| {
            let bytes = Root::read_operator_import_input(path, uid)?;
            serde_json::from_slice(&bytes).map_err(anyhow::Error::from)
        })
        .collect::<Result<Vec<serde_json::Value>>>()?;
    let import = ClosedImport::new(
        ImportAuthority {
            root,
            identity: profile.identity,
            head: profile.head,
            database_role: profile.database_role,
            grant_id: profile.grant_id,
        },
        ImportPins {
            archive_manifest_sha256: profile.archive_manifest_sha256,
            inventory_sha256: profile.inventory_sha256,
            source_snapshot_sha256: profile.source_snapshot_sha256,
            snapshot_id: profile.snapshot_id,
            plans: profile.plans,
        },
        &archive,
        plans,
    )?;
    Ok(ItemStore::closed_import(pool, import))
}

// Duplicate keys are ambiguous even when their values match. A regular serde
// BTreeMap would silently replace the independently configured earlier pin.
fn distinct_pins<'de, D>(deserializer: D) -> std::result::Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct Pins;
    impl<'de> serde::de::Visitor<'de> for Pins {
        type Value = BTreeMap<String, String>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("distinct native plan digest entries")
        }
        fn visit_map<M>(self, mut map: M) -> std::result::Result<Self::Value, M::Error>
        where
            M: serde::de::MapAccess<'de>,
        {
            let mut pins = BTreeMap::new();
            while let Some((contract, digest)) = map.next_entry::<String, String>()? {
                if pins.insert(contract, digest).is_some() {
                    return Err(serde::de::Error::custom("duplicate native plan pin"));
                }
            }
            Ok(pins)
        }
    }
    deserializer.deserialize_map(Pins)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(pins: &str) -> String {
        let id = "00000000-0000-0000-0000-000000000001";
        serde_json::json!({
            "contract":"tricktic.memory.closed_import.v1",
            "roster_root":"/unused-private-import-fixture",
            "identity":{
                "installation_id":id,"authority_id":id,"authority_epoch":1,
                "tenant_id":id,"binding_id":id,"binding_revision":1,
                "origin":"https://memory.invalid/"
            },
            "head":{"root_id":id,"revision":1,"manifest_sha256":"a".repeat(64),"publication_id":id},
            "database_role":"unused_fixture_operator","grant_id":id,
            "archive_manifest":"/unused-private-import-fixture/archive.json",
            "archive_manifest_sha256":"b".repeat(64),"inventory_sha256":"c".repeat(64),
            "snapshot_id":id,"plans":"PINS_OBJECT","native_plan_files":[]
        })
        .to_string()
        .replace("\"PINS_OBJECT\"", pins)
    }

    #[test]
    fn import_profile_rejects_equal_and_conflicting_duplicate_plan_pins() {
        for pins in [
            r#"{"tricktic.memory.metrix_items.v2":"first","tricktic.memory.metrix_items.v2":"first"}"#,
            r#"{"tricktic.memory.metrix_items.v2":"first","tricktic.memory.metrix_items.v2":"second"}"#,
        ] {
            assert!(serde_json::from_str::<Profile>(&profile(pins)).is_err());
        }
        // This proves the regression goes through Profile's field annotation,
        // not just a standalone map parser that the actual loader could omit.
        let parsed: Profile = serde_json::from_str(&profile(
            r#"{"tricktic.memory.metrix_items.v2":"first","tricktic.memory.metrix_candidates.v1":"second"}"#,
        )).unwrap();
        assert!(parsed.source_snapshot_sha256.is_none());
        assert_eq!(parsed.plans.len(), 2);
        assert_eq!(parsed.plans["tricktic.memory.metrix_items.v2"], "first");
        assert_eq!(
            parsed.plans["tricktic.memory.metrix_candidates.v1"],
            "second"
        );
    }
}
