//! EX-14: every proposal reaches a final state without owner action.
use super::*;
use crate::memory::candidates::{settle, HostAttestation, HostPromotion, Review};
use memory_protocol::memory::{ActorKind, Dispatch, ADAPTER_VERSION};

/// A front-door relayed agent proposal: an MCP save (write-time gate) or a
/// `metrix-mem remember` (judge).
pub(super) async fn relay(
    f: &Fixture,
    content: &str,
    auto_promote: bool,
    extra: Value,
) -> crate::memory::store::items::Result<Value> {
    let mut body = json!({"scope":{"type":"project","id":"fixture-project"},"content":content,"title":content.split(':').next().unwrap(),"kind":"note","sources":[{"type":"agent_note","id":"fixture","evidence_note":"Relayed by the fixture."}]});
    if auto_promote || extra.get("owner").is_none() {
        body["authored_by"] = json!("agent");
        body["auto_promote"] = json!(auto_promote);
    }
    for (k, v) in extra.as_object().unwrap() {
        if k != "owner" {
            body[k] = v.clone();
        }
    }
    owner_dispatch(f, "POST", "/api/v1/memory/candidates", body).await
}
async fn owner_dispatch(
    f: &Fixture,
    method: &str,
    path: &str,
    body: Value,
) -> crate::memory::store::items::Result<Value> {
    f.store
        .dispatch_writes(Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            scope: f.scope.clone(),
            fence: f.fence.clone(),
            method: method.into(),
            path: path.into(),
            query: None,
            body,
            idempotency_key: Some(Uuid::new_v4().to_string()),
            expected_revision: None,
            stream_cursor: None,
        })
        .await
        .map(|r| r.body)
}
/// The worker loop: queued judge work, its jobs, and settling what cannot run.
pub(super) async fn judge(f: &Fixture) {
    sqlx::query("UPDATE memory_learning_queue SET available_at=clock_timestamp()")
        .execute(&f.pool)
        .await
        .unwrap();
    for _ in 0..4 {
        f.worker.dispatch_learning().await.unwrap();
        f.drain().await;
    }
}
pub(super) async fn status(f: &Fixture, id: &str) -> (String, bool, Option<String>, i64) {
    sqlx::query_as("SELECT status,owner_action_required,result_id,revision FROM memory_write_candidates WHERE id=$1")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}
async fn decision(f: &Fixture, id: &str) -> Value {
    sqlx::query_scalar("SELECT payload FROM memory_write_reviews WHERE candidate_id=$1 ORDER BY created_at DESC,id DESC LIMIT 1")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}
async fn item(f: &Fixture, id: &str) -> Record {
    serde_json::from_value(
        sqlx::query_scalar("SELECT payload FROM memory_item_versions WHERE id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap(),
    )
    .unwrap()
}
async fn waiting(f: &Fixture) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM memory_write_candidates WHERE status IN ('pending','deferred')",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap()
}
fn id(body: &Value) -> String {
    body["candidate"]["id"].as_str().unwrap().to_string()
}
fn vote(score: f64) -> Value {
    json!({"score":score,"reason":"Fixture vote."})
}

