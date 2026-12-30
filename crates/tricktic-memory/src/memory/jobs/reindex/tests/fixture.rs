use super::*;
use memory_protocol::memory::providers::{Assignment, Capability, Limits, Placement, Policy};
use std::collections::BTreeMap;
use tokio::sync::Notify;
pub(super) struct Fake {
    pub calls: AtomicUsize,
    pub behavior: AtomicUsize,
    pub started: Notify,
    pub release: Notify,
    pub seen: std::sync::Mutex<Vec<(Uuid, String, String)>>,
}
impl Fake {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            behavior: AtomicUsize::new(0),
            started: Notify::new(),
            release: Notify::new(),
            seen: Default::default(),
        })
    }
}
#[async_trait::async_trait]
impl adapters::Adapter for Fake {
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        embeddings::ApiEmbedding::openrouter(None).catalog()
    }
    fn synthetic_probe(&self, m: &Model) -> Value {
        json!({"texts":["Synthetic connection test"],"purpose":"document","dimensions":m.parameters["dimensions"]})
    }
    fn sends(&self, _: &Model, _: &Value) -> bool {
        true
    }
    /// Behavior 7: the provider lists no price for the model.
    fn estimate(&self, _: &Model, _: &Value) -> Option<u64> {
        (self.behavior.load(Ordering::SeqCst) != 7).then_some(10)
    }
    async fn call(
        &self,
        p: &crate::memory::ports::Permit<'_>,
        m: &Model,
        _: Option<&crate::memory::providers::credentials::Material>,
        input: &Value,
    ) -> std::result::Result<adapters::Reply, adapters::Failure> {
        let count = self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push((
            p.effect_id,
            m.space.clone().unwrap(),
            input["purpose"].as_str().unwrap().into(),
        ));
        match self.behavior.load(Ordering::SeqCst) {
            1 => return Err(adapters::Failure::Quota),
            2 => return Err(adapters::Failure::Unknown),
            3 => {
                self.started.notify_one();
                self.release.notified().await;
            }
            6 if count == 0 => return Err(adapters::Failure::NotSent),
            8 => return Err(adapters::Failure::Unavailable),
            _ => {}
        }
        let dimensions = input["dimensions"].as_u64().unwrap() as usize;
        let vectors = input["texts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|_| {
                let mut v = vec![
                    0.0;
                    if self.behavior.load(Ordering::SeqCst) == 4 {
                        2
                    } else {
                        dimensions
                    }
                ];
                v[0] = 1.0;
                v
            })
            .collect::<Vec<_>>();
        Ok(adapters::Reply {
            value: json!({"space":m.space,"vectors":vectors,"usage":{"source":"reported","input_tokens":3,"total_tokens":3}}),
            observed_model: if self.behavior.load(Ordering::SeqCst) == 5 {
                "wrong".into()
            } else {
                m.model.clone()
            },
            billed_tokens: None,
            observed_revision: m.model_revision.clone(),
            cost: Cost::Observed { microusd: 7 },
        })
    }
}
pub(super) struct Fixture {
    pub pool: PgPool,
    _scratch: crate::db::scratch::ScratchDatabase,
    pub providers: Providers,
    pub service: Reindex,
    pub worker: Worker,
    pub store: ItemStore,
    pub scope: Scope,
    pub fence: Fence,
    pub fake: Arc<Fake>,
    pub records: Vec<Record>,
    pub grant: Uuid,
}
impl Fixture {
    pub async fn new(count: usize) -> Self {
        Self::with_adapter(count, None).await
    }
    pub async fn with_adapter(count: usize, adapter: Option<Arc<dyn adapters::Adapter>>) -> Self {
        Self::build(count, adapter, 0).await
    }
    /// The last `oversized` items exceed the embedding input bound.
    pub async fn with_oversized(count: usize, oversized: usize) -> Self {
        Self::build(count, None, oversized).await
    }
    async fn build(
        count: usize,
        adapter: Option<Arc<dyn adapters::Adapter>>,
        oversized: usize,
    ) -> Self {
        let (pool, scratch) = crate::db::scratch::ScratchDatabase::migrated("reindex").await;
        let user: Uuid = sqlx::query_scalar(
            "INSERT INTO users(display_name) VALUES('synthetic reindex') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let scope = Scope {
            // Sorts after the binding: the policy rows' lock order is not the
            // order of their ids (EX-301).
            tenant_id: Uuid::from_u128(Uuid::new_v4().as_u128() | 1 << 127),
            actor_id: Uuid::new_v4(),
            installation_id: Uuid::new_v4(),
            authority_id: Uuid::new_v4(),
            authority_epoch: 1,
            binding_id: Uuid::from_u128(Uuid::new_v4().as_u128() & !(1 << 127)),
            binding_revision: 1,
            repository_id: Some(Uuid::new_v4()),
            scope_type: "project".into(),
            upstream_owner_id: "fixture-owner".into(),
            upstream_project_id: "fixture-project".into(),
            actor_kind: ActorKind::Owner,
            grant_revision: 1,
            capabilities: vec![
                "memory.manage_models",
                "memory.manage_content",
                "memory.inspect",
                "memory.export",
                "memory.erase",
                "recall",
                "remember",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            sensitivities: vec!["normal".into()],
            read_only: false,
        };
        let grant = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)").bind(scope.authority_id).bind(scope.installation_id).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'fixture-owner')").bind(scope.tenant_id).bind(user).bind(scope.authority_id).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','fixture-project')").bind(scope.binding_id).bind(scope.tenant_id).bind(scope.repository_id).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '1 hour')").bind(grant).bind(scope.binding_id).bind(scope.actor_id).bind(Uuid::new_v4()).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'learn')").bind(scope.binding_id).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed,revision) VALUES($1,true,true,1)").bind(scope.binding_id).execute(&pool).await.unwrap();
        let fence = Fence {
            policy_epochs: vec![1, 1, 1],
            permission_revision: 1,
            deletion_watermark: 0,
            mode: Mode::Learn,
            paused: false,
        };
        let fake = Fake::new();
        let adapter = adapter.unwrap_or_else(|| fake.clone());
        let catalog = adapter.catalog();
        let policy = Policy {
            cloud_allowed: true,
            endpoints: catalog[0].endpoints.iter().map(|e| e.url.clone()).collect(),
            regions: vec![embeddings::REGION.into()],
            sensitivities: vec!["normal".into()],
            diagnostic_body_capture: false,
            limits: Limits {
                requests_per_hour: 100,
                concurrency: 4,
                spend_microusd_per_hour: 10000,
                max_attempts: 2,
                timeout_ms: 2000,
            },
        };
        for policy_scope in [scope.tenant_id, scope.binding_id] {
            sqlx::query(
                "INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) VALUES($1,$2,$3)",
            )
            .bind(scope.tenant_id)
            .bind(policy_scope)
            .bind(serde_json::to_value(&policy).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        }
        let provider = if catalog[0].model == embeddings::VOYAGE_MODEL {
            embeddings::VOYAGE
        } else {
            embeddings::OPENROUTER
        };
        let providers = Providers::new(
            pool.clone(),
            AuthoritySelection::OwnedFixture,
            Arc::new(Custody::fixture()),
            BTreeMap::from([(provider.into(), adapter)]),
        );
        let service = Reindex::new(
            pool.clone(),
            AuthoritySelection::OwnedFixture,
            providers.clone(),
        );
        let mut registry = crate::memory::jobs::registry::Registry::default();
        register_with(&mut registry, service.clone()).unwrap();
        let worker = Worker::new(pool.clone(), AuthoritySelection::OwnedFixture, registry);
        let store = ItemStore::new(pool.clone(), AuthoritySelection::OwnedFixture);
        let mut records = Vec::new();
        let mut versions = Vec::new();
        for i in 0..count {
            let mut r = domain::tests::record();
            r.id = format!("mem_{i:04}");
            if i + oversized >= count {
                r.content = "Synthetic oversized memory. ".repeat(400);
            }
            r.sensitivity = "normal".into();
            r.applicability = domain::Applicability::Project {
                repository_id: scope.repository_id.unwrap(),
            };
            r.read_only = false;
            r.pinned = false;
            let source = domain::Source {
                id: format!("source-{i}"),
                incarnation_id: Uuid::new_v4(),
                source_type: "run".into(),
                source_id: format!("synthetic-run-{i}"),
                trust_tier: "owner".into(),
                source_authority: "owner".into(),
                excerpt_ref: Some("Synthetic source.".into()),
                evidence_note: None,
                metadata: json!({}),
                created_at: "2026-01-01T00:00:00Z".into(),
                extensions: Default::default(),
            };
            versions.push(domain::Version {
                record: r.clone(),
                sources: vec![source],
                recorded_until: None,
                successor_id: None,
            });
            records.push(r);
        }
        store
            .import_fixture(
                &scope,
                &fence,
                crate::memory::store::items::fixture::FixturePage {
                    schema: domain::FIXTURE_SCHEMA.into(),
                    source_revision: domain::SOURCE_REVISION.into(),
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
            _scratch: scratch,
            pool,
            providers,
            service,
            worker,
            store,
            scope,
            fence,
            fake,
            records,
            grant,
        }
    }
    pub fn request(&self, method: &str, path: &str, revision: i64, body: Value) -> Dispatch {
        Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            scope: self.scope.clone(),
            fence: self.fence.clone(),
            method: method.into(),
            path: path.into(),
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
            .dispatch(self.request(
                method,
                &format!("/api/memory/v1/embeddings{path}"),
                revision,
                body,
            ))
            .await
    }
    pub async fn ok(&self, method: &str, path: &str, revision: i64, body: Value) -> Value {
        let result = self.call(method, path, revision, body).await;
        assert_eq!(result.status, 200, "{}", result.body);
        result.body
    }
    pub async fn provider(&self, method: &str, path: &str, revision: i64, body: Value) -> Value {
        let result = self
            .providers
            .dispatch(self.request(method, &format!("/api/v1{path}"), revision, body))
            .await;
        assert_eq!(result.status, 200, "{}", result.body);
        result.body
    }
    pub async fn ready(&self, dimensions: usize) -> i64 {
        let mut m = Model {
            provider: embeddings::OPENROUTER.into(),
            model: embeddings::OPENROUTER_MODEL.into(),
            model_revision: embeddings::revision(embeddings::OPENROUTER).unwrap().into(),
            catalog_revision: embeddings::CATALOG.into(),
            parameters: BTreeMap::from([("dimensions".into(), json!(dimensions))]),
            capability: Capability::Embedding,
            placement: Placement::Cloud,
            endpoint: embeddings::OPENROUTER_ENDPOINT.into(),
            region: embeddings::REGION.into(),
            credential: None,
            space: None,
        };
        let catalog = self
            .providers
            .dispatch(self.request("GET", "/api/v1/settings/model-catalogs", 0, Value::Null))
            .await
            .body;
        let endpoint = &catalog["catalogs"][0]["entries"][0]["endpoints"][0];
        m.provider = catalog["catalogs"][0]["provider"].as_str().unwrap().into();
        let entry = &catalog["catalogs"][0]["entries"][0];
        m.model = entry["model"].as_str().unwrap().into();
        m.model_revision = entry["revision"].as_str().unwrap().into();
        m.endpoint = endpoint["url"].as_str().unwrap().into();
        m.placement = serde_json::from_value(endpoint["placement"].clone()).unwrap();
        m.space = Some(embeddings::space::identity(&m).unwrap());
        // The account key the adapter's provider uses; a later call keeps it.
        for provider in ["openrouter", "voyage"] {
            self.providers
                .dispatch(self.request(
                    "PUT",
                    &format!("/api/v1/settings/model-credentials/{provider}"),
                    0,
                    json!({"material":"synthetic-embedding-key"}),
                ))
                .await;
        }
        let rev:i64=sqlx::query_scalar("SELECT revision FROM memory_provider_assignments WHERE binding_id=$1 AND surface='memory.embedding'").bind(self.scope.binding_id).fetch_optional(&self.pool).await.unwrap().unwrap_or(0);
        let draft = self
            .provider(
                "PATCH",
                "/settings/model-surfaces/memory.embedding/assignment",
                rev,
                json!({"action":"draft","assignment":Assignment::Model{selection:Box::new(m)}}),
            )
            .await;
        let rev = draft["revision"].as_i64().unwrap();
        let test = self
            .provider(
                "POST",
                "/settings/model-surfaces/memory.embedding/test",
                rev,
                Value::Null,
            )
            .await;
        assert_eq!(test["verified"], true, "{test}");
        let result = self
            .provider(
                "PATCH",
                "/settings/model-surfaces/memory.embedding/assignment",
                rev,
                json!({"action":"apply"}),
            )
            .await;
        result["active_revision"]
            .as_i64()
            .unwrap_or_else(|| result["revision"].as_i64().unwrap())
    }
    pub async fn preview(&self, rev: i64) -> Value {
        self.ok(
            "POST",
            "/reindex-preview",
            0,
            json!({"assignment_revision":rev,"selection":Selection::default()}),
        )
        .await
    }
    pub async fn activate(&self, rev: i64) -> Value {
        self.ok("POST", "/reindexes", 0, confirm(&self.preview(rev).await))
            .await
    }
    pub async fn drain(&self) {
        // No claim at this instant does not mean that queued work has settled.
        // Keep the worker's real due times and retry policy; never advance jobs
        // or resend uncertain effects to make a fixture complete.
        let mut executed = 0;
        loop {
            if let Some(c) = self.worker.claim().await.unwrap() {
                executed += 1;
                assert!(executed <= 20, "queue exceeded fixture dispatch bound");
                self.worker.execute(c).await.unwrap();
            } else {
                let pending: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM memory_jobs WHERE state IN ('queued','running'))",
                )
                .fetch_one(&self.pool)
                .await
                .unwrap();
                if !pending {
                    return;
                }
                tokio::task::yield_now().await;
            }
        }
    }
    pub async fn status(&self, run: Uuid) -> Value {
        self.ok("GET", &format!("/reindexes/{run}"), 0, Value::Null)
            .await
    }
    pub async fn switch(&self, run: Uuid, shadow: Option<Uuid>, rollback: bool) -> Value {
        let status = self.status(run).await;
        self.ok("POST",if rollback{"/rollback"}else{"/read-space"},status["read_revision"].as_i64().unwrap(),json!({"space_id":status["space"]["id"],"reindex_id":run,"shadow_id":shadow,"digest":status["switch_digest"]})).await
    }
}
