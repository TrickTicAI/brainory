use super::*;

#[tokio::test]
async fn concurrent_session_recalls_keep_learning_writes_and_read_only_sharing() {
    let mut f = fixture().await;
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs[0] = 2;
    let session_query = || Recall {
        session_id: Some(Uuid::new_v4()),
        ..query()
    };
    f.retrieval
        .recall(&f.scope, &f.fence, session_query(), false)
        .await
        .unwrap();
    let first_query = session_query();
    let held = f
        .retrieval
        .query_gate(&f.scope, &f.fence, &first_query, false, Purpose::Recall)
        .await
        .unwrap();
    // A learning recall must wait before reading its source snapshot, never
    // admit another shared reader that will also try to upgrade at delivery.
    assert!(tokio::time::timeout(
        Duration::from_millis(100),
        f.retrieval
            .query_gate(&f.scope, &f.fence, &session_query(), false, Purpose::Recall)
    )
    .await
    .is_err());
    held.commit().await.unwrap();
    let (one, two) = tokio::join!(
        f.retrieval.recall(&f.scope, &f.fence, first_query, false),
        f.retrieval
            .recall(&f.scope, &f.fence, session_query(), false),
    );
    assert!(!one.unwrap()["memory_item_ids"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(!two.unwrap()["memory_item_ids"]
        .as_array()
        .unwrap()
        .is_empty());
    let receipts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let feedback: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_feedback WHERE binding_id=$1 AND source='repeat_recall.v1'",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(receipts, 3);
    assert_eq!(
        feedback, 2,
        "both concurrent recalls preserve repeat-session learning"
    );
    sqlx::query("UPDATE memory_item_store_state SET mode='read_only',policy_epochs=ARRAY[3,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fence.mode = Mode::ReadOnly;
    f.fence.policy_epochs[0] = 3;
    let held = f
        .retrieval
        .query_gate(&f.scope, &f.fence, &session_query(), false, Purpose::Recall)
        .await
        .unwrap();
    // A session ID alone must not serialize read-only recalls.
    tokio::time::timeout(
        Duration::from_secs(1),
        f.retrieval
            .recall(&f.scope, &f.fence, session_query(), false),
    )
    .await
    .unwrap()
    .unwrap();
    held.commit().await.unwrap();
}

#[tokio::test]
async fn concurrent_cache_miss_delivers_while_another_publisher_is_open() {
    let f = fixture().await;
    let warm = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    let (key, selection): (String, Value) = sqlx::query_as(
        "SELECT cache_key,selection FROM memory_retrieval_cache WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE memory_retrieval_cache SET expires_at=clock_timestamp()-interval '1 second' WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let mut publisher = f.retrieval.gate(&f.scope, &f.fence).await.unwrap();
    Retrieval::cache(
        &mut publisher,
        &key,
        &serde_json::from_value(selection).unwrap(),
    )
    .await
    .unwrap();
    // The expired row's replacement is still uncommitted. This recall must do
    // its real selection and receipt work, without waiting for that cache row.
    let concurrent = tokio::time::timeout(
        Duration::from_secs(1),
        f.retrieval.recall(&f.scope, &f.fence, query(), false),
    )
    .await
    .expect("a cache publisher cannot serialize recall delivery")
    .unwrap();
    assert_eq!(concurrent["cache_hit"], false);
    assert_eq!(concurrent["memory_item_ids"], warm["memory_item_ids"]);
    let receipts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(receipts, 2, "both recalls retain their durable receipts");
    publisher.commit().await.unwrap();
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, query(), false)
            .await
            .unwrap()["cache_hit"],
        true
    );
}

#[tokio::test]
async fn lexical_cache_budget_and_abstention() {
    let f = fixture().await;
    let r = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 1);
    assert_eq!(r["semantic_available"], false);
    assert_eq!(r["degraded"], true);
    assert_eq!(r["items"][0]["sources"][0]["source_id"], "external-run-1");
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, query(), false)
            .await
            .unwrap()["cache_hit"],
        true
    );
    let q = Recall {
        query: "unanswerablequuxxyz".into(),
        ..query()
    };
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, q, false)
            .await
            .unwrap()["items"],
        json!([])
    );
    let mut q = query();
    q.budget.max_chars = Some(1);
    let r = f
        .retrieval
        .recall(&f.scope, &f.fence, q, false)
        .await
        .unwrap();
    assert_eq!(r["items"][0]["title"].as_str().unwrap().chars().count(), 1);
    assert_eq!(r["items"][0]["content"], "");
}
#[tokio::test]
async fn mcp_discovery_direct_previous_and_virtual_roundtrip() {
    let f = fixture().await;
    for method in ["recall", "tools/call"] {
        let params = if method == "recall" {
            serde_json::to_value(query()).unwrap()
        } else {
            json!({"name":"recall","arguments":query()})
        };
        let r = f
            .retrieval
            .dispatch_retrieval(request(
                &f,
                "/api/v1/memory/mcp",
                json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
            ))
            .await
            .unwrap();
        assert!(r.body.get("error").is_none(), "{}", r.body);
        let recall = if method == "recall" {
            &r.body["result"]["recall"]
        } else {
            &r.body["result"]["structuredContent"]["recall"]
        };
        assert_eq!(recall["memory_item_ids"][0], f.record.id);
    }
    let r = f
        .retrieval
        .dispatch_retrieval(request(
            &f,
            "/api/v1/memory/mcp/read-only",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        ))
        .await
        .unwrap();
    assert_eq!(r.body["result"]["tools"].as_array().unwrap().len(), 1);
    let mut list = request(&f, "/api/v1/memories", Value::Null);
    list.method = "GET".into();
    list.query = Some("query=synthetic&include_content=true".into());
    let r = f.retrieval.dispatch_retrieval(list).await.unwrap();
    let path = r.body["files"][0]["path"].as_str().unwrap();
    let mut read = request(&f, &format!("/api/v1/memories/{path}"), Value::Null);
    read.method = "GET".into();
    let r = f.retrieval.dispatch_retrieval(read).await.unwrap();
    assert!(r.body["file"]["content"]
        .as_str()
        .unwrap()
        .contains(&f.record.content));
}
#[tokio::test]
async fn off_wrong_scope_and_workspace_omission_non_disclosure() {
    let mut f = empty_fixture().await;
    let mut other = f.record.clone();
    other.id = "mem_other".into();
    other.lineage_id = Uuid::new_v4();
    let workspace = Uuid::new_v4();
    let observation = Uuid::new_v4();
    other.provenance_completeness = Completeness::Verified;
    other.applicability = Applicability::Workspace {
        observation: Observation {
            id: observation,
            workspace_id: workspace,
            repository_id: f.scope.repository_id.unwrap(),
            host_id: Uuid::new_v4(),
            commit_oid: None,
            branch_ref: None,
            dirty: false,
            source_sequence: 1,
        },
    };
    let mut v = version(other);
    v.sources[0].id = "source-other".into();
    import(&f, vec![version(f.record.clone()), v])
        .await
        .unwrap();
    let r = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    assert!(!r.to_string().contains("mem_other"));
    let q = Recall {
        workspace_id: Some(workspace),
        observation_id: Some(observation),
        ..query()
    };
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, q, false)
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let mut scope = f.scope.clone();
    scope.tenant_id = Uuid::new_v4();
    assert_eq!(
        f.retrieval
            .recall(&scope, &f.fence, query(), false)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    sqlx::query("UPDATE memory_item_store_state SET mode='off',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, query(), false)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    f.fence.mode = Mode::Off;
    f.fence.policy_epochs[0] = 2;
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, query(), false)
            .await
            .unwrap_err(),
        Error::Denied
    );
}
#[test]
fn frozen_rank_expansion_noise_floor_and_spaces() {
    assert!(rank::expanded_memory_query_text("checks before push").contains("validation"));
    assert_eq!(
        rank::memory_abstention_score(Some(0.51), None, None, false),
        None
    );
    assert_eq!(
        rank::memory_abstention_score(Some(0.8), None, None, false),
        Some(0.8)
    );
    // Only the measured Voyage space changes the legacy cutoffs.
    assert_eq!(
        rank::space_calibration(None),
        rank::LEGACY_SPACE_CALIBRATION
    );
    assert_eq!(
        rank::space_calibration(Some("voyage:voyage-4")),
        rank::LEGACY_SPACE_CALIBRATION
    );
    let voyage = rank::space_calibration(Some("openrouter-voyage:voyageai/voyage-4-large"));
    assert_eq!(voyage, rank::VOYAGE_4_LARGE_SPACE_CALIBRATION);
    assert_eq!(
        rank::memory_abstention_score_with(voyage.noise_floor, Some(0.3), None, None, false),
        Some(0.3)
    );
    let s = super::races::space();
    let mut e = provider::Embedding {
        space: s.clone(),
        vector: vec![1.0, 0.0],
    };
    assert!(provider::compatible(&e, &s));
    e.space.revision = "other".into();
    assert!(!provider::compatible(&e, &s));
    e.space = s.clone();
    e.vector = vec![f64::NAN, 0.0];
    assert!(!provider::compatible(&e, &s));
}

