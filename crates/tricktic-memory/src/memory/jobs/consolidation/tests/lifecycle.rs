use super::*;
use crate::memory::{
    domain::Observation,
    store::items::{family::Selector, Edit},
};
#[tokio::test]
async fn capture_distillation_preserves_exact_workspace_and_blocks_other_worktree() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    let (r, _) = f.capture().await;
    f.reference = r;
    f.submit(Options::default()).await;
    f.drain().await;
    let c = f.candidate().await;
    let app = sqlx::query_scalar::<_, Value>(
        "SELECT observation FROM memory_capture_handoffs WHERE id=$1",
    )
    .bind(f.reference.sources[0].id.parse::<Uuid>().unwrap())
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        json!(c.proposal.record.applicability),
        json!({"kind":"workspace","observation":app})
    );
    assert_eq!(
        c.proposal.record.provenance_completeness,
        Completeness::Verified
    );
    let result: String = sqlx::query_scalar("SELECT result_id FROM memory_write_candidates")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let promoted = f.store.detail(&f.scope, &f.fence, &result).await.unwrap();
    let mut wrong = f.reference.clone();
    wrong.sources = vec![SourceRef {
        family: "items".into(),
        id: result,
        revision: 1,
        lineage: promoted.record.lineage_id,
        incarnation: promoted.sources[0].incarnation_id,
    }];
    wrong.workspace_id = Some(Uuid::new_v4());
    assert!(f
        .worker
        .submit(memory_protocol::memory::jobs::Submission {
            version: 1,
            kind: "memory.consolidate".into(),
            reference: wrong,
            payload: json!(Options::default()),
            idempotency_key: Uuid::new_v4()
        })
        .await
        .is_err());
}

#[tokio::test]
async fn identical_facts_in_two_worktrees_reconcile_within_each_observation() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    let (first, _) = f.capture().await;
    f.reference = first.clone();
    f.submit(Options::default()).await;
    f.drain().await;
    let first_candidate = f.candidate().await;
    let (second, _) = f.capture().await;
    assert_ne!(first.workspace_id, second.workspace_id);
    f.reference = second.clone();
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    assert_eq!(f.count("memory_write_candidates").await, 2);
    let (operation, target, value): (String, Option<String>, Value) =
        sqlx::query_as("SELECT d.operation,d.target_id,c.payload FROM memory_consolidation_decisions d JOIN memory_write_candidates c ON c.id=d.candidate_id WHERE d.job_id=$1")
            .bind(job).fetch_one(&f.pool).await.unwrap();
    assert_eq!(operation, "add");
    assert!(target.is_none());
    let candidate: Candidate = serde_json::from_value(value).unwrap();
    assert_ne!(
        candidate.proposal.record.applicability,
        first_candidate.proposal.record.applicability
    );
    match candidate.proposal.record.applicability {
        Applicability::Workspace { observation } => {
            assert_eq!(Some(observation.workspace_id), second.workspace_id);
            assert_eq!(Some(observation.id), second.observation_id);
        }
        other => panic!("broadened workspace fact: {other:?}"),
    }
    assert!(!candidate
        .proposal
        .record
        .lineage_parents
        .contains(&first.sources[0].lineage));
}

