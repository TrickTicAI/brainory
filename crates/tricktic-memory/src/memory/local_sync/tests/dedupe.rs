use super::*;
use crate::memory::retrieval::automatic::fingerprint;

const INSTRUCTION: &str = "Run scripts/dev/validate.sh before every pull request.";
const REMEMBERED: &str = "Deploys run from the release checkout at /srv/memory/release.";

fn dedupe() -> Option<Dedupe> {
    Some(Dedupe {
        instruction_fingerprints: vec![fingerprint(INSTRUCTION).unwrap()],
    })
}

async fn deduped(f: &Fixture, root: Uuid, name: &str, content: &str, review: bool) -> Input {
    Input {
        dedupe: dedupe(),
        ..input(f, root, name, Some(file(content)), review).await
    }
}

/// An agent-saved memory: same binding, `normal` sensitivity and no local
/// source, unlike a twin.
async fn remembered(f: &Fixture, template: &str, content: &str) -> String {
    let mut a = f
        .local
        .store
        .access(&f.scope, &f.fence, "memory.manage_content", true)
        .await
        .unwrap();
    let stored = a.stored(template).await.unwrap();
    let mut v = a.hydrate(stored).await.unwrap();
    let id = format!("mem_{}", Uuid::new_v4());
    v.record.id = id.clone();
    v.record.lineage_id = Uuid::new_v4();
    v.record.content = content.into();
    v.record.sensitivity = "normal".into();
    v.record.metadata = json!({});
    v.sources = vec![Source {
        id: format!("memsrc_{}", Uuid::new_v4()),
        incarnation_id: Uuid::new_v4(),
        source_type: "mcp".into(),
        source_id: "fixture-remember".into(),
        trust_tier: "owner".into(),
        source_authority: "owner".into(),
        excerpt_ref: None,
        evidence_note: None,
        metadata: json!({}),
        created_at: v.record.created_at.clone(),
        extensions: Default::default(),
    }];
    a.insert(&v).await.unwrap();
    a.commit().await.unwrap();
    id
}

async fn twin_of(f: &Fixture, receipt: &Receipt) -> Option<String> {
    sqlx::query_scalar("SELECT item_id FROM memory_local_sources WHERE id=$1")
        .bind(receipt.source_id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn import_skips_notes_the_agent_already_sees_and_reruns_the_same_way() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let root = register(&f, observation(&f)).await;
    // (c) A distinct note is still created, with its local provenance.
    let distinct = review(
        &f,
        deduped(
            &f,
            root,
            "distinct.md",
            "The CI host caps Rust builds at four jobs.",
            true,
        )
        .await,
        "distinct",
    )
    .await;
    assert_eq!(distinct.disposition, "created");
    let twin = distinct.item_id.clone().unwrap();
    let payload: Value = sqlx::query_scalar("SELECT payload FROM memory_item_versions WHERE id=$1")
        .bind(&twin)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        payload["metadata"]["local_sync"]["local_memory_path"],
        "/fixture/home/.claude/projects/project/memory/distinct.md"
    );
    let saved = remembered(&f, &twin, REMEMBERED).await;
    let before = versions(&f).await;

    // (b) A restatement of an active saved memory is skipped and names it.
    let repeat = "Deploys run from the release checkout at   /srv/memory/release.".to_string();
    let duplicate = review(
        &f,
        deduped(&f, root, "deploys.md", &repeat, true).await,
        "dup",
    )
    .await;
    assert_eq!(duplicate.disposition, "duplicate");
    assert_eq!(duplicate.item_id.as_deref(), Some(saved.as_str()));
    assert_eq!(twin_of(&f, &duplicate).await, None);

    // (a) A note that repeats a loaded instruction is skipped without a twin.
    let note = format!("{INSTRUCTION}\n\nok");
    let instruction = review(
        &f,
        deduped(&f, root, "validate.md", &note, true).await,
        "instr",
    )
    .await;
    assert_eq!(instruction.disposition, "instruction_duplicate");
    assert_eq!(instruction.item_id, None);
    assert_eq!(twin_of(&f, &instruction).await, None);
    assert_eq!(versions(&f).await, before);

    // (d) A rerun with fresh admissions decides the same way and writes nothing.
    for (name, content, key, expected) in [
        (
            "distinct.md",
            "The CI host caps Rust builds at four jobs.",
            "again-distinct",
            "unchanged",
        ),
        ("deploys.md", repeat.as_str(), "again-dup", "duplicate"),
        (
            "validate.md",
            note.as_str(),
            "again-instr",
            "instruction_duplicate",
        ),
    ] {
        let again = f
            .local
            .apply(
                &f.scope,
                &f.fence,
                key,
                deduped(&f, root, name, content, false).await,
                None,
            )
            .await
            .unwrap();
        assert_eq!(again.disposition, expected, "{name}");
        assert!(!again.replayed);
    }
    assert_eq!(versions(&f).await, before);
    let receipts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_local_receipts WHERE disposition IN ('duplicate','instruction_duplicate')",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(receipts, 4);

    // (e) Ordinary sync, without `dedupe`, still creates the twin as before.
    let plain = review(
        &f,
        input(&f, root, "plain.md", Some(file(REMEMBERED)), true).await,
        "plain",
    )
    .await;
    assert_eq!(plain.disposition, "created");
    assert_ne!(plain.item_id.as_deref(), Some(saved.as_str()));
    assert_eq!(versions(&f).await, before + 1);
}

#[test]
fn ordinary_input_bytes_are_unchanged_and_bad_fingerprints_are_refused() {
    let body = Input {
        admission_id: Uuid::nil(),
        file: None,
        include_user: false,
        dedupe: None,
    };
    assert_eq!(
        serde_json::to_value(&body).unwrap(),
        json!({"admission_id": Uuid::nil(), "file": null, "include_user": false})
    );
    let parsed: Input = serde_json::from_value(json!({
        "admission_id": Uuid::nil(), "file": null, "include_user": false,
        "dedupe": {"instruction_fingerprints": ["a".repeat(64)]}
    }))
    .unwrap();
    assert!(valid_dedupe(parsed.dedupe.as_ref().unwrap()).is_ok());
    assert!(serde_json::from_value::<Input>(json!({
        "admission_id": Uuid::nil(), "file": null, "include_user": false,
        "dedupe": {"instruction_fingerprints": [], "text": "no"}
    }))
    .is_err());
    for bad in [
        vec!["A".repeat(64)],
        vec!["a".repeat(63)],
        vec!["a".repeat(64); 513],
    ] {
        assert_eq!(
            valid_dedupe(&Dedupe {
                instruction_fingerprints: bad
            }),
            Err(Error::Invalid)
        );
    }
}
