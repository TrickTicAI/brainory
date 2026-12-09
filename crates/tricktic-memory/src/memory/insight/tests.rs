//! EX-67: cursor, filter and reason-code rules, without a database. The
//! projections themselves are tested through the adapter in
//! `service::insight_tests` and on recall in `retrieval::tests::quality`.
use super::*;

fn filters(query: &str) -> Result<Filters> {
    Filters::parse(&params(
        Some(query),
        &[
            "limit",
            "cursor",
            "snapshot_revision",
            "purpose",
            "session_id",
            "run_id",
            "since",
            "until",
        ],
    )?)
}

#[test]
fn cursors_round_trip_and_reject_anything_else() {
    let snapshot = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
    let cursor = Cursor {
        snapshot,
        at: snapshot - time::Duration::microseconds(1),
        id: Uuid::new_v4(),
        ordinal: 3,
    };
    assert_eq!(Cursor::decode(&cursor.encode()).unwrap(), cursor);
    for bad in [
        "",
        "v2.1.1.00000000000000000000000000000000.0",
        "v1.1.2.00000000000000000000000000000000.0",
        "v1.2.1.not-a-uuid.0",
        "v1.2.1.00000000000000000000000000000000.-1",
        "v1.2.1.00000000000000000000000000000000",
    ] {
        assert!(Cursor::decode(bad).is_err(), "{bad}");
    }
}

#[test]
fn filters_are_checked_and_unknown_ids_match_nothing() {
    let f = filters("").unwrap();
    assert_eq!(f.limit, PAGE_LIMIT);
    assert!(!f.matches_nothing);
    assert!(filters("run_id=abc").unwrap().matches_nothing);
    assert!(filters(&format!("session_id={}", Uuid::new_v4()))
        .unwrap()
        .session
        .is_some());
    for bad in [
        "limit=0",
        "limit=51",
        "purpose=all",
        "since=2026-10-14T00:00:00Z&until=2026-10-13T00:00:00Z",
        "since=today",
        "other=1",
        "limit=1&limit=2",
    ] {
        assert!(filters(bad).is_err(), "{bad}");
    }
    // A cursor from another listing's snapshot is stale, not silently mixed.
    let snapshot = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
    let cursor = Cursor {
        snapshot,
        at: snapshot,
        id: Uuid::new_v4(),
        ordinal: 0,
    };
    assert_eq!(
        filters(&format!("cursor={}&snapshot_revision=1", cursor.encode()))
            .err()
            .unwrap(),
        Error::Expired
    );
    let f = filters(&format!("cursor={}", cursor.encode())).unwrap();
    assert!(f.high_water(snapshot - time::Duration::seconds(1)).is_err());
    assert_eq!(
        f.high_water(snapshot + time::Duration::seconds(1)).unwrap(),
        snapshot
    );
}

#[test]
fn only_reason_codes_are_shown() {
    assert_eq!(reason_code("unscored"), Some("unscored"));
    assert_eq!(
        reason_code("distill_quality_score_below_noise_floor"),
        Some("distill_quality_score_below_noise_floor")
    );
    assert_eq!(reason_code("The model said to replace it"), None);
    assert_eq!(reason_code(""), None);
    assert_eq!(reason_code(&"a".repeat(81)), None);
}
