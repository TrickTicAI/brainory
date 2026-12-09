use super::*;
use crate::memory::providers::registry::adapters::Adapter as _;
use axum::{extract::State, routing::post, Json, Router};
#[derive(Default)]
pub(super) struct Server {
    pub calls: AtomicUsize,
    pub behavior: AtomicUsize,
    pub started: tokio::sync::Notify,
    pub bodies: tokio::sync::Mutex<Vec<Value>>,
}
async fn handle(
    State(s): State<Arc<Server>>,
    Json(body): Json<Value>,
) -> (axum::http::StatusCode, Json<Value>) {
    s.calls.fetch_add(1, Ordering::SeqCst);
    s.bodies.lock().await.push(body.clone());
    let behavior = s.behavior.load(Ordering::SeqCst);
    if behavior == 4 {
        s.started.notify_one();
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    if behavior == 12 {
        tokio::time::sleep(Duration::from_secs(6)).await;
    }
    if behavior == 14 {
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"SYNTHETIC_PRIVATE_DIAGNOSTIC"})),
        );
    }
    if behavior == 5 {
        return (
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error":"SYNTHETIC_PRIVATE_DIAGNOSTIC"})),
        );
    }
    let mode = Mode::ALL
        .into_iter()
        .chain([Mode::BoundedRecall])
        .find(|m| {
            m.schema_revision().replace('.', "_") == body["response_format"]["json_schema"]["name"]
        })
        .unwrap();
    let evidence: Value =
        serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
    let mut output = fake_output(&json!(Request::new(mode, evidence)));
    if behavior == 7 && output.get("results").is_some() {
        output["results"] = json!([output["results"][0], output["results"][0]]);
    }
    let text = if behavior == 1 {
        format!("```json\n{output}\n```")
    } else if behavior == 9 {
        format!("```json\n{output}")
    } else if behavior == 2 {
        "SYNTHETIC_PRIVATE_DIAGNOSTIC".into()
    } else {
        output.to_string()
    };
    let mut value = json!({"model":if behavior==6{"wrong/model"}else{body["model"].as_str().unwrap()},"choices":[{"finish_reason":"stop","message":{"content":text}}],"usage":{"cost":0.00001}});
    if behavior == 3 {
        value["choices"][0]["message"]["refusal"] = json!("SYNTHETIC_PRIVATE_DIAGNOSTIC");
    }
    if behavior == 8 {
        value["choices"] = json!([]);
    }
    if behavior == 10 {
        value["model"] = Value::Null;
    }
    if behavior == 13 {
        value["model"] = json!(format!("{}-r1", body["model"].as_str().unwrap()));
    }
    if behavior == 11 {
        value["choices"][0]["finish_reason"] = json!("content_filter");
    }
    (axum::http::StatusCode::OK, Json(value))
}
pub(super) fn contract() -> Contract {
    Contract {
        model: "fixture/structured".into(),
        revision: "fixture-r1".into(),
        catalog_revision: "fixture-c1".into(),
        provider: "fixture-provider".into(),
        retention: Retention::CollectionDenied,
        max_output_tokens: 2048,
        modes: Mode::ALL.to_vec(),
    }
}
pub(super) struct FaultAdapter {
    pub inner: Vec<OpenRouter>,
    pub unsent: AtomicUsize,
    pub attempts: AtomicUsize,
}
impl FaultAdapter {
    fn model(&self, m: &Model) -> &OpenRouter {
        self.inner
            .iter()
            .find(|a| a.catalog().iter().any(|entry| entry.model == m.model))
            .unwrap_or(&self.inner[0])
    }
}
#[async_trait::async_trait]
impl adapters::Adapter for FaultAdapter {
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        self.inner.iter().flat_map(|a| a.catalog()).collect()
    }
    fn synthetic_probe(&self, m: &Model) -> Value {
        self.model(m).synthetic_probe(m)
    }
    fn generation_modes(&self, m: &Model) -> Vec<Mode> {
        self.model(m).generation_modes(m)
    }
    fn generation_retention(&self, m: &Model) -> Option<Retention> {
        self.model(m).generation_retention(m)
    }
    fn sends(&self, m: &Model, v: &Value) -> bool {
        self.model(m).sends(m, v)
    }
    fn credential(&self, m: &Model) -> Option<&'static str> {
        self.model(m).credential(m)
    }
    async fn call(
        &self,
        p: &Permit<'_>,
        m: &Model,
        c: Option<&Material>,
        v: &Value,
    ) -> std::result::Result<adapters::Reply, adapters::Failure> {
        assert!(p.internal);
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if self
            .unsent
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
            .is_ok()
        {
            return Err(adapters::Failure::NotSent);
        }
        self.model(m).call(p, m, c, v).await
    }
}
pub(super) struct Fixture {
    pub pool: sqlx::PgPool,
    _scratch: crate::db::scratch::ScratchDatabase,
    pub service: Providers,
    pub scope: Scope,
    pub fence: Fence,
    pub record: Record,
    pub source: Source,
    pub model: Model,
    pub server: Arc<Server>,
    pub adapter: Arc<FaultAdapter>,
    server_task: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server_task.abort();
    }
}
impl Fixture {
    pub async fn new() -> Self {
        Self::modes(Mode::ALL.to_vec()).await
    }
    pub async fn modes(modes: Vec<Mode>) -> Self {
        Self::with(modes, BTreeMap::new()).await
    }
    /// `extra` adapters are installed beside the OpenRouter fixture adapter.
    pub async fn with(
        modes: Vec<Mode>,
        extra: BTreeMap<String, Arc<dyn adapters::Adapter>>,
    ) -> Self {
        let (pool, scratch) = isolated_pool().await;
        sqlx::query("UPDATE memory_usefulness_grading SET enabled=true WHERE singleton")
            .execute(&pool)
            .await
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/generate", listener.local_addr().unwrap());
        let server = Arc::new(Server::default());
        let app = Router::new()
            .route("/generate", post(handle))
            .with_state(server.clone());
        let server_task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let mut c = contract();
        c.modes = modes;
        let adapter = Arc::new(FaultAdapter {
            inner: ["fixture/structured", "fixture/judge", "fixture/alternate"]
                .into_iter()
                .map(|name| {
                    let mut c = c.clone();
                    c.model = name.into();
                    OpenRouter::new(c).unwrap().at(endpoint.clone())
                })
                .collect(),
            unsent: AtomicUsize::new(0),
            attempts: AtomicUsize::new(0),
        });
        let scope = Scope {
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
            capabilities: [
                "remember",
                "memory.inspect",
                "memory.manage_content",
                "memory.manage_models",
                "memory.export",
                "memory.erase",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            sensitivities: vec!["normal".into()],
            read_only: false,
        };
        let user: Uuid = sqlx::query_scalar(
            "INSERT INTO users(display_name) VALUES('synthetic generation') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)").bind(scope.authority_id).bind(scope.installation_id).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'fixture-owner')").bind(scope.tenant_id).bind(user).bind(scope.authority_id).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project',$4)").bind(scope.binding_id).bind(scope.tenant_id).bind(scope.repository_id).bind(&scope.upstream_project_id).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '1 hour')").bind(Uuid::new_v4()).bind(scope.binding_id).bind(scope.actor_id).bind(Uuid::new_v4()).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'learn')").bind(scope.binding_id).execute(&pool).await.unwrap();
        let fence = Fence {
            policy_epochs: vec![1, 1, 1],
            permission_revision: 1,
            deletion_watermark: 0,
            mode: memory_protocol::memory::Mode::Learn,
            paused: false,
        };
        let mut installed = extra;
        installed.insert(
            "openrouter-generation".into(),
            adapter.clone() as Arc<dyn adapters::Adapter>,
        );
        let service = Providers::new(
            pool.clone(),
            AuthoritySelection::OwnedFixture,
            Arc::new(Custody::fixture()),
            installed,
        );
        let mut record = domain::tests::record();
        record.sensitivity = "normal".into();
        record.scope_id = scope.upstream_project_id.clone();
        record.applicability = Applicability::Project {
            repository_id: scope.repository_id.unwrap(),
        };
        let source = Source {
            id: "synthetic-source".into(),
            incarnation_id: Uuid::new_v4(),
            source_type: "manual_note".into(),
            source_id: "synthetic-source-id".into(),
            trust_tier: "owner".into(),
            source_authority: "owner".into(),
            excerpt_ref: Some("Synthetic source".into()),
            evidence_note: None,
            metadata: json!({}),
            created_at: "2026-01-01T00:00:00Z".into(),
            extensions: Default::default(),
        };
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
                    items: vec![Version {
                        record: record.clone(),
                        sources: vec![source.clone()],
                        recorded_until: None,
                        successor_id: None,
                    }],
                    erased: vec![],
                    next_after: None,
                },
            )
            .await
            .unwrap();
        sqlx::query("CREATE TABLE generation_fixture_commits(id bigserial PRIMARY KEY,binding_id uuid,output jsonb)").execute(&pool).await.unwrap();
        let model = Model {
            provider: "openrouter-generation".into(),
            model: "fixture/structured".into(),
            model_revision: "fixture-r1".into(),
            catalog_revision: "fixture-c1".into(),
            parameters: Default::default(),
            capability: Capability::StructuredGeneration,
            placement: Placement::SelfHosted,
            endpoint,
            region: "global".into(),
            credential: None,
            space: None,
        };
        Self {
            _scratch: scratch,
            pool,
            service,
            scope,
            fence,
            record,
            source,
            model,
            server,
            adapter,
            server_task,
        }
    }
    pub fn dispatch(&self, method: &str, path: &str, revision: i64, body: Value) -> Dispatch {
        Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            scope: self.scope.clone(),
            fence: self.fence.clone(),
            method: method.into(),
            path: format!("/api/v1{path}"),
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
            .dispatch(self.dispatch(method, path, revision, body))
            .await
    }
    pub async fn ok(&self, method: &str, path: &str, revision: i64, body: Value) -> Value {
        let reply = self.call(method, path, revision, body).await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        reply.body
    }
    pub async fn policies(&self, timeout: u32) {
        let policy = json!({"cloud_allowed":true,"endpoints":[self.model.endpoint],"regions":["global"],"sensitivities":["normal"],"diagnostic_body_capture":false,
            "limits":{"requests_per_hour":1000,"concurrency":4,"spend_microusd_per_hour":100_000,"max_attempts":2,"timeout_ms":timeout}});
        for id in [self.scope.tenant_id, self.scope.binding_id] {
            sqlx::query("INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) VALUES($1,$2,$3) ON CONFLICT(scope_id) DO UPDATE SET policy=excluded.policy,revision=memory_provider_policies.revision+1").bind(self.scope.tenant_id).bind(id).bind(&policy).execute(&self.pool).await.unwrap();
        }
    }
    /// The account's OpenRouter key, saved before any model uses it.
    pub async fn account_key(&self) {
        self.ok(
            "PUT",
            "/settings/model-credentials/openrouter",
            0,
            json!({"material":"fixture-only-credential"}),
        )
        .await;
    }
    pub async fn configure(&self) {
        self.policies(120_000).await;
        self.account_key().await;
        for surface in [
            Surface::Distill,
            Surface::UsefulnessJudge,
            Surface::DistillQualityJudge,
            Surface::PromotionAuditJudge,
        ] {
            let mut m = self.model.clone();
            if surface != Surface::Distill {
                m.model = "fixture/judge".into();
            }
            let path = format!("/settings/model-surfaces/{}/assignment", surface.key());
            let draft = self
                .ok(
                    "PATCH",
                    &path,
                    0,
                    json!({"action":"draft","assignment":{"state":"model","selection":m}}),
                )
                .await;
            let revision = draft["revision"].as_i64().unwrap();
            assert_eq!(
                self.ok(
                    "POST",
                    &format!("/settings/model-surfaces/{}/test", surface.key()),
                    revision,
                    Value::Null
                )
                .await["verified"],
                true
            );
            self.ok("PATCH", &path, revision, json!({"action":"apply"}))
                .await;
        }
        sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,true,true)").bind(self.scope.binding_id).execute(&self.pool).await.unwrap();
    }
    pub fn reference(&self) -> Reference {
        Reference {
            scope: self.scope.clone(),
            fence: self.fence.clone(),
            egress_revision: 1,
            workspace_id: None,
            observation_id: None,
            purpose: Purpose::Learning,
            sources: vec![SourceRef {
                family: "items".into(),
                id: self.record.id.clone(),
                revision: self.record.revision,
                lineage: self.record.lineage_id,
                incarnation: self.source.incarnation_id,
            }],
        }
    }
}
// Worker maintenance spans bindings. Each case owns a private database in the
// throwaway test cluster; validate reruns creator-only cases after its role pass.
async fn isolated_pool() -> (sqlx::PgPool, crate::db::scratch::ScratchDatabase) {
    crate::db::scratch::ScratchDatabase::migrated("generation").await
}
