use super::*;
#[tokio::test]
async fn preview_cost_confirmation_idempotent_backfill_and_settings_do_not_queue() {
    let f = Fixture::new(2).await;
    let revision = f.ready(256).await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_jobs")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    let calls = f.fake.calls.load(Ordering::SeqCst);
    let preview = f.preview(revision).await;
    assert_eq!(preview["work"]["eligible_items"], 2);
    assert_eq!(preview["work"]["maximum_cost_microusd"], 40);
    assert_eq!(preview["activation_allowed"], true);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
    let request = f.request(
        "POST",
        "/api/memory/v1/embeddings/reindexes",
        0,
        confirm(&preview),
    );
    let result = f.service.dispatch(request.clone()).await;
    assert_eq!(result.status, 200, "{}", result.body);
    let run = id(&result.body);
    let replay = f.service.dispatch(request).await;
    assert_eq!(result.receipt_id, replay.receipt_id);
    assert_eq!(result.body, replay.body);
    f.drain().await;
    let status = f.status(run).await;
    assert_eq!(status["state"], "ready");
    assert_eq!(status["progress"]["indexed"], 2);
    assert_eq!(status["read_space"], Value::Null);
    assert_eq!(status["current_missing_vectors"], 0);
    let checkpoints: Vec<(i64, String)> =
        sqlx::query_as("SELECT checkpoint,state FROM memory_jobs ORDER BY id")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert!(checkpoints
        .iter()
        .all(|(checkpoint, state)| *checkpoint == 1 && state == "succeeded"));
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls + 2);
    let second = f.activate(revision).await;
    assert_eq!(second["state"], "ready");
    assert_eq!(second["progress"]["indexed"], 2);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls + 2);
    let vectors: Vec<usize> =
        sqlx::query_scalar::<_, i32>("SELECT cardinality(embedding) FROM memory_retrieval_vectors")
            .fetch_all(&f.pool)
            .await
            .unwrap()
            .into_iter()
            .map(|d| d as usize)
            .collect();
    assert_eq!(vectors, vec![256, 256]);
}
#[tokio::test]
async fn cancel_resume_and_checkpoint_replay_reuse_a_successful_effect() {
    let f = Fixture::new(2).await;
    let revision = f.ready(256).await;
    let run = id(&f.activate(revision).await);
    let paused = f
        .ok("POST", &format!("/reindexes/{run}/cancel"), 1, Value::Null)
        .await;
    assert_eq!(paused["state"], "paused");
    assert!(f.worker.claim().await.unwrap().is_none());
    f.ok(
        "POST",
        &format!("/reindexes/{run}/resume"),
        paused["revision"].as_i64().unwrap(),
        Value::Null,
    )
    .await;
    // Interrupt the handler after durable provider acknowledgement, before the
    // vector/checkpoint transaction. The resumed worker reuses its receipt.
    let mut registry = crate::memory::jobs::registry::Registry::default();
    registry
        .register(
            crate::memory::jobs::registry::Descriptor {
                kind: KINDS[0],
                capability: "memory.manage_models",
                purpose: crate::memory::jobs::registry::PurposeClass::Management,
            },
            Arc::new(Interrupted(f.service.clone())),
        )
        .unwrap();
    let interrupted = Worker::new(f.pool.clone(), AuthoritySelection::OwnedFixture, registry);
    let c = interrupted.claim().await.unwrap().unwrap();
    assert!(interrupted.execute(c).await.is_err());
    let calls = f.fake.calls.load(Ordering::SeqCst);
    let s = f.status(run).await;
    let paused = f
        .ok(
            "POST",
            &format!("/reindexes/{run}/cancel"),
            s["revision"].as_i64().unwrap(),
            Value::Null,
        )
        .await;
    f.ok(
        "POST",
        &format!("/reindexes/{run}/resume"),
        paused["revision"].as_i64().unwrap(),
        Value::Null,
    )
    .await;
    let c = f.worker.claim().await.unwrap().unwrap();
    f.worker.execute(c).await.unwrap();
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
    f.drain().await;
    assert_eq!(f.status(run).await["progress"]["indexed"], 2);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls + 1);
}
struct Interrupted(Reindex);
#[async_trait::async_trait]
impl crate::memory::jobs::registry::Handler for Interrupted {
    async fn execute(
        &self,
        ctx: &crate::memory::jobs::Context,
        payload: &Value,
    ) -> std::result::Result<
        crate::memory::jobs::registry::Step,
        crate::memory::jobs::registry::Failure,
    > {
        crate::memory::jobs::registry::Handler::execute(&self.0, ctx, payload).await
    }
    async fn commit(
        &self,
        _: &mut Transaction<'static, Postgres>,
        _: &Reference,
        _: &Value,
    ) -> crate::memory::jobs::Result<()> {
        Err(crate::memory::jobs::Error::Unavailable)
    }
}
#[tokio::test]
async fn uncertain_rate_limited_or_bad_outputs_are_not_automatically_repaid() {
    for behavior in [1, 2, 4, 5] {
        let f = Fixture::new(1).await;
        let revision = f.ready(256).await;
        f.fake.behavior.store(behavior, Ordering::SeqCst);
        let run = id(&f.activate(revision).await);
        let before = f.fake.calls.load(Ordering::SeqCst);
        f.drain().await;
        let status = f.status(run).await;
        assert_eq!(status["job"]["state"], "failed");
        assert_eq!(status["progress"]["indexed"], 0);
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
        let resume = f
            .call(
                "POST",
                &format!("/reindexes/{run}/resume"),
                status["revision"].as_i64().unwrap(),
                Value::Null,
            )
            .await;
        assert_eq!(resume.status, 503);
        assert_eq!(resume.body["code"], "outcome_unknown");
        assert!(f.worker.claim().await.unwrap().is_none());
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
    }
}
#[tokio::test]
async fn separate_spaces_shadow_read_switch_and_rollback_use_exact_assignment() {
    let f = Fixture::new(2).await;
    let old_rev = f.ready(256).await;
    let old = id(&f.activate(old_rev).await);
    f.drain().await;
    let old_space = id(&f.status(old).await["space"]);
    f.switch(old, None, false).await;
    let new_rev = f.ready(512).await;
    let target = id(&f.activate(new_rev).await);
    f.drain().await;
    let target_space = id(&f.status(target).await["space"]);
    assert_ne!(old_space, target_space);
    let status = f.ok("GET", "/status", 0, Value::Null).await;
    assert_eq!(status["read_space"]["encoding"]["dimensions"], 256);
    assert_eq!(status["active_assignment"]["space"]["dimensions"], 512);
    let handle = f
        .providers
        .bind_model(
            &f.scope,
            &f.fence,
            memory_protocol::memory::providers::Surface::Embedding,
        )
        .await
        .unwrap();
    assert!(handle.cloud());
    let mut registry = crate::memory::jobs::registry::Registry::default();
    registry
        .register(
            crate::memory::jobs::registry::Descriptor {
                kind: "memory.setup_verify",
                capability: "memory.manage_models",
                purpose: crate::memory::jobs::registry::PurposeClass::Setup,
            },
            Arc::new(ReadAssignment(handle)),
        )
        .unwrap();
    let read_worker = Worker::new(f.pool.clone(), AuthoritySelection::OwnedFixture, registry);
    read_worker
        .submit(memory_protocol::memory::jobs::Submission {
            version: 1,
            kind: "memory.setup_verify".into(),
            reference: Reference {
                scope: f.scope.clone(),
                fence: f.fence.clone(),
                egress_revision: 1,
                workspace_id: None,
                observation_id: None,
                sources: vec![],
                purpose: Purpose::Setup,
            },
            idempotency_key: Uuid::new_v4(),
            payload: Value::Null,
        })
        .await
        .unwrap();
    assert!(read_worker.run_one().await.unwrap());
    let expected = f.status(old).await;
    assert_eq!(
        f.fake.seen.lock().unwrap().last().unwrap().1,
        expected["space"]["assignment"]["space"].as_str().unwrap()
    );
    let spaces:Vec<(i32,i64)>=sqlx::query_as("SELECT cardinality(embedding),count(*) FROM memory_retrieval_vectors GROUP BY cardinality(embedding) ORDER BY 1").fetch_all(&f.pool).await.unwrap();
    assert_eq!(spaces, vec![(256, 2), (512, 2)]);
    let p = f
        .ok(
            "POST",
            "/shadow-preview",
            0,
            json!({"reindex_id":target,"query":"Synthetic reviewed comparison","top_k":2}),
        )
        .await;
    assert_eq!(p["work"]["provider_calls"], 2);
    assert_eq!(p["work"]["maximum_cost_microusd"], 40);
    let shadow = id(&f.ok("POST", "/shadows", 0, confirm(&p)).await);
    f.drain().await;
    let comparison = f
        .ok("GET", &format!("/shadows/{shadow}"), 0, Value::Null)
        .await;
    assert_eq!(comparison["state"], "succeeded");
    assert_eq!(comparison["result"]["common_items"], 2);
    assert_eq!(comparison["result"]["quality"], "unqualified");
    let observed = f.fake.seen.lock().unwrap().clone();
    let queries = observed
        .iter()
        .filter(|(_, _, purpose)| purpose == "query")
        .skip(1) // The read resolver was exercised before the shadow pair.
        .collect::<Vec<_>>();
    assert_eq!(queries.len(), 2);
    assert_ne!(queries[0].1, queries[1].1);
    f.switch(target, Some(shadow), false).await;
    f.switch(old, Some(shadow), true).await;
    let status = f.ok("GET", "/status", 0, Value::Null).await;
    assert_eq!(status["read_space"]["id"], json!(old_space));
    sqlx::query("UPDATE memory_embedding_shadows SET created_at=clock_timestamp()-interval '16 minutes' WHERE id=$1")
        .bind(shadow).execute(&f.pool).await.unwrap();
    let expired = f
        .ok("GET", &format!("/shadows/{shadow}"), 0, Value::Null)
        .await;
    assert_eq!(expired["state"], "needs_refresh");
    assert_eq!(expired["result"], Value::Null);
    let status = f.status(target).await;
    let stale = f.call("POST", "/read-space", status["read_revision"].as_i64().unwrap(),
        json!({"space_id":target_space,"reindex_id":target,"shadow_id":shadow,"digest":status["switch_digest"]})).await;
    assert_eq!(stale.status, 409);
    // Authorization changes hide cached source IDs even before cache cleanup.
    sqlx::query("UPDATE memory_embedding_shadows SET created_at=clock_timestamp() WHERE id=$1")
        .bind(shadow)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_facade_grants SET revision=revision+1 WHERE id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await
        .unwrap();
    let mut request = f.request(
        "GET",
        &format!("/api/memory/v1/embeddings/shadows/{shadow}"),
        0,
        Value::Null,
    );
    request.scope.grant_revision += 1;
    let changed = f.service.dispatch(request).await;
    assert_eq!(changed.status, 200, "{}", changed.body);
    assert_eq!(changed.body["result"], Value::Null);
}