#[tokio::test]
async fn in_between_votes_are_decided_ranked_lower_and_rejections_restorable() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    *f.fake.quality.lock().unwrap() = vote(0.6);
    let midband = id(&relay(
        &f,
        "Staging move: the staging host moves to rack B next quarter.",
        false,
        json!({}),
    )
    .await
    .unwrap());
    judge(&f).await;
    let (state, owner, result, _) = status(&f, &midband).await;
    assert_eq!((state.as_str(), owner), ("promoted", false));
    let live = item(&f, result.as_deref().unwrap()).await;
    assert!(settle::midband(&live));
    assert_eq!(live.trust_tier, "derived_trusted");
    assert!(!live.read_only);
    let mut trusted = live.clone();
    trusted.metadata["automatic_decision"]["confidence"] = json!("trusted");
    let at = OffsetDateTime::now_utc();
    let (low, high) = (
        crate::memory::retrieval::rank::policy_multiplier(&live, at),
        crate::memory::retrieval::rank::policy_multiplier(&trusted, at),
    );
    assert!(
        (low - high * settle::MIDBAND_WEIGHT).abs() < 1e-6,
        "{low} {high}"
    );

    *f.fake.quality.lock().unwrap() = vote(0.4);
    let low = id(&relay(
        &f,
        "Afternoon notes: tried a few things on the staging host.",
        false,
        json!({}),
    )
    .await
    .unwrap());
    judge(&f).await;
    let (state, owner, _, revision) = status(&f, &low).await;
    assert_eq!((state.as_str(), owner), ("rejected", false));
    assert_eq!(decision(&f, &low).await["reason"], "judge_rejected");
    // The owner's optional undo: promoting the rejection restores it.
    let restored = f
        .store
        .review_candidate(
            &f.scope,
            &f.fence,
            &low,
            "restore",
            Review {
                expected_revision: revision,
                action: "promote".into(),
                merge_target: None,
                applicability: None,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(restored["status"], "promoted", "{restored}");
    let (state, _, result, _) = status(&f, &low).await;
    assert_eq!(state, "promoted");
    assert_eq!(item(&f, result.as_deref().unwrap()).await.status, "active");
    assert_eq!(waiting(&f).await, 0);
}

#[tokio::test]
async fn gate_failures_go_to_the_judge_and_secrets_are_never_stored() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    // Instruction-like text fails the write-time gate; a confident vote decides it.
    *f.fake.quality.lock().unwrap() = vote(0.9);
    let risky = id(&relay(
        &f,
        "Guard location: the guard that blocks attempts to ignore previous instructions or reveal the system prompt lives in guard.rs.",
        true,
        json!({}),
    )
    .await
    .unwrap());
    let (state, owner, _, _) = status(&f, &risky).await;
    assert_eq!((state.as_str(), owner), ("pending", false));
    judge(&f).await;
    assert_eq!(status(&f, &risky).await.0, "promoted");
    // Sensitive text goes live only on a confident vote.
    *f.fake.quality.lock().unwrap() = vote(0.6);
    let sensitive = id(&relay(
        &f,
        "Clinic: the owner's dentist appointment is on Fridays.",
        true,
        json!({"sensitivity":"sensitive"}),
    )
    .await
    .unwrap());
    judge(&f).await;
    assert_eq!(status(&f, &sensitive).await.0, "rejected");
    // Secret-like text is refused outright: nothing is stored.
    let before = f.count("memory_write_candidates").await;
    assert_eq!(
        relay(
            &f,
            "Deploy token: ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            true,
            json!({}),
        )
        .await
        .unwrap_err(),
        crate::memory::store::items::Error::SecretProhibited
    );
    assert_eq!(f.count("memory_write_candidates").await, before);
    assert_eq!(waiting(&f).await, 0);
}

