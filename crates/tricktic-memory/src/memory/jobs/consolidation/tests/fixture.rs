use super::*;
use crate::memory::ports::Permit;
use crate::memory::{
    providers::{
        credentials::Custody,
        registry::{adapters, Providers},
    },
    store::items::{fixture::FixturePage, AuthoritySelection},
};
use memory_protocol::memory::{
    providers::{
        generation::{Mode as GenerationMode, Request as GenerationRequest, Retention},
        Assignment, Capability, Cost, Limits, Model as AssignedModel, Placement, Policy, Surface,
    },
    ActorKind,
};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
};
pub(super) struct Fake {
    pub calls: AtomicUsize,
    pub behavior: AtomicUsize,
    pub facts: Mutex<Value>,
    pub quality: Mutex<Value>,
    /// EX-228: the second source's reply.
    pub guidance: Mutex<Value>,
    pub started: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
}
pub(super) fn fact() -> Value {
    fact_with(
        "Validation port gotcha",
        "Use a dedicated scratch database for worker validation.",
    )
}
pub(super) fn fact_with(title: &str, content: &str) -> Value {
    json!({"title":title,"content":content,"summary":"","tags":[],"kind":"semantic"})
}
#[async_trait::async_trait]
impl adapters::Adapter for Fake {
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        let mut entries = vec![adapters::CatalogEntry {
            model: "fixture-model".into(),
            revision: "r1".into(),
            catalog_revision: "c1".into(),
            capability: Capability::StructuredGeneration,
            allowed_parameters: vec![],
            endpoints: vec![adapters::Endpoint {
                url: "http://127.0.0.1:12345/model".into(),
                region: "fixture-region".into(),
                placement: Placement::SelfHosted,
            }],
        }];
        let mut judge = entries[0].clone();
        judge.model = "fixture-judge".into();
        entries.push(judge);
        let model = embedding_model();
        entries.push(adapters::CatalogEntry {
            model: model.model,
            revision: model.model_revision,
            catalog_revision: model.catalog_revision,
            capability: Capability::Embedding,
            allowed_parameters: vec!["dimensions".into()],
            endpoints: vec![adapters::Endpoint {
                url: model.endpoint,
                region: model.region,
                placement: Placement::Cloud,
            }],
        });
        entries
    }
    fn synthetic_probe(&self, _: &AssignedModel) -> Value {
        crate::memory::providers::generation::synthetic(GenerationMode::Distill)
    }
    fn generation_modes(&self, _: &AssignedModel) -> Vec<GenerationMode> {
        let mut modes = GenerationMode::ALL.to_vec();
        modes.push(GenerationMode::Guidance);
        modes
    }
    fn generation_retention(&self, _: &AssignedModel) -> Option<Retention> {
        Some(Retention::CollectionDenied)
    }
    fn sends(&self, _: &AssignedModel, _: &Value) -> bool {
        true
    }
    async fn call(
        &self,
        p: &Permit<'_>,
        m: &AssignedModel,
        _: Option<&crate::memory::providers::credentials::Material>,
        input: &Value,
    ) -> std::result::Result<adapters::Reply, adapters::Failure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(p.internal);
        use memory_protocol::memory::jobs::Purpose;
        if m.capability == Capability::Embedding {
            assert!(matches!(
                p.reference.purpose,
                Purpose::Learning | Purpose::Management | Purpose::Recall
            ));
            if p.reference.purpose == Purpose::Recall {
                assert_eq!(input["purpose"], "query");
            } else {
                assert!(!p.reference.sources.is_empty());
            }
        } else {
            assert_eq!(p.reference.purpose, Purpose::Learning);
            assert!(!p.reference.sources.is_empty());
        }
        // Generic scheduler regressions exercise every generation kind with
        // the actual provider circuit and locally synthesized valid output.
        if self.behavior.load(Ordering::SeqCst) == 7 {
            return Ok(adapters::Reply {
                value: json!({"output":crate::memory::providers::generation::fake_output(input)}),
                observed_model: m.model.clone(),
                billed_tokens: None,
                observed_revision: m.model_revision.clone(),
                cost: Cost::Observed { microusd: 1 },
            });
        }
        if self.behavior.load(Ordering::SeqCst) == 5 {
            return Err(adapters::Failure::Quota);
        }

        if m.capability == Capability::StructuredGeneration {
            let request: GenerationRequest = serde_json::from_value(input.clone()).unwrap();
            assert_eq!(request.schema_revision, request.mode.schema_revision());
            let (evidence, key) = match request.mode {
                GenerationMode::Distill | GenerationMode::Guidance => {
                    (&request.evidence["evidence"], "reference")
                }
                GenerationMode::Reflection => (&request.evidence["items"], "source"),
                GenerationMode::Quality | GenerationMode::ReflectionQuality => (
                    &request.evidence["source_evidence"]["evidence"],
                    "reference",
                ),
                // EX-14: the agent-write judge votes on one proposal by id.
                GenerationMode::Correction => (&Value::Null, ""),
                _ => panic!("unexpected consolidation mode: {:?}", request.mode),
            };
            if let Some(evidence) = evidence.as_array() {
                let sources: Vec<Value> = evidence.iter().map(|item| item[key].clone()).collect();
                assert_eq!(json!(sources), json!(p.reference.sources));
            } else {
                assert_eq!(p.reference.sources[0].family, judge::FAMILY);
            }
        }
        let behavior = self.behavior.load(Ordering::SeqCst);
        if behavior == 9 {
            return Err(adapters::Failure::Unavailable);
        }
        if behavior == 8 && m.capability == Capability::StructuredGeneration {
            return Err(adapters::Failure::Reported(adapters::Report {
                class: adapters::Class::Unknown,
                subtype: "success",
                terminal_reason: Some("api_error"),
                api_error: None,
                api_status: None,
                check: Some("cli_content_filter"),
                reset_at: None,
            }));
        }
        if behavior == 5 {
            return Err(adapters::Failure::Quota);
        }
        if behavior == 6 {
            return Err(adapters::Failure::Reported(adapters::Report {
                class: adapters::Class::Quota,
                subtype: "http_error",
                terminal_reason: None,
                api_error: None,
                api_status: Some(429),
                check: None,
                reset_at: Some(time::OffsetDateTime::now_utc().unix_timestamp() + 7200),
            }));
        }
        if behavior == 1 {
            // The timeout control must never race a delayed successful reply
            // when the runtime is descheduled past both timer deadlines.
            std::future::pending::<()>().await;
        }
        if behavior == 2 {
            self.started.notify_one();
            self.release.notified().await;
        }
        // EX-19: the CLI's report when the model never met the schema.
        if behavior == 4 && m.capability == Capability::StructuredGeneration {
            return Err(adapters::Failure::Reported(adapters::Report {
                class: adapters::Class::InvalidOutput,
                subtype: "error_max_structured_output_retries",
                terminal_reason: Some("structured_output_retry_exhausted"),
                api_error: None,
                api_status: None,
                check: None,
                reset_at: None,
            }));
        }
        if m.capability == Capability::Embedding {
            let dimensions = input["dimensions"].as_u64().unwrap() as usize;
            let mut values = vec![0.0; dimensions];
            values[0] = 1.0;
            if behavior == 3 {
                values.pop();
            }
            return Ok(adapters::Reply {
                value: json!({"space":m.space,"vectors":[values]}),
                observed_model: m.model.clone(),
                billed_tokens: None,
                observed_revision: m.model_revision.clone(),
                cost: Cost::Observed { microusd: 1 },
            });
        }
        let mode = serde_json::from_value::<GenerationRequest>(input.clone())
            .unwrap()
            .mode;
        let output = if matches!(
            mode,
            GenerationMode::Quality
                | GenerationMode::ReflectionQuality
                | GenerationMode::Correction
        ) {
            // One vote per candidate. EX-171: `by_target` holds the vote for
            // the compared memory with that title.
            let votes = self.quality.lock().unwrap().clone();
            let results = input["evidence"]["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .map(|candidate| {
                    let mut result = votes.clone();
                    let compared = candidate["correction_target"]["title"]
                        .as_str()
                        .and_then(|title| result["by_target"].get(title).cloned());
                    if let Some(vote) = compared {
                        result = vote;
                    } else if let Some(map) = result.as_object_mut() {
                        map.remove("by_target");
                    }
                    if let Some(votes) = result["captured_votes"].as_array() {
                        result = votes
                            .iter()
                            .find(|entry| {
                                entry["title"] == candidate["title"]
                                    && entry["content"] == candidate["content"]
                            })
                            .map(|entry| entry["vote"].clone())
                            .unwrap_or_else(|| json!({"score":null,"reason":null}));
                    }
                    if result.get("id").is_none() {
                        result["id"] = candidate["id"].clone();
                    }
                    // `relationship` is the correction judge's field only.
                    let relationship = result
                        .as_object_mut()
                        .unwrap()
                        .remove("relationship")
                        .unwrap_or(json!("refines"));
                    if mode == GenerationMode::Correction {
                        if std::env::var_os("MEM118_MODEL_CAPTURE").is_none() {
                            result["reason"] =
                                json!(format!("{}: fixture", relationship.as_str().unwrap()));
                        }
                        result["relationship"] = relationship;
                    }
                    result
                })
                .collect::<Vec<_>>();
            json!({"results":results})
        } else if mode == GenerationMode::Guidance {
            self.guidance.lock().unwrap().clone()
        } else {
            self.facts.lock().unwrap().clone()
        };
        Ok(adapters::Reply {
            value: json!({"output":output}),
            observed_model: m.model.clone(),
            billed_tokens: None,
            observed_revision: m.model_revision.clone(),
            cost: Cost::Observed { microusd: 1 },
        })
    }
}
pub(super) struct Fixture {
    pub pool: PgPool,
    _scratch: crate::db::scratch::ScratchDatabase,
    pub service: Consolidation,
    pub store: ItemStore,
    pub worker: jobs::Worker,
    pub scope: Scope,
    pub fence: Fence,
    pub reference: Reference,
    pub record: Record,
    pub fake: Arc<Fake>,
    pub providers: Providers,
}
pub(super) fn skip() -> bool {
    crate::db::test_support::skip_in_runtime_role_pass()
}
impl Fixture {
    pub async fn new() -> Self {
        // Most fixtures test semantics, not how quickly host DB work completes.
        // Deadline tests opt into their own short policy explicitly.
        Self::with_provider_timeout(10_000).await
    }
    pub async fn with_provider_timeout(timeout_ms: u32) -> Self {
        Self::with_generation_provider(timeout_ms, "fixture").await
    }
    pub async fn with_generation_provider(timeout_ms: u32, provider: &str) -> Self {
        let (pool, scratch) = crate::db::scratch::ScratchDatabase::migrated("consolidation").await;
        let user: Uuid = sqlx::query_scalar(
            "INSERT INTO users(display_name) VALUES('synthetic consolidation owner') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let tenant = Uuid::new_v4();
        let authority = Uuid::new_v4();
        let installation = Uuid::new_v4();
        let binding = Uuid::new_v4();
        let actor = Uuid::new_v4();
        let repo = Uuid::new_v4();
        let scope = Scope {
            tenant_id: tenant,
            actor_id: actor,
            installation_id: installation,
            authority_id: authority,
            authority_epoch: 1,
            binding_id: binding,
            binding_revision: 1,
            repository_id: Some(repo),
            scope_type: "project".into(),
            upstream_owner_id: "fixture-owner".into(),
            upstream_project_id: "fixture-project".into(),
            actor_kind: ActorKind::Owner,
            grant_revision: 1,
            capabilities: [
                "remember",
                "recall",
                "memory.manage_models",
                "memory.manage_content",
                "memory.inspect",
                "memory.export",
                "memory.erase",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            sensitivities: ["normal", "internal", "sensitive"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            read_only: false,
        };
        sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)").bind(authority).bind(installation).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'fixture-owner')").bind(tenant).bind(user).bind(authority).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','fixture-project')").bind(binding).bind(tenant).bind(repo).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '30 days')").bind(Uuid::new_v4()).bind(binding).bind(actor).bind(Uuid::new_v4()).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'learn')").bind(binding).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,true,false)").bind(binding).execute(&pool).await.unwrap();
        let fence = Fence {
            policy_epochs: vec![1, 1, 1],
            permission_revision: 1,
            deletion_watermark: 0,
            mode: Mode::Learn,
            paused: false,
        };
        let fake = Arc::new(Fake {
            calls: AtomicUsize::new(0),
            behavior: AtomicUsize::new(0),
            facts: Mutex::new(json!({"facts":[fact()]})),
            quality: Mutex::new(json!({"score":0.9,"reason":"Supported durable knowledge."})),
            guidance: Mutex::new(json!({"facts":[]})),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let providers = Providers::new(
            pool.clone(),
            AuthoritySelection::OwnedFixture,
            Arc::new(Custody::fixture()),
            BTreeMap::from([
                (provider.into(), fake.clone() as Arc<dyn adapters::Adapter>),
                ("voyage".into(), fake.clone() as Arc<dyn adapters::Adapter>),
            ]),
        )
        .with_generation_sources(BTreeMap::from([
            (
                "capture".into(),
                Arc::new(crate::memory::capture::worker::CaptureSources) as Arc<dyn Sources>,
            ),
            (
                "documents".into(),
                Arc::new(crate::memory::documents::family::DocumentSources) as Arc<dyn Sources>,
            ),
            (
                judge::FAMILY.into(),
                Arc::new(judge::AgentWrites) as Arc<dyn Sources>,
            ),
        ]));
        let policy = Policy {
            cloud_allowed: false,
            endpoints: vec!["http://127.0.0.1:12345/model".into()],
            regions: vec!["fixture-region".into()],
            sensitivities: scope.sensitivities.clone(),
            diagnostic_body_capture: false,
            limits: Limits {
                requests_per_hour: 1000,
                concurrency: 4,
                spend_microusd_per_hour: 10000,
                max_attempts: 1,
                timeout_ms,
            },
        };
        for scope_id in [tenant, binding] {
            sqlx::query(
                "INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) VALUES($1,$2,$3)",
            )
            .bind(tenant)
            .bind(scope_id)
            .bind(json!(policy))
            .execute(&pool)
            .await
            .unwrap();
        }
        for surface in [Surface::Distill, Surface::DistillQualityJudge] {
            let model = AssignedModel {
                provider: provider.into(),
                model: if surface == Surface::Distill {
                    "fixture-model"
                } else {
                    "fixture-judge"
                }
                .into(),
                model_revision: "r1".into(),
                catalog_revision: "c1".into(),
                parameters: BTreeMap::new(),
                capability: Capability::StructuredGeneration,
                placement: Placement::SelfHosted,
                endpoint: "http://127.0.0.1:12345/model".into(),
                region: "fixture-region".into(),
                credential: None,
                space: None,
            };
            sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active_revision,active) VALUES($1,$2,1,$3)").bind(binding).bind(surface.key()).bind(json!(Assignment::Model{selection:Box::new(model)})).execute(&pool).await.unwrap();
        }
        let service = Consolidation::new(
            pool.clone(),
            AuthoritySelection::OwnedFixture,
            providers.worker_generation(Surface::Distill).unwrap(),
            providers
                .worker_generation(Surface::DistillQualityJudge)
                .unwrap(),
        );
        let mut registry = registry::Registry::default();
        jobs::processing::register(&mut registry);
        service.register(&mut registry).unwrap();
        let worker = jobs::Worker::new(pool.clone(), AuthoritySelection::OwnedFixture, registry);
        let store = ItemStore::new(pool.clone(), AuthoritySelection::OwnedFixture);
        let mut record = domain::tests::record();
        record.applicability = Applicability::Project {
            repository_id: repo,
        };
        record.kind = "episodic".into();
        record.content="The validation host has an isolated database port; work must use the dedicated scratch database.".into();
        record.created_at = formatted(OffsetDateTime::now_utc());
        let source = Uuid::new_v4();
        let version = domain::Version {
            record: record.clone(),
            sources: vec![Source {
                id: "source-one".into(),
                incarnation_id: source,
                source_type: "run".into(),
                source_id: "fixture-run".into(),
                trust_tier: "owner".into(),
                source_authority: "owner".into(),
                excerpt_ref: None,
                evidence_note: None,
                metadata: json!({}),
                created_at: record.created_at.clone(),
                extensions: Default::default(),
            }],
            recorded_until: None,
            successor_id: None,
        };
        store
            .import_fixture(
                &scope,
                &fence,
                FixturePage {
                    schema: domain::FIXTURE_SCHEMA.into(),
                    source_revision: domain::SOURCE_REVISION.into(),
                    snapshot_revision: 1,
                    deletion_watermark: 0,
                    items: vec![version],
                    erased: vec![],
                    next_after: None,
                },
            )
            .await
            .unwrap();
        let reference = Reference {
            scope: scope.clone(),
            fence: fence.clone(),
            egress_revision: 1,
            workspace_id: None,
            observation_id: None,
            purpose: memory_protocol::memory::jobs::Purpose::Learning,
            sources: vec![SourceRef {
                family: "items".into(),
                id: record.id.clone(),
                revision: record.revision,
                lineage: record.lineage_id,
                incarnation: source,
            }],
        };
        Self {
            _scratch: scratch,
            pool,
            service,
            store,
            worker,
            scope,
            fence,
            reference,
            record,
            fake,
            providers,
        }
    }
    pub async fn submit(&self, options: Options) -> Uuid {
        self.worker
            .submit(memory_protocol::memory::jobs::Submission {
                version: 1,
                kind: "memory.consolidate".into(),
                reference: self.reference.clone(),
                payload: json!(options),
                idempotency_key: Uuid::new_v4(),
            })
            .await
            .unwrap()
            .id
    }
    pub async fn drain(&self) {
        for _ in 0..64 {
            // This disposable fixture advances retry eligibility explicitly;
            // draining must not rely on host speed to outlast retry backoff.
            sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE state='queued' AND reason IN ('timeout','transient')")
                .execute(&self.pool).await.unwrap();
            if !self.worker.run_one().await.unwrap() {
                return;
            }
        }
        panic!("consolidation fixture exceeded its bounded drain");
    }
    pub async fn state(&self, id: Uuid) -> (String, Option<String>) {
        sqlx::query_as("SELECT state,reason FROM memory_jobs WHERE id=$1")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
    pub async fn candidate(&self) -> Candidate {
        let v: Value =
            sqlx::query_scalar("SELECT payload FROM memory_write_candidates ORDER BY id LIMIT 1")
                .fetch_one(&self.pool)
                .await
                .unwrap();
        serde_json::from_value(v).unwrap()
    }
    pub async fn count(&self, table: &str) -> i64 {
        sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}
impl Fixture {
    pub async fn add(&self, record: Record) -> SourceRef {
        self.add_named(record, format!("mem_{}", Uuid::new_v4()))
            .await
    }
    pub async fn add_named(&self, mut record: Record, id: String) -> SourceRef {
        record.id = id;
        record.lineage_id = Uuid::new_v4();
        record.revision = 1;
        record.predecessor_id = None;
        record.aliases.clear();
        let incarnation = Uuid::new_v4();
        let reference = SourceRef {
            family: "items".into(),
            id: record.id.clone(),
            revision: 1,
            lineage: record.lineage_id,
            incarnation,
        };
        self.store
            .import_fixture(
                &self.scope,
                &self.fence,
                FixturePage {
                    schema: domain::FIXTURE_SCHEMA.into(),
                    source_revision: domain::SOURCE_REVISION.into(),
                    snapshot_revision: 1,
                    deletion_watermark: 0,
                    items: vec![domain::Version {
                        record: record.clone(),
                        sources: vec![Source {
                            id: format!("src_{}", Uuid::new_v4()),
                            incarnation_id: incarnation,
                            source_type: "run".into(),
                            source_id: "fixture-run".into(),
                            trust_tier: record.trust_tier.clone(),
                            source_authority: record.source_authority.clone(),
                            excerpt_ref: None,
                            evidence_note: None,
                            metadata: json!({}),
                            created_at: record.created_at,
                            extensions: Default::default(),
                        }],
                        recorded_until: None,
                        successor_id: None,
                    }],
                    erased: vec![],
                    next_after: None,
                },
            )
            .await
            .unwrap();
        reference
    }
    pub async fn capture(&self) -> (Reference, Uuid) {
        self.capture_with("The validation host needs a dedicated scratch database.")
            .await
    }
    /// One captured session checkpoint whose handoff summary is `summary`.
    pub async fn capture_with(&self, summary: &str) -> (Reference, Uuid) {
        self.capture_phase(summary, "checkpoint").await
    }
    pub async fn capture_phase(&self, summary: &str, phase: &str) -> (Reference, Uuid) {
        use crate::memory::{
            capture::{AttestedSource, Capture},
            domain::Observation,
        };
        use memory_protocol::memory::capture::{BoundaryRequest, Handoff};
        let capture = Capture::new(self.store.clone());
        let observation = Observation {
            id: Uuid::new_v4(),
            repository_id: self.scope.repository_id.unwrap(),
            workspace_id: Uuid::new_v4(),
            host_id: Uuid::new_v4(),
            commit_oid: Some("a".repeat(40)),
            branch_ref: Some("refs/heads/fixture".into()),
            dirty: true,
            source_sequence: 1,
        };
        let lineage = Uuid::new_v4();
        let incarnation = Uuid::new_v4();
        let source = capture
            .register_attested(
                &self.scope,
                &self.fence,
                AttestedSource {
                    session_id: Uuid::new_v4(),
                    observation: observation.clone(),
                    agent: "codex".into(),
                    client_version: 1,
                    run_id: None,
                    lineage,
                    incarnation,
                    excluded: false,
                    internal: false,
                },
            )
            .await
            .unwrap();
        let generation = Uuid::new_v4();
        capture
            .boundary(
                &self.scope,
                &self.fence,
                BoundaryRequest {
                    version: 1,
                    source_id: source,
                    observation_id: observation.id,
                    generation,
                    end: 0,
                    uncertain: true,
                },
            )
            .await
            .unwrap();
        let b = capture
            .boundary(
                &self.scope,
                &self.fence,
                BoundaryRequest {
                    version: 1,
                    source_id: source,
                    observation_id: observation.id,
                    generation,
                    end: 20,
                    uncertain: false,
                },
            )
            .await
            .unwrap();
        let receipt = capture
            .handoff(
                &self.scope,
                &self.fence,
                Handoff {
                    version: 1,
                    admission_id: b.admission_id.unwrap(),
                    source_id: source,
                    generation,
                    start: b.start,
                    end: b.end,
                    phase: phase.into(),
                    summary: summary.into(),
                    files_touched: vec![],
                    commands_run: vec![],
                    usage: Value::Null,
                    effort: Value::Null,
                },
            )
            .await
            .unwrap();
        let mut r = self.reference.clone();
        r.workspace_id = Some(observation.workspace_id);
        r.observation_id = Some(observation.id);
        r.sources = vec![SourceRef {
            family: "capture".into(),
            id: receipt.id.to_string(),
            revision: 1,
            lineage,
            incarnation,
        }];
        (r, source)
    }
    pub async fn erase(&self, lineage: Uuid, incarnation: Option<Uuid>) -> Uuid {
        let ledger = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,1,$4,$5)")
            .bind(self.scope.tenant_id).bind(self.scope.binding_id).bind(ledger).bind(lineage).bind(incarnation).execute(&self.pool).await.unwrap();
        ledger
    }
    pub async fn review(&self, c: &Candidate) -> crate::memory::store::items::Result<Value> {
        self.store
            .review_candidate(
                &self.scope,
                &self.fence,
                &c.id,
                &Uuid::new_v4().to_string(),
                crate::memory::candidates::Review {
                    expected_revision: 1,
                    action: "promote".into(),
                    merge_target: None,
                    applicability: None,
                    applicability_confirmation: None,
                },
            )
            .await
    }
    /// EX-14: the owner's undo of an automatic decision, at the candidate's
    /// current revision.
    pub async fn restore(&self, c: &Candidate) -> crate::memory::store::items::Result<Value> {
        let revision: i64 =
            sqlx::query_scalar("SELECT revision FROM memory_write_candidates WHERE id=$1")
                .bind(&c.id)
                .fetch_one(&self.pool)
                .await
                .unwrap();
        self.store
            .review_candidate(
                &self.scope,
                &self.fence,
                &c.id,
                &Uuid::new_v4().to_string(),
                crate::memory::candidates::Review {
                    expected_revision: revision,
                    action: "promote".into(),
                    merge_target: None,
                    applicability: None,
                    applicability_confirmation: None,
                },
            )
            .await
    }
}

fn embedding_model() -> AssignedModel {
    use crate::memory::providers::embeddings as api;
    let mut model = AssignedModel {
        provider: api::VOYAGE.into(),
        model: api::VOYAGE_MODEL.into(),
        model_revision: api::revision(api::VOYAGE).unwrap().into(),
        catalog_revision: api::CATALOG.into(),
        parameters: BTreeMap::from([("dimensions".into(), json!(256))]),
        capability: Capability::Embedding,
        placement: Placement::Cloud,
        endpoint: api::VOYAGE_ENDPOINT.into(),
        region: api::REGION.into(),
        credential: None,
        space: None,
    };
    model.space = Some(api::space::identity(&model).unwrap());
    model
}
impl Fixture {
    pub async fn enable_embeddings(
        &mut self,
    ) -> memory_protocol::memory::providers::embeddings::VectorSpace {
        use crate::memory::providers::embeddings as api;
        let model = embedding_model();
        let definition = api::space::validate(&model, 1).unwrap();
        sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active_revision,active) VALUES($1,'memory.embedding',1,$2)").bind(self.scope.binding_id).bind(json!(Assignment::Model{selection:Box::new(model.clone())})).execute(&self.pool).await.unwrap();
        sqlx::query("UPDATE memory_provider_policies SET policy=jsonb_set(jsonb_set(jsonb_set(policy,'{cloud_allowed}','true'),'{endpoints}',$1),'{regions}',$2)")
            .bind(json!(["http://127.0.0.1:12345/model",api::VOYAGE_ENDPOINT])).bind(json!(["fixture-region",api::REGION])).execute(&self.pool).await.unwrap();
        // Explicit synthetic egress approval; no HTTP adapter is installed.
        sqlx::query("UPDATE memory_job_egress SET cloud_allowed=true WHERE binding_id=$1")
            .bind(self.scope.binding_id)
            .execute(&self.pool)
            .await
            .unwrap();
        self.reference.egress_revision =
            sqlx::query_scalar("SELECT revision FROM memory_job_egress WHERE binding_id=$1")
                .bind(self.scope.binding_id)
                .fetch_one(&self.pool)
                .await
                .unwrap();
        let space = memory_protocol::memory::providers::embeddings::VectorSpace {
            id: Uuid::new_v4(),
            assignment_revision: 1,
            assignment: model.clone(),
            encoding: definition.clone(),
        };
        sqlx::query("INSERT INTO memory_embedding_spaces(id,binding_id,assignment_revision,assignment,model_space,state) VALUES($1,$2,1,$3,$4,'ready')").bind(space.id).bind(self.scope.binding_id).bind(json!(model)).bind(json!(definition)).execute(&self.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_embedding_reads(binding_id,space_id) VALUES($1,$2) ON CONFLICT(binding_id) DO UPDATE SET space_id=excluded.space_id").bind(self.scope.binding_id).bind(space.id).execute(&self.pool).await.unwrap();
        self.service = self
            .service
            .clone()
            .with_embeddings(
                space.clone(),
                self.providers
                    .bind_model(&self.scope, &self.fence, Surface::Embedding)
                    .await
                    .unwrap(),
            )
            .unwrap();
        let mut registry = registry::Registry::default();
        jobs::processing::register(&mut registry);
        self.service.register(&mut registry).unwrap();
        self.worker = jobs::Worker::new(
            self.pool.clone(),
            AuthoritySelection::OwnedFixture,
            registry,
        );
        space
    }
}