struct ReadAssignment(Arc<dyn crate::memory::ports::Model>);
#[async_trait::async_trait]
impl crate::memory::jobs::registry::Handler for ReadAssignment {
    async fn execute(
        &self,
        ctx: &crate::memory::jobs::Context,
        _: &Value,
    ) -> std::result::Result<
        crate::memory::jobs::registry::Step,
        crate::memory::jobs::registry::Failure,
    > {
        let result = ctx
            .model(
                self.0.as_ref(),
                "memory.embedding",
                &json!({"texts":["Synthetic read query"],"purpose":"query","dimensions":256}),
            )
            .await?;
        let encoded: Encoded = serde_json::from_value(result.clone()).unwrap();
        assert_eq!(encoded.vectors[0].len(), 256);
        Ok(crate::memory::jobs::registry::Step { done: true, result })
    }
    async fn commit(
        &self,
        _: &mut Transaction<'static, Postgres>,
        _: &Reference,
        _: &Value,
    ) -> crate::memory::jobs::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn removing_the_model_keeps_progress_and_cancellation_available() {
    let f = Fixture::new(1).await;
    let revision = f.ready(256).await;
    let run = id(&f.activate(revision).await);
    let draft = f
        .provider(
            "PATCH",
            "/settings/model-surfaces/memory.embedding/assignment",
            revision,
            json!({"action":"draft","assignment":{"state":"unconfigured"}}),
        )
        .await;
    let revision = draft["revision"].as_i64().unwrap();
    f.provider(
        "POST",
        "/settings/model-surfaces/memory.embedding/test",
        revision,
        Value::Null,
    )
    .await;
    f.provider(
        "PATCH",
        "/settings/model-surfaces/memory.embedding/assignment",
        revision,
        json!({"action":"apply"}),
    )
    .await;
    assert_eq!(f.status(run).await["state"], "running");
    let cancelled = f
        .ok("POST", &format!("/reindexes/{run}/cancel"), 1, Value::Null)
        .await;
    assert_eq!(cancelled["state"], "paused");
    assert!(f.worker.claim().await.unwrap().is_none());
}
#[tokio::test]
async fn an_unknown_cost_allows_and_a_stale_preview_or_closed_policy_fails_safely() {
    let f = Fixture::new(1).await;
    let revision = f.ready(256).await;
    // No price is known for the model: the preview says so and the re-index
    // may still start (ADR 0005).
    f.fake.behavior.store(7, Ordering::SeqCst);
    let p = f.preview(revision).await;
    assert_eq!(p["activation_allowed"], true);
    assert_eq!(p["work"]["cost"]["source"], "unknown");
    assert_eq!(p["work"]["maximum_cost_microusd"], Value::Null);
    assert!(p["work"]["unknowns"]
        .as_array()
        .unwrap()
        .iter()
        .any(|u| u.as_str().unwrap().contains("lists no price")));
    f.fake.behavior.store(0, Ordering::SeqCst);
    let p = f.preview(revision).await;
    sqlx::query(
        "UPDATE memory_job_egress SET revision=revision+1,cloud_allowed=false WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        f.call("POST", "/reindexes", 0, confirm(&p)).await.status,
        409
    );
    let preview = f.preview(revision).await;
    assert_eq!(preview["activation_allowed"], false);
    let mut request = f.request(
        "POST",
        "/api/memory/v1/embeddings/reindexes",
        0,
        confirm(&preview),
    );
    request.scope.actor_id = Uuid::new_v4();
    assert_ne!(f.service.dispatch(request).await.status, 200);
    sqlx::query("UPDATE memory_embedding_previews SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1").bind(id(&preview)).execute(&f.pool).await.unwrap();
    assert_eq!(
        f.call("POST", "/reindexes", 0, confirm(&preview))
            .await
            .status,
        409
    );
}
#[tokio::test]
async fn oversized_items_stay_lexical_only_and_do_not_block_the_read_switch() {
    let f = Fixture::with_oversized(3, 1).await;
    let rev = f.ready(256).await;
    let preview = f.preview(rev).await;
    assert_eq!(preview["activation_allowed"], true, "{preview}");
    assert_eq!(preview["work"]["provider_calls"], 2);
    assert_eq!(preview["work"]["eligible_items"], 2);
    assert!(preview["work"]["unknowns"]
        .as_array()
        .unwrap()
        .iter()
        .any(|u| u.as_str().unwrap().contains("lexical-only")));
    let calls = f.fake.calls.load(Ordering::SeqCst);
    let run = id(&f.ok("POST", "/reindexes", 0, confirm(&preview)).await);
    f.drain().await;
    let status = f.status(run).await;
    assert_eq!(status["state"], "ready", "{status}");
    assert_eq!(status["progress"]["indexed"], 2);
    assert_eq!(status["progress"]["skipped"], 1);
    assert_eq!(status["current_missing_vectors"], 0);
    // The oversized item is never sent, truncated or split.
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls + 2);
    let switched = f.switch(run, None, false).await;
    assert_eq!(switched["read_space"], status["space"]["id"]);
    let vectors: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_vectors")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(vectors, 2);
}