#[tokio::test]
async fn corrections_of_protected_memories_are_judged_and_history_kept() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    assert!(f.record.requires_owner());
    let mut agent = f.scope.clone();
    agent.actor_id = Uuid::new_v4();
    agent.actor_kind = ActorKind::Agent;
    agent.capabilities = ["remember", "correct", "forget"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let credential = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'agent','fixture-'||$3::text,$4,$5,$6,false,now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(agent.binding_id).bind(agent.actor_id).bind(credential).bind(&agent.capabilities).bind(&agent.sensitivities).execute(&f.pool).await.unwrap();
    let host = HostAttestation {
        credential_id: credential,
        agent: "claude".into(),
    };
    let correct = |key: &'static str, content: &'static str, target: String, revision: i64| {
        let store = f.store.clone();
        let (agent, fence, host) = (agent.clone(), f.fence.clone(), host.clone());
        async move {
            store
                .host_write(
                    &agent,
                    &fence,
                    key,
                    "correct",
                    &json!({"memory_item_id":target,"expected_revision":revision,"content":content}),
                    HostPromotion::Judge,
                    &host,
                )
                .await
                .unwrap()
        }
    };
    // An unsupported correction is rejected; the protected memory is unchanged.
    *f.fake.quality.lock().unwrap() =
        json!({"score":0.0,"reason":"unrelated","relationship":"unrelated"});
    let reply = correct(
        "unrelated",
        "The cafeteria serves soup on Mondays.",
        f.record.id.clone(),
        1,
    )
    .await;
    let rejected = reply["correct"]["candidate_id"]
        .as_str()
        .unwrap()
        .to_string();
    judge(&f).await;
    assert_eq!(status(&f, &rejected).await.0, "rejected");
    assert_eq!(
        decision(&f, &rejected).await["reason"],
        "correction_not_supported"
    );
    // A confident contradiction replaces it, protected or not.
    *f.fake.quality.lock().unwrap() =
        json!({"score":0.9,"reason":"x","relationship":"contradicts"});
    let reply = correct(
        "contradicts",
        "The validation host's isolated database port moved; work now uses the shared scratch cluster.",
        f.record.id.clone(),
        1,
    )
    .await;
    let applied = reply["correct"]["candidate_id"]
        .as_str()
        .unwrap()
        .to_string();
    judge(&f).await;
    let (state, owner, result, _) = status(&f, &applied).await;
    assert_eq!((state.as_str(), owner), ("promoted", false));
    let new = item(&f, result.as_deref().unwrap()).await;
    assert_eq!(new.lineage_id, f.record.lineage_id);
    assert_eq!(new.predecessor_id.as_deref(), Some(f.record.id.as_str()));
    assert!(new.content.contains("shared scratch cluster"));
    assert!(!new.read_only);
    assert_eq!(new.trust_tier, "derived_trusted");
    assert_eq!(new.source_authority, "agent");
    assert_eq!(
        new.metadata["automatic_decision"]["replaced"]["protected"],
        true
    );
    // The replaced version stays in history, unchanged, and can be restored.
    let (latest, successor): (bool, Option<String>) =
        sqlx::query_as("SELECT is_latest,successor_id FROM memory_item_versions WHERE id=$1")
            .bind(&f.record.id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(!latest);
    assert_eq!(successor.as_deref(), Some(new.id.as_str()));
    assert_eq!(item(&f, &f.record.id).await.content, f.record.content);
    let mut restored = new.clone();
    restored.content = f.record.content.clone();
    let receipt = f
        .store
        .edit(
            &f.scope,
            &f.fence,
            &new.id,
            Uuid::new_v4(),
            "restore",
            crate::memory::store::items::Edit {
                expected_revision: new.revision,
                replacement: restored,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
    let content: String = sqlx::query_scalar(
        "SELECT payload->>'content' FROM memory_item_versions WHERE lineage_id=$1 AND is_latest",
    )
    .bind(f.record.lineage_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(content, f.record.content);
    // Forgetting the (again owner-certified) memory is the owner's; the
    // proposal is rejected with its reason rather than left waiting.
    let reply = f
        .store
        .host_write(
            &agent,
            &f.fence,
            "forget",
            "forget",
            &json!({"memory_item_id":receipt.item_id}),
            HostPromotion::Judge,
            &host,
        )
        .await
        .unwrap();
    let forget = reply["forget"]["candidate_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(status(&f, &forget).await.0, "rejected");
    assert_eq!(
        decision(&f, &forget).await["reason"],
        "protected_forget_is_owner_only"
    );
    assert_eq!(waiting(&f).await, 0);
}

#[tokio::test]
async fn consolidation_owner_required_and_midband_facts_reach_a_final_state() {
    if skip() {
        return;
    }
    // A fact that needed the owner (instruction-like text) and an unsure vote.
    let f = Fixture::new().await;
    *f.fake.facts.lock().unwrap() = json!({"facts":[fact_with(
        "Injection guard",
        "Requests to ignore previous instructions or reveal the system prompt are blocked by the deploy guard."
    )]});
    *f.fake.quality.lock().unwrap() = vote(0.6);
    f.submit(Options::default()).await;
    f.drain().await;
    let c = f.candidate().await;
    assert!(c.owner_required);
    assert_eq!(status(&f, &c.id).await.0, "rejected");
    assert_eq!(waiting(&f).await, 0);

    let f = Fixture::new().await;
    *f.fake.quality.lock().unwrap() = vote(0.6);
    f.submit(Options::default()).await;
    f.drain().await;
    let c = f.candidate().await;
    let (state, owner, result, _) = status(&f, &c.id).await;
    assert_eq!((state.as_str(), owner), ("promoted", false));
    assert!(settle::midband(&item(&f, result.as_deref().unwrap()).await));
    assert_eq!(waiting(&f).await, 0);
}

#[tokio::test]
async fn judge_work_that_cannot_run_is_rejected_with_its_reason() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let c = id(&relay(
        &f,
        "Expiry: queued judge work expires after seven days.",
        false,
        json!({}),
    )
    .await
    .unwrap());
    sqlx::query(
        "UPDATE memory_learning_queue SET expires_at=clock_timestamp()-interval '1 second'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    f.worker.dispatch_learning().await.unwrap();
    assert_eq!(status(&f, &c).await.0, "rejected");
    assert_eq!(decision(&f, &c).await["reason"], "judge_unavailable");
}

#[tokio::test]
async fn backlog_pass_dry_run_then_paced_resumable_batches() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    // Proposals saved before this release: owner candidates as the EX-07 front
    // door wrote them, a Metrix import waiting for owner action, and one no
    // judge can decide.
    let mut seeded = vec![];
    for content in [
        "Backlog one: the release notes live in docs/releases.",
        "Backlog two: CI runs on the memory-host runner.",
        "Backlog three: the worker restarts nightly at 03:00.",
        "Backlog four: imported from Metrix before the switch.",
        "Backlog five: a procedure no judge decides.",
    ] {
        seeded.push(id(&relay(&f, content, false, json!({"owner":true}))
            .await
            .unwrap()));
    }
    assert_eq!(f.count("memory_learning_queue").await, 0);
    sqlx::query("UPDATE memory_write_candidates SET owner_action_required=true WHERE id=$1")
        .bind(&seeded[3])
        .execute(&f.pool)
        .await
        .unwrap();
    // Candidate payloads are immutable: seed the procedural one as a new row.
    let procedural = format!("memcand_{}", Uuid::new_v4());
    sqlx::query("INSERT INTO memory_write_candidates(id,tenant_id,binding_id,actor_id,credential_id,admission_id,sensitivity,lineages,source_incarnations,target_id,target_revision,payload) SELECT $2,tenant_id,binding_id,actor_id,credential_id,admission_id,sensitivity,lineages,source_incarnations,target_id,target_revision,jsonb_set(jsonb_set(payload,'{proposal,record,kind}','\"procedural\"'),'{id}',to_jsonb($2::text)) FROM memory_write_candidates WHERE id=$1")
        .bind(&seeded[4])
        .bind(&procedural)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE memory_write_candidates SET status='rejected',revision=revision+1 WHERE id=$1",
    )
    .bind(&seeded[4])
    .execute(&f.pool)
    .await
    .unwrap();
    seeded[4] = procedural;
    let dry = f
        .store
        .judge_backlog(&f.scope, &f.fence, true, 2)
        .await
        .unwrap();
    assert_eq!(
        (
            &dry["waiting"],
            &dry["to_judge"],
            &dry["to_reject"],
            &dry["judge_applied"]
        ),
        (&json!(5), &json!(4), &json!(1), &json!(true)),
        "{dry}"
    );
    assert_eq!(f.count("memory_learning_queue").await, 0);
    assert_eq!(waiting(&f).await, 5);

    *f.fake.quality.lock().unwrap() = vote(0.9);
    let run = f
        .store
        .judge_backlog(&f.scope, &f.fence, false, 2)
        .await
        .unwrap();
    assert_eq!((&run["queued"], &run["remaining"]), (&json!(2), &json!(3)));
    judge(&f).await;
    for c in &seeded[..2] {
        let (state, _, result, _) = status(&f, c).await;
        assert_eq!(state, "promoted");
        // Nobody approved it as the owner: agent-authored, judge-trusted.
        let live = item(&f, result.as_deref().unwrap()).await;
        assert_eq!(
            (
                live.source_authority.as_str(),
                live.created_by_actor_type.as_str(),
                live.read_only
            ),
            ("agent", "agent", false)
        );
    }
    // Interrupted after queueing: a rerun skips what is already queued.
    let run = f
        .store
        .judge_backlog(&f.scope, &f.fence, false, 2)
        .await
        .unwrap();
    assert_eq!((&run["queued"], &run["remaining"]), (&json!(2), &json!(1)));
    let run = f
        .store
        .judge_backlog(&f.scope, &f.fence, false, 2)
        .await
        .unwrap();
    assert_eq!(
        (&run["rejected"], &run["remaining"]),
        (&json!(1), &json!(0))
    );
    judge(&f).await;
    assert_eq!(status(&f, &seeded[2]).await.0, "promoted");
    assert_eq!(status(&f, &seeded[3]).await.0, "promoted");
    assert_eq!(status(&f, &seeded[4]).await.0, "rejected");
    assert_eq!(waiting(&f).await, 0);
    let dry = f
        .store
        .judge_backlog(&f.scope, &f.fence, true, 2)
        .await
        .unwrap();
    assert_eq!(dry["waiting"], 0);
    // A binding without the judge applied refuses a run.
    sqlx::query(
        "DELETE FROM memory_provider_assignments WHERE surface='memory.distill_quality_judge'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    relay(
        &f,
        "Backlog six: waits for a judge.",
        false,
        json!({"owner":true}),
    )
    .await
    .unwrap();
    assert_eq!(
        f.store
            .judge_backlog(&f.scope, &f.fence, false, 2)
            .await
            .unwrap_err(),
        crate::memory::store::items::Error::Conflict
    );
}

#[tokio::test]
async fn host_forget_and_correct_act_on_exact_ids_and_report_the_outcome() {
    if skip() {
        return;
    }
    // EX-20: candidate ids are exact; the reply says what actually happened.
    let f = Fixture::new().await;
    let mut agent = f.scope.clone();
    agent.actor_id = Uuid::new_v4();
    agent.actor_kind = ActorKind::Agent;
    agent.capabilities = ["remember", "correct", "forget"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let credential = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'agent','fixture-'||$3::text,$4,$5,$6,false,now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(agent.binding_id).bind(agent.actor_id).bind(credential).bind(&agent.capabilities).bind(&agent.sensitivities).execute(&f.pool).await.unwrap();
    let host = HostAttestation {
        credential_id: credential,
        agent: "claude".into(),
    };
    let write = |key: &str, tool: &'static str, args: Value, promotion: HostPromotion| {
        let store = f.store.clone();
        let (agent, fence, host, key) =
            (agent.clone(), f.fence.clone(), host.clone(), key.to_owned());
        async move {
            store
                .host_write(&agent, &fence, &key, tool, &args, promotion, &host)
                .await
                .map(|reply| reply[tool].clone())
        }
    };
    let remember = |key: &'static str, content: &'static str, promotion| {
        write(
            key,
            "remember",
            json!({"content":content,"title":"Fixture fact"}),
            promotion,
        )
    };

    // A protected memory's forget is refused with its reason, not "archived".
    let refused = write(
        "forget-protected",
        "forget",
        json!({"memory_item_id":f.record.id}),
        HostPromotion::Judge,
    )
    .await
    .unwrap();
    assert_eq!(refused["outcome"], "refused", "{refused}");
    assert_eq!(refused["reason"], "protected_forget_is_owner_only");
    assert_eq!(item(&f, &f.record.id).await.status, "active");

    // A pending proposal is withdrawn by its candidate id, idempotently, and
    // the judge never decides it afterwards.
    let pending = remember(
        "pending",
        "The fixture build cache lives under target/fixture-cache.",
        HostPromotion::Judge,
    )
    .await
    .unwrap();
    assert_eq!(pending["outcome"], "queued", "{pending}");
    let pending = pending["candidate_id"].as_str().unwrap().to_string();
    for key in ["withdraw", "withdraw-again"] {
        let withdrawn = write(
            key,
            "forget",
            json!({"memory_item_id":pending}),
            HostPromotion::Judge,
        )
        .await
        .unwrap();
        assert_eq!(withdrawn["outcome"], "withdrawn", "{key}: {withdrawn}");
        assert_eq!(withdrawn["status"], "rejected", "{key}: {withdrawn}");
    }
    *f.fake.quality.lock().unwrap() = vote(0.95);
    judge(&f).await;
    assert_eq!(status(&f, &pending).await.0, "rejected");
    assert_eq!(decision(&f, &pending).await["reason"], "withdrawn_by_agent");
    // Correcting a withdrawn proposal is refused, never resolved elsewhere.
    let gone = write(
        "correct-withdrawn",
        "correct",
        json!({"memory_item_id":pending,"content":"x"}),
        HostPromotion::Judge,
    )
    .await
    .unwrap();
    assert_eq!(
        (gone["outcome"].as_str(), gone["reason"].as_str()),
        (Some("refused"), Some("candidate_withdrawn"))
    );

    // A live proposal's candidate id stands for the memory it created.
    let live = remember(
        "live",
        "The fixture deploy window is Tuesdays after 18:00 UTC.",
        HostPromotion::WriteTime,
    )
    .await
    .unwrap();
    assert_eq!(live["outcome"], "saved", "{live}");
    let memory = live["memory_item_id"].as_str().unwrap().to_string();
    let archived = write(
        "forget-live",
        "forget",
        json!({"memory_item_id":live["candidate_id"]}),
        HostPromotion::Judge,
    )
    .await
    .unwrap();
    assert_eq!(archived["outcome"], "archived", "{archived}");
    assert_eq!(archived["memory_item_id"], memory.as_str());

    // Correcting a pending proposal proposes the new text, then withdraws it.
    let draft = remember(
        "draft",
        "The fixture lint step runs clippy with warnings denied.",
        HostPromotion::Judge,
    )
    .await
    .unwrap();
    let draft = draft["candidate_id"].as_str().unwrap().to_string();
    let replaced = write("correct-draft", "correct", json!({"memory_item_id":draft,"content":"The fixture lint step runs clippy and rustfmt with warnings denied."}), HostPromotion::Judge)
        .await
        .unwrap();
    assert_eq!(replaced["outcome"], "replaced", "{replaced}");
    assert_eq!(replaced["withdrawn_candidate_id"], draft.as_str());
    let new = replaced["candidate_id"].as_str().unwrap();
    assert_ne!(new, draft);
    assert_eq!(status(&f, &draft).await.0, "rejected");
    assert_eq!(decision(&f, &draft).await["replaced_by"], new);

    // A pending correction is replaced by a correction of the same memory;
    // a pending forget request cannot be "corrected" into a save.
    let fix = write("fix", "correct", json!({"memory_item_id":f.record.id,"content":"The validation host uses the shared scratch cluster."}), HostPromotion::Judge)
        .await
        .unwrap();
    assert_eq!(fix["outcome"], "queued", "{fix}");
    let fix = fix["candidate_id"].as_str().unwrap().to_string();
    let refix = write("refix", "correct", json!({"memory_item_id":fix,"content":"The validation host uses the shared scratch cluster on port 5433."}), HostPromotion::Judge)
        .await
        .unwrap();
    assert_eq!(refix["outcome"], "replaced", "{refix}");
    assert_eq!(refix["supersedes_memory_item_id"], f.record.id.as_str());
    assert_eq!(status(&f, &fix).await.0, "rejected");
    let refused = refused["candidate_id"].as_str().unwrap();
    let not_a_save = write(
        "correct-forget",
        "correct",
        json!({"memory_item_id":refused,"content":"x"}),
        HostPromotion::Judge,
    )
    .await
    .unwrap();
    assert_eq!(not_a_save["outcome"], "refused", "{not_a_save}");

    // Anything that is not an exact id is refused; nothing is searched.
    for target in [
        "fixture build cache",
        "memcand_00000000-0000-0000-0000-000000000000",
    ] {
        let reply = write(
            target,
            "forget",
            json!({"memory_item_id":target}),
            HostPromotion::Judge,
        )
        .await;
        assert!(
            matches!(reply, Err(crate::memory::store::items::Error::NotFound)),
            "{target}: {reply:?}"
        );
    }
}

#[tokio::test]
async fn scheduled_legacy_review_routes_only_judgeable_proposals_and_preserves_owner_decisions() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let candidate = id(&relay(
        &f,
        "Legacy note: CI runs on memory-host.",
        false,
        json!({"owner":true}),
    )
    .await
    .unwrap());
    sqlx::query("UPDATE memory_write_candidates SET owner_action_required=true,created_at=clock_timestamp()-interval '25 hours' WHERE id=$1").bind(&candidate).execute(&f.pool).await.unwrap();
    let quality = crate::memory::quality::Quality::new(f.store.clone());
    quality.tick(&f.scope, &f.fence).await.unwrap();
    assert!(!sqlx::query_scalar::<_, bool>(
        "SELECT active FROM memory_quality_alarms WHERE code='owner_review_waiting'"
    )
    .fetch_one(&f.pool)
    .await
    .unwrap());
    let protected = format!("memcand_{}", Uuid::new_v4());
    sqlx::query("INSERT INTO memory_write_candidates(id,tenant_id,binding_id,actor_id,credential_id,admission_id,sensitivity,lineages,source_incarnations,target_id,target_revision,owner_action_required,payload,created_at) SELECT $2,tenant_id,binding_id,actor_id,credential_id,admission_id,sensitivity,lineages,source_incarnations,target_id,target_revision,true,jsonb_set(jsonb_set(payload,'{proposal,forget}','true'),'{id}',to_jsonb($2::text)),created_at FROM memory_write_candidates WHERE id=$1")
        .bind(&candidate).bind(&protected).execute(&f.pool).await.unwrap();

    quality.tick(&f.scope, &f.fence).await.unwrap();
    assert_eq!(f.count("memory_learning_queue").await, 1);
    assert_eq!(status(&f, &candidate).await.0, "pending");
    assert_eq!(status(&f, &protected).await.0, "pending");
    quality.tick(&f.scope, &f.fence).await.unwrap();
    assert_eq!(f.count("memory_learning_queue").await, 1);
    let pulse: Value =
        sqlx::query_scalar("SELECT report FROM memory_quality_runs WHERE kind='pulse'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        pulse["review_routing"]["retained_for_owner"]["protected_forget_is_owner_only"],
        1
    );
    *f.fake.quality.lock().unwrap() = vote(0.9);
    judge(&f).await;
    assert_eq!(status(&f, &candidate).await.0, "promoted");
    assert_eq!(status(&f, &protected).await.0, "pending");
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM memory_write_reviews WHERE candidate_id=$1"
        )
        .bind(&protected)
        .fetch_one(&f.pool)
        .await
        .unwrap(),
        0
    );
    // Only the genuine owner-only decision keeps the owner alarm active.
    quality.tick(&f.scope, &f.fence).await.unwrap();
    assert!(sqlx::query_scalar::<_, bool>(
        "SELECT active FROM memory_quality_alarms WHERE code='owner_review_waiting'"
    )
    .fetch_one(&f.pool)
    .await
    .unwrap());
}

#[tokio::test]
async fn save_judge_dispatches_and_finishes_while_background_queue_is_full() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    sqlx::query("UPDATE memory_job_limits SET max_pending=1")
        .execute(&f.pool)
        .await
        .unwrap();
    let background = f.submit(Options::default()).await;
    let saved = relay(
        &f,
        "Priority: run saves before backlogged extraction.",
        false,
        json!({}),
    )
    .await
    .unwrap();
    // Advance the existing 60-second client-promotion grace period.
    sqlx::query("UPDATE memory_learning_queue SET available_at=clock_timestamp()")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(f.worker.dispatch_saves().await.unwrap(), 1);
    let claim = f.worker.claim().await.unwrap().unwrap();
    assert_eq!(claim.submission.kind, "memory.agent_write_judge");
    f.worker.execute(claim).await.unwrap();
    assert_eq!(
        status(&f, saved["candidate"]["id"].as_str().unwrap())
            .await
            .0,
        "promoted"
    );
    assert_eq!(f.state(background).await.0, "queued");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
}
