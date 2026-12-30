use super::*;
use crate::memory::{
    domain::{Applicability, Record, Source, Version, FIXTURE_SCHEMA, SOURCE_REVISION},
    ports::Permit,
    providers::credentials::{Custody, Material},
    store::items::fixture::FixturePage,
};
use memory_protocol::memory::{ActorKind, Dispatch, DispatchReply, Mode, ADAPTER_VERSION};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

pub(super) fn scope() -> Scope {
    Scope {
        tenant_id: Uuid::new_v4(),
        actor_id: Uuid::new_v4(),
        installation_id: Uuid::new_v4(),
        authority_id: Uuid::new_v4(),
        authority_epoch: 1,
        binding_id: Uuid::new_v4(),
        binding_revision: 1,
        repository_id: Some(Uuid::new_v4()),
        scope_type: "project".into(),
        upstream_owner_id: "fixture-owner".into(),
        upstream_project_id: Uuid::new_v4().to_string(),
        actor_kind: ActorKind::Owner,
        grant_revision: 1,
        capabilities: vec![
            "recall",
            "memory.inspect",
            "memory.manage_content",
            "memory.manage_models",
            "memory.export",
            "memory.erase",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
        sensitivities: vec!["normal".into(), "internal".into()],
        read_only: false,
    }
}
pub(super) fn fence() -> Fence {
    Fence {
        policy_epochs: vec![1, 1, 1],
        permission_revision: 1,
        deletion_watermark: 0,
        mode: Mode::ReadOnly,
        paused: false,
    }
}
pub(super) fn files() -> BTreeMap<String, String> {
    BTreeMap::from([("weights.bin".into(), "a".repeat(64))])
}
pub(super) fn local_model(learned: bool) -> Model {
    Model {
        provider: "tei-rerank".into(),
        model: if learned { "learned" } else { "incumbent" }.into(),
        model_revision: if learned {
            format!("sha256:{}", digest(&json!(files())).unwrap())
        } else {
            "fixture-r1".into()
        },
        catalog_revision: CATALOG.into(),
        capability: Capability::Rerank,
        parameters: Default::default(),
        placement: Placement::SelfHosted,
        endpoint: "http://127.0.0.1:9/rerank".into(),
        region: "fixture-local".into(),
        credential: None,
        space: None,
    }
}
/// The cheaper OpenRouter model, served by the fake adapter: it sends no HTTP.
pub(super) fn local_lite() -> Model {
    Model {
        provider: OPENROUTER_PROVIDER.into(),
        model: OPENROUTER_LITE_MODEL.into(),
        model_revision: OPENROUTER_LITE_REVISION.into(),
        ..local_model(false)
    }
}
pub(super) struct Fake {
    pub calls: AtomicUsize,
    pub learned: AtomicUsize,
    pub behavior: AtomicUsize,
    /// EX-187: incumbent calls still to refuse on provider quota.
    pub quota: AtomicUsize,
    pub started: tokio::sync::Notify,
    pub resumed: tokio::sync::Notify,
    pub cancelled: AtomicUsize,
    pub completed: AtomicUsize,
    /// The query and candidate count actually received by the fake adapter.
    pub requests: std::sync::Mutex<Vec<(String, usize)>>,
    /// Scores by document ID. When set, every other document gets 0.1.
    pub scores: std::sync::Mutex<BTreeMap<String, f64>>,
}
struct PendingCall<'a>(&'a AtomicUsize);
impl Drop for PendingCall<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
impl Fake {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            learned: AtomicUsize::new(0),
            behavior: AtomicUsize::new(0),
            quota: AtomicUsize::new(0),
            started: tokio::sync::Notify::new(),
            resumed: tokio::sync::Notify::new(),
            cancelled: AtomicUsize::new(0),
            completed: AtomicUsize::new(0),
            requests: std::sync::Mutex::new(vec![]),
            scores: Default::default(),
        })
    }
}
#[async_trait::async_trait]
impl Adapter for Fake {
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        [local_model(false), local_model(true), local_lite()]
            .into_iter()
            .map(|m| adapters::CatalogEntry {
                model: m.model,
                revision: m.model_revision,
                catalog_revision: m.catalog_revision,
                capability: Capability::Rerank,
                allowed_parameters: vec![],
                endpoints: vec![adapters::Endpoint {
                    url: m.endpoint,
                    region: m.region,
                    placement: m.placement,
                }],
            })
            .collect()
    }
    fn synthetic_probe(&self, _: &Model) -> Value {
        json!({"query":"Synthetic","documents":[{"id":"setup","text":"Synthetic"}]})
    }
    fn sends(&self, _: &Model, _: &Value) -> bool {
        true
    }
    async fn call(
        &self,
        p: &Permit<'_>,
        m: &Model,
        _: Option<&Material>,
        input: &Value,
    ) -> std::result::Result<adapters::Reply, adapters::Failure> {
        assert!(p.internal);
        self.calls.fetch_add(1, Ordering::SeqCst);
        let learned = m.model == "learned";
        if learned {
            self.learned.fetch_add(1, Ordering::SeqCst);
        }
        if !learned
            && self
                .quota
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
        {
            return Err(adapters::Failure::Quota);
        }
        let behavior = self.behavior.load(Ordering::SeqCst);
        match behavior {
            1 if learned => return Err(adapters::Failure::Quota),
            2 => return Err(adapters::Failure::Unknown),
            3 | 6 if learned || behavior == 6 => {
                let _pending = PendingCall(&self.cancelled);
                self.started.notify_one();
                // Only timeout or revocation can finish this call. Its dropped
                // guard proves cancellation without racing a wall-clock sleep.
                std::future::pending::<()>().await;
            }
            7 => {
                self.started.notify_one();
                self.resumed.notified().await;
            }
            4 => return Err(adapters::Failure::Credentials),
            _ => {}
        }
        let r = request(input).unwrap();
        self.requests
            .lock()
            .unwrap()
            .push((r.query.clone(), r.documents.len()));
        let given = self.scores.lock().unwrap().clone();
        let scores: Vec<Value> = r
            .documents
            .iter()
            .enumerate()
            .map(|(i, d)| {
                if !given.is_empty() {
                    return json!({"id":d.id,"score":given.get(&d.id).unwrap_or(&0.1)});
                }
                json!({"id":d.id,"score":if behavior==9 {
                // EX-177: every scored row is below the 0.75 threshold,
                // and the reranker reverses part of the baseline order.
                if i==1 {0.7} else {0.1}
            } else if i==0 && behavior!=8{0.9}else{0.1}})
            })
            .collect();
        let scores = if behavior == 5 {
            vec![scores[0].clone(); scores.len()]
        } else {
            scores
        };
        if learned {
            self.completed.fetch_add(1, Ordering::SeqCst);
        }
        Ok(adapters::Reply {
            value: json!({"scores":scores}),
            observed_model: m.model.clone(),
            billed_tokens: None,
            observed_revision: m.model_revision.clone(),
            cost: Cost::Observed { microusd: 0 },
        })
    }
}
pub(super) struct Fixture {
    pub pool: PgPool,
    pub service: Rerank,
    pub scope: Scope,
    pub fence: Fence,
    pub fake: Arc<Fake>,
    pub records: Vec<Record>,
}
impl Fixture {
    pub async fn new() -> Self {
        Self::seed(false, false, 2).await
    }
    pub async fn with_internal_training() -> Self {
        Self::seed(true, false, 2).await
    }
    pub async fn controlled_candidates(identifier: bool, count: usize) -> Self {
        Self::seed(false, identifier, count).await
    }
    pub async fn isolated_candidates(count: usize) -> (crate::db::scratch::ScratchDatabase, Self) {
        let (pool, scratch) = crate::db::scratch::ScratchDatabase::migrated("rerankstage").await;
        let fixture = Self::seed_with_pool(pool, false, false, count).await;
        (scratch, fixture)
    }
    async fn seed(internal: bool, identifier: bool, count: usize) -> Self {
        let pool = crate::db::test_support::test_pool().await.unwrap();
        Self::seed_with_pool(pool, internal, identifier, count).await
    }
    async fn seed_with_pool(
        pool: crate::db::PgPool,
        internal: bool,
        identifier: bool,
        count: usize,
    ) -> Self {
        let scope = scope();
        let fence = fence();
        let user: Uuid = sqlx::query_scalar(
            "INSERT INTO users(display_name) VALUES('synthetic rerank') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)").bind(scope.authority_id).bind(scope.installation_id).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'fixture-owner')").bind(scope.tenant_id).bind(user).bind(scope.authority_id).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project',$4)").bind(scope.binding_id).bind(scope.tenant_id).bind(scope.repository_id).bind(&scope.upstream_project_id).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '1 hour')").bind(Uuid::new_v4()).bind(scope.binding_id).bind(scope.actor_id).bind(Uuid::new_v4()).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'read_only')").bind(scope.binding_id).execute(&pool).await.unwrap();
        let fake = Fake::new();
        let mut adapters: BTreeMap<String, Arc<dyn Adapter>> = BTreeMap::new();
        adapters.insert("tei-rerank".into(), fake.clone());
        adapters.insert(OPENROUTER_PROVIDER.into(), fake.clone());
        let providers = Providers::new(
            pool.clone(),
            AuthoritySelection::OwnedFixture,
            Arc::new(Custody::fixture()),
            adapters,
        );
        let service = Rerank::new(pool.clone(), AuthoritySelection::OwnedFixture, providers);
        let mut versions = Vec::new();
        let mut records = Vec::new();
        for i in 0..count {
            let mut r = domain::tests::record();
            r.sensitivity = if internal && i == 1 {
                "internal"
            } else {
                "normal"
            }
            .into();
            r.applicability = Applicability::Project {
                repository_id: scope.repository_id.unwrap(),
            };
            r.scope_id = scope.upstream_project_id.clone();
            r.title = if identifier {
                format!("RS-CUTOFF-47 Synthetic deploy {i}")
            } else {
                format!("Synthetic deploy {i}")
            };
            versions.push(Version {
                record: r.clone(),
                sources: vec![Source {
                    id: format!("source-{i}"),
                    incarnation_id: Uuid::new_v4(),
                    source_type: "run".into(),
                    source_id: format!("synthetic-{i}"),
                    trust_tier: "owner".into(),
                    source_authority: "owner".into(),
                    excerpt_ref: Some("Synthetic source".into()),
                    evidence_note: None,
                    metadata: json!({}),
                    created_at: "2026-01-01T00:00:00Z".into(),
                    extensions: Default::default(),
                }],
                recorded_until: None,
                successor_id: None,
            });
            records.push(r);
        }
        service
            .store
            .import_fixture(
                &scope,
                &fence,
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
        Self {
            pool,
            service,
            scope,
            fence,
            fake,
            records,
        }
    }
    pub fn request(&self, method: &str, path: &str, revision: i64, body: Value) -> Dispatch {
        Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            scope: self.scope.clone(),
            fence: self.fence.clone(),
            method: method.into(),
            path: format!("/api/memory/v1/rerank{path}"),
            query: None,
            body,
            idempotency_key: Some(Uuid::new_v4().to_string()),
            expected_revision: Some(revision.to_string()),
            stream_cursor: None,
        }
    }
    pub async fn call(
        &self,
        method: &str,
        path: &str,
        revision: i64,
        body: Value,
    ) -> DispatchReply {
        self.service
            .dispatch(self.request(method, path, revision, body))
            .await
    }
    pub async fn ok(&self, method: &str, path: &str, revision: i64, body: Value) -> Value {
        let reply = self.call(method, path, revision, body).await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        reply.body
    }
    pub async fn configure(&self) {
        let policy = json!({"cloud_allowed":false,"endpoints":[local_model(false).endpoint],"regions":["fixture-local"],
            "sensitivities":["normal","internal"],"diagnostic_body_capture":false,
            "limits":{"requests_per_hour":1000,"concurrency":4,"spend_microusd_per_hour":1000,"max_attempts":1,"timeout_ms":600}});
        for id in [self.scope.tenant_id, self.scope.binding_id] {
            sqlx::query(
                "INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) VALUES($1,$2,$3)",
            )
            .bind(self.scope.tenant_id)
            .bind(id)
            .bind(&policy)
            .execute(&self.pool)
            .await
            .unwrap();
        }
        for (surface, learned) in [(Surface::Rerank, false), (Surface::LearnedRerank, true)] {
            sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active_revision,active,active_health,active_checked_at) VALUES($1,$2,1,$3,'ready',clock_timestamp())")
                .bind(self.scope.binding_id).bind(surface.key()).bind(json!({"state":"model","selection":local_model(learned)})).execute(&self.pool).await.unwrap();
        }
    }
    pub fn samples(&self, count: usize) -> Value {
        json!({"selection":{"workspace_id":null,"observation_id":null},
            "samples":(0..count).map(|i|json!({"candidate_id":self.records[i%2].id,"query":format!("Synthetic training query {i}"),"recall_id":format!("review-{i}"),
            "signal":if i%2==0{"positive"}else{"negative"},"weight":1.0,"label_origin":"owner.explicit.v1","purpose":"recall"})).collect::<Vec<_>>()})
    }
    pub async fn artifact(&self) -> (Uuid, Uuid) {
        let export = self
            .ok("POST", "/training-exports", 0, self.samples(200))
            .await;
        let export_id = serde_json::from_value(export["id"].clone()).unwrap();
        let artifact = self
            .ok(
                "POST",
                "/artifacts",
                0,
                json!(ArtifactRequest {
                    export_id,
                    weights_sha256: digest(&json!(files())).unwrap(),
                    model: local_model(true),
                    files: files()
                }),
            )
            .await;
        let artifact_id = serde_json::from_value(artifact["id"].clone()).unwrap();
        (export_id, artifact_id)
    }
    pub fn evaluation(&self, artifact_id: Uuid) -> EvaluationRequest {
        EvaluationRequest {
            artifact_id,
            fixture_sha256: "b".repeat(64),
            fixture_revision: "synthetic-frozen-v1".into(),
            incumbent: local_model(false),
            observations: [
                (true, 0.8, 0.9),
                (true, 0.3, 0.85),
                (false, 0.5, 0.1),
                (false, 0.2, 0.2),
            ]
            .into_iter()
            .enumerate()
            .map(|(i, (expected, incumbent, challenger))| Observation {
                case_id: format!("case-{i}"),
                expected,
                incumbent,
                challenger,
                incumbent_ms: 80,
                challenger_ms: 70,
            })
            .collect(),
        }
    }
    pub async fn promoted(&self) -> (Uuid, Uuid) {
        self.configure().await;
        let (export, artifact) = self.artifact().await;
        let evaluation = self
            .ok("POST", "/evaluations", 0, json!(self.evaluation(artifact)))
            .await;
        self.ok(
            "POST",
            "/promote",
            0,
            json!({"artifact_id":artifact,"evaluation_id":evaluation["id"]}),
        )
        .await;
        (export, artifact)
    }
    pub async fn rank(
        &self,
        purpose: memory_protocol::memory::jobs::Purpose,
    ) -> Result<super::super::rank::Outcome> {
        self.rank_with_budget(purpose, Some(super::super::rank::Budget::DATABASE_TEST))
            .await
    }
    pub async fn rank_production_budget(
        &self,
        purpose: memory_protocol::memory::jobs::Purpose,
    ) -> Result<super::super::rank::Outcome> {
        self.rank_with_budget(purpose, None).await
    }
    async fn rank_with_budget(
        &self,
        purpose: memory_protocol::memory::jobs::Purpose,
        budget: Option<super::super::rank::Budget>,
    ) -> Result<super::super::rank::Outcome> {
        let query = memory_protocol::memory::retrieval::Recall {
            query: "Synthetic deploy".into(),
            ..Default::default()
        };
        let candidates = self
            .records
            .iter()
            .map(|r| (r.id.clone(), r.revision))
            .collect::<Vec<_>>();
        match budget {
            Some(budget) => {
                self.service
                    .rank_bounded(
                        &self.scope,
                        &self.fence,
                        &query,
                        &candidates,
                        purpose,
                        budget,
                    )
                    .await
            }
            None => {
                self.service
                    .rank(&self.scope, &self.fence, &query, &candidates, purpose)
                    .await
            }
        }
    }
    pub fn retrieval(&self) -> crate::memory::retrieval::Retrieval {
        self.retrieval_from(self.service.clone())
    }
    /// EX-187: the same lookups, with provider answers kept in or read from a recording.
    pub fn retrieval_with_tape(
        &self,
        tape: Arc<crate::memory::providers::registry::tape::Tape>,
    ) -> crate::memory::retrieval::Retrieval {
        self.retrieval_from(Rerank::new(
            self.pool.clone(),
            AuthoritySelection::OwnedFixture,
            self.service.providers.clone().with_tape(tape),
        ))
    }
    fn retrieval_from(&self, service: Rerank) -> crate::memory::retrieval::Retrieval {
        crate::memory::retrieval::Retrieval {
            store: self.service.store.clone(),
            provider: Some(Arc::new(super::super::retrieval::RetrievalProvider {
                rerank: service,
                embedding: None,
                space: memory_protocol::memory::retrieval::ModelSpace {
                    model: "optional-unconfigured".into(),
                    revision: "local".into(),
                    dimensions: 1,
                    normalization: "l2".into(),
                    query_encoding: "none".into(),
                    document_encoding: "none".into(),
                    assignment_revision: 0,
                },
            })),
        }
    }
}