#[tokio::test]
async fn concurrency_refused_backfill_waits_then_completes_without_a_paid_retry() {
    let f = Fixture::new(1).await;
    let revision = f.ready(256).await;
    let run = id(&f.activate(revision).await);
    let before = f.fake.calls.load(Ordering::SeqCst);
    sqlx::query(
        "UPDATE memory_provider_policies SET policy=jsonb_set(policy,'{limits,concurrency}','0')",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    assert!(f.worker.run_one().await.unwrap());
    let (state, reason): (String, Option<String>) = sqlx::query_as("SELECT state,reason FROM memory_jobs WHERE kind='memory.reindex' ORDER BY created_at DESC LIMIT 1")
        .fetch_one(&f.pool).await.unwrap();
    assert_eq!(state, "queued");
    assert_eq!(reason.as_deref(), Some("concurrency"));
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before);
    sqlx::query(
        "UPDATE memory_provider_policies SET policy=jsonb_set(policy,'{limits,concurrency}','32')",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE state='queued'")
        .execute(&f.pool)
        .await
        .unwrap();
    f.drain().await;
    let status = f.status(run).await;
    assert_eq!(status["state"], "ready");
    assert_eq!(status["progress"]["indexed"], 1);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
}

#[tokio::test]
async fn fixture_drain_waits_for_queued_work_without_changing_due_times() {
    let f = Fixture::new(1).await;
    let revision = f.ready(256).await;
    let run = id(&f.activate(revision).await);
    let before = f.fake.calls.load(Ordering::SeqCst);
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp()+interval '1 second' WHERE state='queued'")
        .execute(&f.pool).await.unwrap();
    f.drain().await;
    assert_eq!(f.status(run).await["state"], "ready");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
}
