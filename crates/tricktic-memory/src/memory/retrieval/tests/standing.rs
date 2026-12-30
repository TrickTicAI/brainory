use super::*;
use crate::memory::store::items::Edit;
use memory_protocol::memory::standing::FIELD;

pub(super) async fn designate(f: &Fixture, record: Record, text: &str, key: &str) -> Record {
    let id = record.id.clone();
    let revision = record.revision;
    let mut replacement = record;
    replacement.content = text.into();
    replacement.extensions.insert(FIELD.into(), json!({"version":1,"key":key,"intent":"owner_instruction","reason":"Ordering.","qualifications":"Logs only."}));
    let result = f
        .store
        .edit(
            &f.scope,
            &f.fence,
            &id,
            Uuid::new_v4(),
            &Uuid::new_v4().to_string(),
            Edit {
                expected_revision: revision,
                replacement,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
    f.store
        .detail(&f.scope, &f.fence, &result.item_id)
        .await
        .unwrap()
        .record
}
async fn enable(f: &Fixture) {
    sqlx::query(
        "UPDATE memory_item_store_state SET standing_brief_enabled=true WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .execute(&f.pool)
    .await
    .unwrap();
}
pub(super) fn standing_query() -> Recall {
    Recall {
        query: "Repair the dashboard charts".into(),
        session_id: Some(Uuid::new_v4()),
        budget: Budget {
            max_chars: Some(1200),
            max_items: Some(10),
            ..Default::default()
        },
        ..query()
    }
}
pub(super) async fn recall(f: &Fixture, q: &Recall) -> Value {
    f.retrieval
        .recall(&f.scope, &f.fence, q.clone(), true)
        .await
        .unwrap()
}

#[tokio::test]
async fn standing_before_after_refresh_and_immutable_owner_capture() {
    let f = fixture().await;
    let current = designate(&f, f.record.clone(), "Use UTC.", "timestamps").await;
    let mut q = standing_query();
    // Before: even explicit intent is not query-matched on a paraphrased task.
    let before = recall(&f, &q).await;
    assert_eq!(before["standing_brief"]["state"], "disabled");
    assert!(before["items"].as_array().unwrap().is_empty());
    enable(&f).await;
    q.query_source = Some("skip_awaiting_task".into());
    assert_eq!(
        recall(&f, &q).await["standing_brief"]["state"],
        "not_task_boundary"
    );
    q.query_source = Some("task_start".into());
    let after = recall(&f, &q).await;
    assert_eq!(after["standing_brief"]["entries"][0]["id"], current.id);
    assert_eq!(after["standing_brief"]["entries"][0]["text"], "Use UTC.");
    assert_eq!(after["items"][0]["standing"]["source_authority"], "owner");
    assert!(after["standing_brief"]["used_bytes"].as_u64().unwrap() <= 600);
    // An unchanged callback and continuation deliver no duplicate.
    q.query_source = Some("skip_task_unchanged".into());
    assert_eq!(recall(&f, &q).await["standing_brief"]["state"], "unchanged");
    q.query_source = Some("skip_acknowledgement".into());
    assert_eq!(
        recall(&f, &q).await["standing_brief"]["state"],
        "not_task_boundary"
    );
    let changed = designate(&f, current.clone(), "Use TAI.", "timestamps").await;
    q.query_source = Some("skip_task_unchanged".into());
    let update = recall(&f, &q).await;
    assert_eq!(update["standing_brief"]["entries"][0]["id"], changed.id);
    assert!(!update.to_string().contains("Use UTC."));
    assert_eq!(
        f.store
            .detail(&f.scope, &f.fence, &current.id)
            .await
            .unwrap()
            .record
            .content,
        "Use UTC."
    );
    // Another fresh session receives the current instruction independently.
    q.session_id = Some(Uuid::new_v4());
    q.query_source = Some("task_start".into());
    assert_eq!(
        recall(&f, &q).await["standing_brief"]["entries"][0]["id"],
        changed.id
    );
}

#[tokio::test]
async fn standing_untrusted_conflicts_budget_expiry_and_erasure() {
    let f = fixture().await;
    let a = designate(&f, f.record.clone(), "Use UTC.", "timestamps").await;
    let mut second = f.record.clone();
    second.id = format!("mem_{}", Uuid::new_v4());
    second.lineage_id = Uuid::new_v4();
    second.aliases.clear();
    import(&f, vec![version(second.clone())]).await.unwrap();
    let b = designate(&f, second, "Use TAI.", "timestamps").await;
    enable(&f).await;
    let mut q = standing_query();
    q.budget.max_chars = Some(4000);
    let conflict = recall(&f, &q).await;
    let entries = conflict["standing_brief"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries
        .iter()
        .all(|e| e["status"] == "conflicting_authority"));
    // EX-203: lines carry a short handle, so a smaller budget is needed to
    // leave out the conflicting pair (atomically).
    q.budget.max_chars = Some(300);
    q.session_id = Some(Uuid::new_v4());
    let bounded = recall(&f, &q).await;
    assert!(bounded["standing_brief"]["entries"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        bounded["standing_brief"]["omissions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(bounded["standing_brief"]["state"], "omitted");
    assert_eq!(bounded["standing_brief"]["text"], "");
    // All imported/caller-authored labels together still lack owner certification.
    let mut forged = a.clone();
    forged.id = format!("mem_{}", Uuid::new_v4());
    forged.lineage_id = Uuid::new_v4();
    forged.predecessor_id = None;
    forged.revision = 1;
    forged.aliases.clear();
    import(&f, vec![version(forged.clone())]).await.unwrap();
    q.budget.max_chars = Some(4000);
    q.session_id = Some(Uuid::new_v4());
    let reply = recall(&f, &q).await;
    assert!(!reply["standing_brief"].to_string().contains(&forged.id));
    // Expiry and erasure remove current claims and invalidate the session brief.
    let mut expired = a.clone();
    expired.expires_at = Some(crate::memory::store::items::formatted(
        OffsetDateTime::now_utc() - time::Duration::seconds(1),
    ));
    f.store
        .edit(
            &f.scope,
            &f.fence,
            &a.id,
            Uuid::new_v4(),
            "expire-standing",
            Edit {
                expected_revision: a.revision,
                replacement: expired,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,1,$4)")
        .bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(Uuid::new_v4()).bind(b.lineage_id)
        .execute(&f.pool).await.unwrap();
    q.query_source = Some("skip_task_unchanged".into());
    let removed = recall(&f, &q).await;
    assert!(removed["standing_brief"]["entries"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(removed["standing_brief"]["text"]
        .as_str()
        .unwrap()
        .contains("replaces prior"));
    assert!(!removed.to_string().contains("Use TAI."));
}

#[tokio::test]
async fn standing_scope_policy_loaded_duplicates_and_concurrent_callbacks() {
    let f = fixture().await;
    let text = "Use UTC for all persisted timestamps.";
    let current = designate(&f, f.record.clone(), text, "timestamps").await;
    enable(&f).await;
    let mut q = standing_query();
    q.budget.max_chars = Some(4000);
    // Concurrent callbacks commit at most one identical standing brief.
    let (left, right) = tokio::join!(recall(&f, &q), recall(&f, &q));
    let states = [
        left["standing_brief"]["state"].as_str().unwrap(),
        right["standing_brief"]["state"].as_str().unwrap(),
    ];
    assert_eq!(states.iter().filter(|&&v| v == "updated").count(), 1);
    assert_eq!(states.iter().filter(|&&v| v == "unchanged").count(), 1);
    q.session_id = Some(Uuid::new_v4());
    q.instruction_fingerprints =
        vec![crate::memory::retrieval::automatic::fingerprint(text).unwrap()];
    let duplicate = recall(&f, &q).await;
    assert_eq!(
        duplicate["standing_brief"]["omissions"][0]["reason"],
        "loaded_instruction_duplicate"
    );
    assert!(duplicate["items"].as_array().unwrap().is_empty());
    q.instruction_fingerprints.clear();
    q.allowed_sensitivities = vec!["normal".into()];
    assert!(recall(&f, &q).await["standing_brief"]["entries"]
        .as_array()
        .unwrap()
        .is_empty());
    q.allowed_sensitivities.clear();
    // Revoked grant fails closed; session digest never supplies stale content.
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f
        .retrieval
        .recall(&f.scope, &f.fence, q, true)
        .await
        .is_err());
    assert!(!current.id.is_empty());
}

#[tokio::test]
async fn standing_preserves_task_context_budget_and_rejects_invalid_designation() {
    let f = fixture().await;
    let current = designate(&f, f.record.clone(), "Use UTC.", "timestamps").await;
    let mut task = f.record.clone();
    task.id = format!("mem_{}", Uuid::new_v4());
    task.lineage_id = Uuid::new_v4();
    task.aliases.clear();
    task.title = "Repair dashboard charts".into();
    task.summary = "Repair dashboard charts".into();
    task.content = task.summary.clone();
    import(&f, vec![version(task.clone())]).await.unwrap();
    enable(&f).await;
    let q = standing_query();
    let response = recall(&f, &q).await;
    let ids = response["memory_item_ids"].as_array().unwrap();
    assert!(ids.contains(&json!(current.id)));
    assert!(ids.contains(&json!(task.id)));
    let normal_bytes: usize = response["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i.get("standing").is_none())
        .map(|i| i["injection_text"].as_str().unwrap().len() + 1)
        .sum();
    assert!(
        normal_bytes + response["standing_brief"]["used_bytes"].as_u64().unwrap() as usize <= 1200
    );
    let mut replacement = current.clone();
    replacement.extensions.get_mut(FIELD).unwrap()["intent"] = json!("quoted_document");
    let result = f
        .store
        .edit(
            &f.scope,
            &f.fence,
            &current.id,
            Uuid::new_v4(),
            "invalid-intent",
            Edit {
                expected_revision: current.revision,
                replacement,
                applicability_confirmation: None,
            },
        )
        .await;
    assert!(matches!(result, Err(Error::Invalid)));
}

#[tokio::test]
async fn standing_expiry_refresh_without_corpus_change() {
    let f = fixture().await;
    let now = OffsetDateTime::now_utc();
    let mut original = f.record.clone();
    original.expires_at = Some(crate::memory::store::items::formatted(
        now + time::Duration::days(1),
    ));
    designate(&f, original, "Use UTC.", "timestamps").await;
    enable(&f).await;
    let q = standing_query();
    let mut snapshots = vec![];
    for (at, expected) in [(now, 1), (now + time::Duration::days(2), 0)] {
        let mut a = f
            .store
            .access(&f.scope, &f.fence, "recall", false)
            .await
            .unwrap();
        snapshots.push(a.snapshot);
        let brief =
            crate::memory::context::standing::contribute_at(&mut a, &q, Uuid::new_v4(), 600, 5, at)
                .await
                .unwrap();
        assert_eq!(
            brief.metadata["entries"].as_array().unwrap().len(),
            expected
        );
        assert_eq!(brief.metadata["state"], "updated");
        assert!(brief.metadata["text"]
            .as_str()
            .unwrap()
            .contains("replaces prior"));
        a.commit().await.unwrap();
    }
    assert_eq!(snapshots[0], snapshots[1]);
}

#[tokio::test]
async fn standing_legacy_hook_budget_omits_without_header_only_line() {
    let f = fixture().await;
    // A fully qualified owner instruction larger than half the 1200-char hook.
    let long = format!(
        "Use UTC everywhere. {}",
        "Keep timestamps explicit. ".repeat(24)
    );
    designate(&f, f.record.clone(), &long, "timestamps").await;
    enable(&f).await;
    let mut q = standing_query();
    q.query_source = Some("task_start".into());
    let reply = recall(&f, &q).await;
    let brief = &reply["standing_brief"];
    assert_eq!(brief["state"], "omitted");
    assert_eq!(brief["text"], "");
    assert_eq!(brief["used_bytes"], 0);
    assert_eq!(brief["omissions"][0]["reason"], "budget");
    assert!(!reply.to_string().contains("replaces prior"));
    // Nothing was delivered, so a larger budget in the same session still does.
    q.budget.max_chars = Some(4000);
    let fitted = recall(&f, &q).await;
    assert_eq!(fitted["standing_brief"]["state"], "updated");
    assert!(fitted["standing_brief"]["text"]
        .as_str()
        .unwrap()
        .contains("Use UTC everywhere."));
}

#[tokio::test]
async fn standing_host_leg_uses_the_owner_policy_allowance() {
    let f = fixture().await;
    // Rendered with its citation tail, this exceeds half of a 600-char host leg.
    let long = format!(
        "Use UTC everywhere. {}",
        "Keep timestamps explicit. ".repeat(48)
    );
    designate(&f, f.record.clone(), &long, "timestamps").await;
    let mut task = f.record.clone();
    task.id = format!("mem_{}", Uuid::new_v4());
    task.lineage_id = Uuid::new_v4();
    task.aliases.clear();
    task.title = "Repair dashboard charts".into();
    task.summary = "Repair dashboard charts".into();
    task.content = task.summary.clone();
    import(&f, vec![version(task.clone())]).await.unwrap();
    enable(&f).await;
    sqlx::query("UPDATE memory_item_store_state SET recall_composition_policy=$2 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .bind(json!({"standing_enabled":true,"composition_enabled":true,"max_bytes":8000,"max_tokens":8000}))
        .execute(&f.pool)
        .await
        .unwrap();
    // The host route's project leg: half of the legacy 1,200-character hook.
    let mut q = standing_query();
    q.query_source = Some("task_start".into());
    q.budget.max_chars = Some(600);
    let reply = recall(&f, &q).await;
    let brief = &reply["standing_brief"];
    assert_eq!(brief["state"], "updated");
    assert!(brief["text"]
        .as_str()
        .unwrap()
        .contains("Use UTC everywhere."));
    let used = brief["used_bytes"].as_u64().unwrap() as usize;
    assert!(300 < used && used <= 4000);
    // Task context keeps its own half of the request, not less.
    let normal_bytes: usize = reply["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i.get("standing").is_none())
        .map(|i| i["injection_text"].as_str().unwrap().len() + 1)
        .sum();
    assert!(normal_bytes <= 300);
    q.budget.max_chars = Some(1200);
    q.query_source = Some("task_change".into());
    q.session_id = Some(Uuid::new_v4());
    let wider = recall(&f, &q).await;
    assert_eq!(wider["standing_brief"]["state"], "updated");
    assert!(wider["memory_item_ids"]
        .as_array()
        .unwrap()
        .contains(&json!(task.id)));
    // Delivered once per session.
    q.query_source = Some("skip_task_unchanged".into());
    let again = recall(&f, &q).await;
    assert_eq!(again["standing_brief"]["state"], "unchanged");
}

#[tokio::test]
async fn standing_two_long_instructions_share_one_host_brief() {
    let f = fixture().await;
    // Each renders over 1,000 bytes; together they exceed the former 2,000-byte cap.
    let first = format!(
        "Use UTC everywhere. {}",
        "Keep timestamps explicit. ".repeat(40)
    );
    designate(&f, f.record.clone(), &first, "timestamps").await;
    let mut second = f.record.clone();
    second.id = format!("mem_{}", Uuid::new_v4());
    second.lineage_id = Uuid::new_v4();
    second.aliases.clear();
    import(&f, vec![version(second.clone())]).await.unwrap();
    let text = format!(
        "One memory writer at a time. {}",
        "Never write live memory. ".repeat(40)
    );
    designate(&f, second, &text, "single-writer").await;
    enable(&f).await;
    sqlx::query("UPDATE memory_item_store_state SET recall_composition_policy=$2 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .bind(json!({"standing_enabled":true,"composition_enabled":true,"max_bytes":8000,"max_tokens":8000}))
        .execute(&f.pool)
        .await
        .unwrap();
    let mut q = standing_query();
    q.query_source = Some("task_start".into());
    q.budget.max_chars = Some(600);
    let brief = recall(&f, &q).await["standing_brief"].clone();
    assert_eq!(brief["state"], "updated");
    let delivered = brief["text"].as_str().unwrap();
    assert!(delivered.contains("Use UTC everywhere."));
    assert!(delivered.contains("One memory writer at a time."));
    assert!(brief["omissions"].as_array().unwrap().is_empty());
    let used = brief["used_bytes"].as_u64().unwrap() as usize;
    assert!(2000 < used && used <= 4000);
    // An instruction that cannot fit the 4,000-byte cap is still omitted whole.
    let mut third = f.record.clone();
    third.id = format!("mem_{}", Uuid::new_v4());
    third.lineage_id = Uuid::new_v4();
    third.aliases.clear();
    import(&f, vec![version(third.clone())]).await.unwrap();
    let huge = "Prefer small diffs. ".repeat(195);
    let third = designate(&f, third, &huge, "diff-size").await;
    q.session_id = Some(Uuid::new_v4());
    let capped = recall(&f, &q).await["standing_brief"].clone();
    assert!(!capped["text"]
        .as_str()
        .unwrap()
        .contains("Prefer small diffs."));
    assert!(capped["used_bytes"].as_u64().unwrap() <= 4000);
    assert!(capped["omissions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| o["id"] == json!(third.id) && o["reason"] == "budget"));
}

/// EX-299: a client that never showed a brief adds a random fingerprint to
/// its next lookup (`clients/agent/host/instructions.py`). Any service version
/// then sends the current brief, or the notice that nothing is left, once more.
#[tokio::test]
async fn standing_comes_once_more_with_a_fingerprint_that_matches_nothing() {
    let f = fixture().await;
    let current = designate(&f, f.record.clone(), "Use UTC.", "timestamps").await;
    enable(&f).await;
    let mut q = standing_query();
    q.budget.max_chars = Some(4000);
    let state = |reply: &Value| reply["standing_brief"]["state"].clone();
    let once_more = || vec![format!("{0}{0}", Uuid::new_v4().simple())];
    assert_eq!(state(&recall(&f, &q).await), "updated"); // Never shown.
    assert_eq!(state(&recall(&f, &q).await), "unchanged");
    q.instruction_fingerprints = once_more();
    let again = recall(&f, &q).await;
    assert_eq!(again["standing_brief"]["entries"][0]["id"], current.id);
    assert_eq!(state(&recall(&f, &q).await), "unchanged");

    // The only instruction is withdrawn and the notice is lost as well.
    let mut replacement = current.clone();
    replacement.extensions.remove(FIELD);
    let edit = Edit {
        expected_revision: current.revision,
        replacement,
        applicability_confirmation: None,
    };
    let key = Uuid::new_v4().to_string();
    f.store
        .edit(&f.scope, &f.fence, &current.id, Uuid::new_v4(), &key, edit)
        .await
        .unwrap();
    assert_eq!(state(&recall(&f, &q).await), "updated");
    q.instruction_fingerprints = once_more();
    let notice = recall(&f, &q).await;
    assert!(notice["standing_brief"]["text"]
        .as_str()
        .unwrap()
        .contains("replaces prior"));
    assert!(!notice.to_string().contains("Use UTC."));
    assert_eq!(state(&recall(&f, &q).await), "unchanged");
}

#[path = "standing_holdout.rs"]
mod holdout;