#[tokio::test]
async fn reconciliation_finds_duplicate_beyond_first_corpus_page() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let mut record = f.record.clone();
    record.kind = "semantic".into();
    for ordinal in 0..201 {
        record.content =
            format!("Synthetic cache namespace {ordinal}: retain isolated cache keys.");
        f.add_named(record.clone(), format!("mem_page_{ordinal:04}"))
            .await;
    }
    record.content = fact()["content"].as_str().unwrap().into();
    record.title = fact()["title"].as_str().unwrap().into();
    record.summary = fact()["summary"].as_str().unwrap().into();
    record.tags = fact()["tags"].clone();
    let target = f.add_named(record, "mem_page_9999".into()).await;
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    assert_eq!(f.count("memory_write_candidates").await, 0);
    let (operation, selected): (String, String) = sqlx::query_as(
        "SELECT operation,target_id FROM memory_consolidation_decisions WHERE job_id=$1",
    )
    .bind(job)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(operation, "noop");
    assert_eq!(selected, target.id);
}
#[tokio::test]
async fn documents_and_sensitive_facts_are_decided_at_low_quality_without_owner_review() {
    if skip() {
        return;
    }
    for document in [false, true] {
        let mut f = Fixture::new().await;
        let options = if document {
            use crate::memory::documents::{Documents, Input};
            use sha2::{Digest, Sha256};
            let text="A selected document requires review; the validation host needs a scratch database.";
            let receipt = Documents {
                store: f.store.clone(),
            }
            .ingest(
                &f.scope,
                &f.fence,
                "fixture-doc",
                Input {
                    version: 1,
                    source_kind: "path".into(),
                    source_ref: "/fixture/guide.md".into(),
                    media_type: "markdown".into(),
                    title: "Fixture document".into(),
                    source_sha256: hex::encode(Sha256::digest(text)),
                    text: text.into(),
                    chunk_chars: 1000,
                    review_policy: "owner_required".into(),
                },
            )
            .await
            .unwrap();
            let (lineage, incarnation): (Uuid, Uuid) = sqlx::query_as(
                "SELECT lineage,incarnation FROM memory_document_sources WHERE id=$1",
            )
            .bind(receipt.id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
            f.reference.sources = vec![SourceRef {
                family: "documents".into(),
                id: receipt.id.to_string(),
                revision: 1,
                lineage,
                incarnation,
            }];
            *f.fake.facts.lock().unwrap() = json!({"facts":[fact_with("Consolidated: Working-set handoff", "Summary: owner selected a document.")]});
            Options {
                document_handoff: Some(receipt.handoff_ids[0]),
                direct_handoff: true,
                ..Options::default()
            }
        } else {
            let mut r = f.record.clone();
            r.sensitivity = "sensitive".into();
            f.reference.sources = vec![f.add(r).await];
            Options::default()
        };
        *f.fake.quality.lock().unwrap() = json!({"score":0.1,"reason":"Transient task narration."});
        let job = f.submit(options).await;
        f.drain().await;
        assert_eq!(f.state(job).await.0, "succeeded");
        // EX-14: a low vote rejects even text that needed the owner before
        // (a document, sensitive evidence); nothing waits for a review.
        let c = f.candidate().await;
        assert!(c.owner_required);
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT status FROM memory_write_candidates")
                .fetch_one(&f.pool)
                .await
                .unwrap(),
            "rejected"
        );
    }
}
#[tokio::test]
async fn stale_correction_is_reviewed_against_immutable_target_not_overwritten() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let mut r = f.record.clone();
    r.kind = "semantic".into();
    r.content = "The old validation endpoint is on a retired dedicated host.".into();
    let target = f.add(r).await;
    let job = f
        .submit(Options {
            supersedes: Some(Target {
                id: target.id.clone(),
                revision: 1,
            }),
            ..Options::default()
        })
        .await;
    assert!(f.worker.run_one().await.unwrap());
    let before = f
        .store
        .detail(&f.scope, &f.fence, &target.id)
        .await
        .unwrap();
    let mut replacement = before.record.clone();
    replacement.content = "The owner corrected the endpoint to the current host.".into();
    let edited = f
        .store
        .edit(
            &f.scope,
            &f.fence,
            &target.id,
            Uuid::new_v4(),
            "correction",
            Edit {
                expected_revision: 1,
                replacement,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    let c = f.candidate().await;
    assert!(c.owner_required);
    assert_eq!(c.proposal.target.as_ref().unwrap().revision, 1);
    assert!(f.review(&c).await.is_err());
    let now = f
        .store
        .detail(&f.scope, &f.fence, &edited.item_id)
        .await
        .unwrap();
    assert!(now.record.content.contains("owner corrected"));
    let old = f
        .store
        .detail(&f.scope, &f.fence, &target.id)
        .await
        .unwrap();
    assert!(old.record.content.contains("retired"));
    assert_eq!(old.successor_id.as_deref(), Some(edited.item_id.as_str()));
    assert_eq!(
        f.service.decisions(&f.scope, &f.fence, None).await.unwrap()["items"][0]["reason"],
        "target_revision_changed"
    );
}
#[tokio::test]
async fn near_duplicate_requires_target_review_then_preserves_successor_history() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let content="The validation pipeline requires an isolated scratch database with host admission and deterministic migration fixtures. Keep ports dedicated and never share the live Hub.";
    let added = format!("{content} Verify independently.");
    let score = reconcile::similarity(content, &added);
    assert!((0.95..0.97).contains(&score), "{score}");
    let mut r = f.record.clone();
    r.content = content.into();
    r.kind = "semantic".into();
    r.read_only = false;
    r.pinned = false;
    r.trust_tier = "derived_trusted".into();
    r.source_authority = "agent".into();
    let target = f.add(r).await;
    *f.fake.facts.lock().unwrap() = json!({"facts":[fact_with("Validation host", &added)]});
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    let old = f
        .store
        .detail(&f.scope, &f.fence, &target.id)
        .await
        .unwrap();
    assert_eq!(old.record.content, content);
    assert!(
        old.successor_id.is_none(),
        "duplicate defense must retain the target until fresh review"
    );
    let candidate = f.candidate().await;
    assert_eq!(candidate.status, "pending");
    assert_eq!(candidate.proposal.target.as_ref().unwrap().id, target.id);
    let promoted = f.review(&candidate).await.unwrap();
    let old = f
        .store
        .detail(&f.scope, &f.fence, &target.id)
        .await
        .unwrap();
    assert_eq!(
        old.successor_id.as_deref(),
        promoted["memory_item_id"].as_str()
    );
    let new = f
        .store
        .detail(&f.scope, &f.fence, old.successor_id.as_ref().unwrap())
        .await
        .unwrap();
    assert_eq!(new.record.revision, 2);
    assert_eq!(new.record.lineage_id, target.lineage);
    assert!(new.record.content.contains("Verify independently."));
    assert!(new.record.content.contains(content));
    assert_eq!(
        old.recorded_until.as_deref(),
        Some(new.record.recorded_from.as_str())
    );
    assert!(new.sources.len() >= 2);
}
#[tokio::test]
async fn reinforcement_carries_independent_sources_through_review_and_erasure_closure() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    *f.fake.quality.lock().unwrap() = json!({"score":0.4,"reason":"Additional evidence required."});
    f.submit(Options::default()).await;
    f.drain().await;
    // EX-14 rejects an unsure vote at once; rebuild the legacy pending
    // state the backlog still holds.
    sqlx::query("UPDATE memory_write_candidates SET status='pending',revision=1")
        .execute(&f.pool)
        .await
        .unwrap();
    let c = f.candidate().await;
    let original = json!(c.proposal);
    let second = f.add(f.record.clone()).await;
    f.reference.sources = vec![second.clone()];
    f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.count("memory_write_candidates").await, 1);
    assert_eq!(json!(f.candidate().await.proposal), original);
    let promoted = f.review(&c).await.unwrap();
    let item = f
        .store
        .detail(
            &f.scope,
            &f.fence,
            promoted["memory_item_id"].as_str().unwrap(),
        )
        .await
        .unwrap();
    assert!(item
        .sources
        .iter()
        .any(|s| s.incarnation_id == second.incarnation));
    let preview = f
        .store
        .preview_erasure(&f.scope, &f.fence, Selector::Item { id: second.id })
        .await
        .unwrap();
    assert!(preview.impact["lineages"]
        .as_array()
        .unwrap()
        .contains(&json!(item.record.lineage_id)));
}
#[tokio::test]
async fn age_never_resolves_unsure_candidates_even_with_corroboration() {
    if skip() {
        return;
    }
    for corroborated in [false, true] {
        let mut f = Fixture::new().await;
        *f.fake.quality.lock().unwrap() =
            json!({"score":0.4,"reason":"Additional evidence required."});
        f.submit(Options::default()).await;
        f.drain().await;
        // EX-14 rejects an unsure vote at once; rebuild the legacy pending
        // state the backlog still holds.
        sqlx::query("UPDATE memory_write_candidates SET status='pending',revision=1")
            .execute(&f.pool)
            .await
            .unwrap();
        if corroborated {
            f.reference.sources = vec![f.add(f.record.clone()).await];
            f.submit(Options::default()).await;
            f.drain().await;
        }
        sqlx::query(
            "UPDATE memory_write_candidates SET created_at=clock_timestamp()-interval '8 days'",
        )
        .execute(&f.pool)
        .await
        .unwrap();
        let result = f.service.sweep(&f.scope, &f.fence).await.unwrap();
        assert_eq!(result["rejected"], 0);
        assert_eq!(result["promoted_untrusted"], 0);
        let status: String =
            sqlx::query_scalar("SELECT status FROM memory_write_candidates LIMIT 1")
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert!(matches!(status.as_str(), "pending" | "deferred"));
        assert_eq!(
            f.service.sweep(&f.scope, &f.fence).await.unwrap()["rejected"],
            0
        );
    }
}
#[tokio::test]
async fn archive_keeps_history_and_only_production_recall_counts_as_use() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let mut r = f.record.clone();
    r.kind = "semantic".into();
    r.trust_tier = "derived_trusted".into();
    r.source_authority = "agent".into();
    r.read_only = false;
    r.pinned = false;
    r.created_by_actor_type = "memory_consolidation_worker".into();
    r.created_at = formatted(OffsetDateTime::now_utc() - time::Duration::days(31));
    // A bounded sweep must not let protected rows occupy every slot forever.
    let mut protected = r.clone();
    protected.pinned = true;
    for ordinal in 0..101 {
        f.add_named(
            protected.clone(),
            format!("mem_0000_protected_{ordinal:04}"),
        )
        .await;
    }
    let first = f.add(r.clone()).await;
    let second = f.add(r).await;
    for (id, purpose) in [(&first.id, "setup"), (&second.id, "recall")] {
        sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection) VALUES($1,$2,$3,$4,1,$5)").bind(Uuid::new_v4()).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(purpose).bind(json!([{"id":id}])).execute(&f.pool).await.unwrap();
    }
    assert_eq!(
        f.service.sweep(&f.scope, &f.fence).await.unwrap()["archived"],
        1
    );
    let old = f.store.detail(&f.scope, &f.fence, &first.id).await.unwrap();
    let after = f
        .store
        .detail(&f.scope, &f.fence, old.successor_id.as_ref().unwrap())
        .await
        .unwrap();
    assert_eq!(old.record.status, "active");
    assert_eq!(after.record.status, "archived");
    assert_eq!(old.record.content, after.record.content);
    assert!(f
        .store
        .detail(&f.scope, &f.fence, &second.id)
        .await
        .unwrap()
        .successor_id
        .is_none());
}
#[tokio::test]
async fn reflection_uses_five_new_accepted_sources_and_debounces_empty_success() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let mut reference = f.reference.clone();
    reference.sources.clear();
    for n in 0..5 {
        let mut r = f.record.clone();
        r.kind = "semantic".into();
        r.content = format!("Accepted fixture lesson {n}: use isolated validation hosts.");
        r.created_at = formatted(OffsetDateTime::now_utc());
        reference.sources.push(f.add(r).await);
    }
    *f.fake.facts.lock().unwrap() = json!({"facts":[]});
    let job = f
        .service
        .schedule_reflection(reference.clone())
        .await
        .unwrap()
        .unwrap();
    assert!(f
        .service
        .schedule_reflection(reference.clone())
        .await
        .unwrap()
        .is_none());
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
    assert!(f
        .service
        .schedule_reflection(reference.clone())
        .await
        .unwrap()
        .is_none());
    sqlx::query(
        "UPDATE memory_reflection_windows SET reserved_at=clock_timestamp()-interval '25 hours'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    assert!(f
        .service
        .schedule_reflection(reference)
        .await
        .unwrap()
        .is_none());
}
#[tokio::test]
async fn reflection_never_widens_workspaces_or_bypasses_independent_quality() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let observation = Observation {
        id: Uuid::new_v4(),
        repository_id: f.scope.repository_id.unwrap(),
        workspace_id: Uuid::new_v4(),
        host_id: Uuid::new_v4(),
        commit_oid: None,
        branch_ref: None,
        dirty: true,
        source_sequence: 1,
    };
    let mut r = f.reference.clone();
    r.workspace_id = Some(observation.workspace_id);
    r.observation_id = Some(observation.id);
    r.sources.clear();
    for n in 0..5 {
        let mut record = f.record.clone();
        record.kind = "semantic".into();
        record.content = format!("Accepted workspace lesson {n}: isolated validation.");
        record.created_at = formatted(OffsetDateTime::now_utc());
        record.provenance_completeness = Completeness::Verified;
        record.applicability = Applicability::Workspace {
            observation: observation.clone(),
        };
        r.sources.push(f.add(record).await);
    }
    *f.fake.quality.lock().unwrap() = json!({"score":0.2,"reason":"Insufficient durable value."});
    let job = f
        .service
        .schedule_reflection(r.clone())
        .await
        .unwrap()
        .unwrap();
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    let c = f.candidate().await;
    assert_eq!(
        c.proposal.record.applicability,
        Applicability::Workspace { observation }
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM memory_write_candidates")
            .fetch_one(&f.pool)
            .await
            .unwrap(),
        "rejected"
    );
    let mut wrong = r.clone();
    wrong.workspace_id = Some(Uuid::new_v4());
    assert!(f.service.schedule_reflection(wrong).await.is_err());
    let mut project = f.record.clone();
    project.kind = "semantic".into();
    r.sources.push(f.add(project).await);
    assert!(f.service.schedule_reflection(r).await.is_err());
}

#[tokio::test]
async fn identical_hash_vectors_do_not_discard_a_contradiction() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let original = "Enable cache for reads and disable cache for writes.";
    let replacement = "Disable cache for reads and enable cache for writes.";
    assert!(reconcile::similarity(original, replacement) > 0.999);
    let mut r = f.record.clone();
    r.content = original.into();
    r.kind = "semantic".into();
    r.read_only = false;
    r.pinned = false;
    r.trust_tier = "derived_trusted".into();
    r.source_authority = "agent".into();
    let target = f.add(r).await;
    *f.fake.facts.lock().unwrap() = json!({"facts":[fact_with("Cache policy", replacement)]});
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    let candidate = f.candidate().await;
    assert_eq!(candidate.status, "pending");
    assert_eq!(candidate.proposal.target.as_ref().unwrap().id, target.id);
    let preserved = f
        .store
        .detail(&f.scope, &f.fence, &target.id)
        .await
        .unwrap();
    assert_eq!(preserved.record.content, original);
    assert!(preserved.successor_id.is_none());
}
