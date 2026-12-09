use super::{dump, webdav};

#[test]
fn offsite_addresses_follow_the_screens_rules() {
    let ok = webdav::validate(
        "https://cloud.example/remote.php/dav/files/owner",
        "memory/backups",
        false,
    )
    .unwrap();
    assert_eq!(
        ok.as_str(),
        "https://cloud.example/remote.php/dav/files/owner/memory/backups/"
    );
    for (url, path) in [
        ("http://cloud.example/dav", "backups"),
        ("https://user:pass@cloud.example/dav", "backups"),
        ("https://cloud.example/dav?x=1", "backups"),
        ("https://cloud.example/dav#x", "backups"),
        ("https://cloud.example/dav", ""),
        ("https://cloud.example/dav", "a/../b"),
        ("not a url", "backups"),
    ] {
        assert!(webdav::validate(url, path, false).is_err(), "{url} {path}");
    }
    // Plain HTTP only for a test server on loopback, and only when allowed.
    assert!(webdav::validate("http://127.0.0.1:9/dav", "b", true).is_ok());
    assert!(webdav::validate("http://cloud.example/dav", "b", true).is_err());
    assert!(webdav::validate("http://127.0.0.1:9/dav", "b", false).is_err());
}

#[test]
fn database_credentials_go_only_to_libpq_variables() {
    let env = dump::env_for_tests(
        "postgres://backup%40role:p%40ss@db.internal:6543/memory?sslmode=require",
    )
    .unwrap();
    let get = |k: &str| {
        env.iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(get("PGHOST"), Some("db.internal"));
    assert_eq!(get("PGPORT"), Some("6543"));
    assert_eq!(get("PGDATABASE"), Some("memory"));
    assert_eq!(get("PGUSER"), Some("backup@role"));
    assert_eq!(get("PGPASSWORD"), Some("p@ss"));
    assert_eq!(get("PGSSLMODE"), Some("require"));
    assert!(get("PGOPTIONS")
        .unwrap()
        .contains("default_transaction_read_only=on"));
    for bad in [
        "mysql://db/memory",
        "postgres://db.internal/",
        "postgres://db.internal/memory?options=-c%20x",
    ] {
        assert!(dump::env_for_tests(bad).is_err(), "{bad}");
    }
}

#[test]
fn only_the_scripts_archive_names_are_touched() {
    assert!(dump::valid_archive_name(
        "memory-20261014T030000Z-aec7d6ff769f41e798f15df3aa1d71a1.dump"
    ));
    for bad in [
        "memory-20261014T030000Z-aec7d6ff769f41e798f15df3aa1d71a1.json",
        "../memory-20261014T030000Z-aec7d6ff769f41e798f15df3aa1d71a1.dump",
        "memory-2026-aec7.dump",
        "other.dump",
    ] {
        assert!(!dump::valid_archive_name(bad), "{bad}");
    }
}