#[tokio::test]
async fn all_eight_discovery_legacy_alias_and_readonly_dispatch() {
    let mut f = fixture().await;
    f.scope.capabilities.extend(
        [
            "remember",
            "forget",
            "memory.mark_useful",
            "memory.request_promotion",
            "memory.promotion_status",
            "memory.execute_promotion",
        ]
        .map(str::to_string),
    );
    sqlx::query(
        "UPDATE memory_facade_grants SET capabilities=$2,legacy_memory_v1=true WHERE id=$1",
    )
    .bind(f.grant)
    .bind(&f.scope.capabilities)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs[0] = 2;
    let r = f
        .retrieval
        .dispatch_retrieval(request(
            &f,
            "/api/v1/memory/mcp",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        ))
        .await
        .unwrap();
    assert_eq!(r.body["result"]["tools"].as_array().unwrap().len(), 8);
    for name in [
        "remember",
        "correct",
        "forget",
        "memory.mark_useful",
        "memory.request_promotion",
        "memory.promotion_status",
        "memory.execute_promotion",
    ] {
        let r=f.retrieval.dispatch_retrieval(request(&f,"/api/v1/memory/mcp/read-only",json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":{}}}))).await.unwrap();
        assert_eq!(r.body["error"]["code"], -32601);
    }
    sqlx::query("UPDATE memory_facade_grants SET legacy_memory_v1=false WHERE id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await
        .unwrap();
    let r = f
        .retrieval
        .dispatch_retrieval(request(
            &f,
            "/api/v1/memory/mcp",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        ))
        .await
        .unwrap();
    assert_eq!(r.body["result"]["tools"].as_array().unwrap().len(), 7);
}

#[tokio::test]
async fn erasure_scrubs_vectors_cache_and_blocks_historical_replay() {
    use crate::memory::store::items::{family::Selector, Confirmation};
    let mut f = fixture().await;
    super::races::provider(&mut f, false, false).await;
    let r = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    let snapshot: Snapshot = serde_json::from_value(r["snapshot"].clone()).unwrap();
    let selector = Selector::Item {
        id: f.record.id.clone(),
    };
    let p = f
        .store
        .preview_erasure(&f.scope, &f.fence, selector.clone())
        .await
        .unwrap();
    f.store
        .fence(
            &f.scope,
            &f.fence,
            selector,
            Confirmation {
                preview_id: p.id,
                digest: p.digest,
            },
            Uuid::new_v4(),
            1,
        )
        .await
        .unwrap();
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_cache WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_vectors WHERE tenant_id=$1")
            .bind(f.scope.tenant_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    assert!(sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,1,$3,ARRAY[1.0,0.0]::double precision[])").bind(f.scope.tenant_id).bind(&f.record.id).bind(serde_json::to_value(super::races::space()).unwrap()).execute(&f.pool).await.is_err());
    let receipts = f
        .retrieval
        .export_receipts(
            &f.scope,
            &Fence {
                deletion_watermark: 1,
                ..f.fence.clone()
            },
            None,
        )
        .await
        .unwrap();
    assert!(!receipts.to_string().contains(&f.record.id));
    f.fence.deletion_watermark = 1;
    let q = Recall {
        as_of: Some(f.record.recorded_from.clone()),
        ..query()
    };
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, q, false)
            .await
            .unwrap()["items"],
        json!([])
    );
    assert_eq!(
        f.retrieval
            .replay(&f.scope, &f.fence, query(), &snapshot, false)
            .await
            .unwrap_err(),
        Error::Unavailable
    );
}

#[tokio::test]
async fn virtual_write_is_guarded_capture_and_idempotent() {
    let mut f = fixture().await;
    let mut req = request(
        &f,
        "/api/v1/memories",
        json!({"title":"File proposal","content":"A synthetic reviewed file observation","path":"notes.md"}),
    );
    req.idempotency_key = Some("file-create".into());
    assert_eq!(
        f.retrieval
            .dispatch_retrieval(req.clone())
            .await
            .unwrap_err(),
        Error::Denied
    );
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs[0] = 2;
    req.fence = f.fence.clone();
    let result = f.retrieval.dispatch_retrieval(req.clone()).await.unwrap();
    assert_eq!(result.body["review_required"], true);
    assert_eq!(
        result.body,
        f.retrieval.dispatch_retrieval(req).await.unwrap().body
    );
    let path = result.body["file"]["path"].as_str().unwrap();
    let mut read = request(&f, &format!("/api/v1/memories/{path}"), Value::Null);
    read.method = "GET".into();
    assert_eq!(
        f.retrieval.dispatch_retrieval(read).await.unwrap().body["file"]["id"],
        result.body["candidate_id"]
    );
}

#[tokio::test]
async fn candidate_tier_is_labeled_after_trusted_results() {
    use crate::memory::candidates::Proposal;
    let mut f = fixture().await;
    f.scope.capabilities.push("memory.manage_cases".into());
    sqlx::query("UPDATE memory_facade_grants SET capabilities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs[0] = 2;
    let mut record = f.record.clone();
    record.title = "Synthetic candidate".into();
    record.read_only = false;
    record.pinned = false;
    record.trust_tier = "derived_untrusted".into();
    record.source_authority = "agent".into();
    record.review_status = "pending".into();
    record.created_by_actor_type = "agent".into();
    record.policy_epochs = f.fence.policy_epochs.clone();
    let observation = Observation {
        id: Uuid::new_v4(),
        workspace_id: Uuid::new_v4(),
        repository_id: f.scope.repository_id.unwrap(),
        host_id: Uuid::new_v4(),
        commit_oid: None,
        branch_ref: None,
        dirty: false,
        source_sequence: 1,
    };
    record.applicability = Applicability::Workspace {
        observation: observation.clone(),
    };
    record.provenance_completeness = Completeness::Verified;
    let mut agent = f.scope.clone();
    agent.actor_id = Uuid::new_v4();
    agent.actor_kind = ActorKind::Agent;
    agent.capabilities = vec!["remember".into()];
    let credential = Uuid::new_v4();
    let admission = Uuid::new_v4();
    let sources = version(record.clone()).sources;
    let ids: Vec<_> = sources.iter().map(|s| s.incarnation_id).collect();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'agent','fixture-'||$3::text,$4,$5,$6,false,now()+interval '1 hour')").bind(Uuid::new_v4()).bind(agent.binding_id).bind(agent.actor_id).bind(credential).bind(&agent.capabilities).bind(&agent.sensitivities).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_write_admissions(id,binding_id,actor_id,credential_id,fence,observation,sources,source_incarnations,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,now()+interval '1 hour')").bind(admission).bind(agent.binding_id).bind(agent.actor_id).bind(credential).bind(serde_json::to_value(&f.fence).unwrap()).bind(serde_json::to_value(&observation).unwrap()).bind(serde_json::to_value(&sources).unwrap()).bind(&ids).execute(&f.pool).await.unwrap();
    let proposal = Proposal {
        record,
        sources,
        target: None,
        admission_id: Some(admission),
        forget: false,
    };
    let c = f
        .store
        .create_candidate(&agent, &f.fence, "candidate-tier", proposal)
        .await
        .unwrap();
    let r = f
        .retrieval
        .recall(
            &f.scope,
            &f.fence,
            Recall {
                workspace_id: Some(observation.workspace_id),
                observation_id: Some(observation.id),
                ..query()
            },
            false,
        )
        .await
        .unwrap();
    assert_eq!(r["items"][0]["record_kind"], "item");
    assert_eq!(r["items"][1]["record_kind"], "candidate", "{r}");
    assert_eq!(r["items"][1]["id"], c["candidate"]["id"]);
    assert_eq!(r["items"][1]["requires_confirmation"], true);
    // A failed recall can include pending candidates. It remains reviewable and
    // replayable, and candidate-source erasure closes every copied case/effect.
    let quality = crate::memory::quality::Quality::new(f.store.clone());
    let case = crate::memory::quality::Case {
        source_receipt: serde_json::from_value(r["recall_id"].clone()).unwrap(),
        query: Recall {
            workspace_id: Some(observation.workspace_id),
            observation_id: Some(observation.id),
            ..query()
        },
        expected_ids: vec![c["candidate"]["id"].as_str().unwrap().into()],
        expected_abstention: false,
        reviewed: true,
        review_note: "Owner-reviewed candidate-tier regression".into(),
    };
    let saved = quality
        .save_case_with_key(
            &f.scope,
            &f.fence,
            "candidate-regression",
            None,
            0,
            case.clone(),
        )
        .await
        .unwrap();
    assert_eq!(
        saved,
        quality
            .save_case_with_key(&f.scope, &f.fence, "candidate-regression", None, 0, case)
            .await
            .unwrap()
    );
    let case_id = serde_json::from_value(saved["id"].clone()).unwrap();
    assert_eq!(
        quality
            .current_case(&f.scope, &f.fence, case_id, 1)
            .await
            .unwrap()["passed"],
        true
    );
    assert_eq!(
        quality.cases(&f.scope, &f.fence).await.unwrap()["cases"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    use crate::memory::jobs::family::Family;
    let evidence = crate::memory::evidence::Evidence::new(f.store.clone(), false);
    assert!(evidence
        .export_page(&f.scope, &f.fence, None)
        .await
        .unwrap()["rows"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["kind"] == "recall_case" && !r["payload"]["query"].is_null()));
    let job = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,source_incarnation,lineage_id) VALUES($1,$2,$3,1,$4,gen_random_uuid())")
        .bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(job).bind(ids[0]).execute(&f.pool).await.unwrap();
    assert!(quality.cases(&f.scope, &f.fence).await.unwrap()["cases"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(evidence
        .verify_absent(&f.scope, &f.fence, job)
        .await
        .unwrap());
    let retained: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_effect_receipts WHERE binding_id=$1 AND payload->>'id'=$2",
    )
    .bind(f.scope.binding_id)
    .bind(case_id.to_string())
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(retained, 0);
}

#[tokio::test]
async fn sensitivity_injection_and_current_asof_are_prefiltered() {
    use crate::memory::store::items::Edit;
    let f = empty_fixture().await;
    let mut hidden = f.record.clone();
    hidden.id = "mem_sensitive".into();
    hidden.lineage_id = Uuid::new_v4();
    hidden.sensitivity = "sensitive".into();
    // Import with a separate explicit fixture grant, then narrow it before recall.
    let mut privileged = f.scope.clone();
    privileged.sensitivities.push("sensitive".into());
    sqlx::query("UPDATE memory_facade_grants SET sensitivities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&privileged.sensitivities)
        .execute(&f.pool)
        .await
        .unwrap();
    let mut attack = f.record.clone();
    attack.id = "mem_attack".into();
    attack.lineage_id = Uuid::new_v4();
    attack.instruction_risk = "high".into();
    attack.verified_at = None;
    let mut versions = vec![version(f.record.clone()), version(hidden), version(attack)];
    for (i, v) in versions.iter_mut().enumerate() {
        v.sources[0].id = format!("source-{i}");
    }
    f.store
        .import_fixture(
            &privileged,
            &f.fence,
            FixturePage {
                schema: FIXTURE_SCHEMA.into(),
                source_revision: SOURCE_REVISION.into(),
                snapshot_revision: 1,
                deletion_watermark: 0,
                items: versions,
                erased: vec![],
                next_after: None,
            },
        )
        .await
        .unwrap();
    sqlx::query("UPDATE memory_facade_grants SET sensitivities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.sensitivities)
        .execute(&f.pool)
        .await
        .unwrap();
    let r = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    assert!(!r.to_string().contains("mem_sensitive"));
    assert!(!r.to_string().contains("mem_attack"));
    let mut replacement = f.record.clone();
    replacement.content = "Updated synthetic durable fact".into();
    let changed = f
        .store
        .edit(
            &f.scope,
            &f.fence,
            &f.record.id,
            Uuid::new_v4(),
            "update",
            Edit {
                expected_revision: 1,
                replacement,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
    let q = Recall {
        as_of: Some(f.record.recorded_from.clone()),
        ..query()
    };
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, q, false)
            .await
            .unwrap()["items"][0]["id"],
        f.record.id
    );
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, query(), false)
            .await
            .unwrap()["items"][0]["id"],
        changed.item_id
    );
}

#[test]
fn usefulness_decay_bounds_ignore_retired_labels() {
    let mut r = crate::memory::domain::tests::record();
    let at = timestamp(&r.recorded_from).unwrap();
    r.extensions.insert("usefulness_score".into(), json!(1.0));
    assert!((rank::policy_multiplier(&r, at) - 1.35).abs() < 0.001);
    r.metadata = json!({"retired_label":"implicit.v1","label":-1.0});
    assert!((rank::policy_multiplier(&r, at) - 1.35).abs() < 0.001);
    r.extensions.insert("usefulness_score".into(), json!(-1.0));
    assert!((rank::policy_multiplier(&r, at) - 0.65).abs() < 0.001);
    assert!((rank::policy_multiplier(&r, at + time::Duration::days(365)) - 0.325).abs() < 0.001);
}
