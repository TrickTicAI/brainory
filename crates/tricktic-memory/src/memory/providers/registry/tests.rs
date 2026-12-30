use super::*;
use crate::memory::ports::Permit;
use memory_protocol::memory::{ActorKind, Dispatch, DispatchReply, Mode, ADAPTER_VERSION};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
mod account;
mod admission;
mod chosen;
mod claude;
mod codex;
mod database;
mod defaults;
mod limits;
mod management;
mod settings;
mod transport;
mod worker;
struct Fake {
    calls: AtomicUsize,
    flat: AtomicBool,
    /// Requires the account key for provider "fixture" and records each key seen.
    keyed: AtomicBool,
    /// Offers the vendor's free key check, which refuses a key starting "dead".
    checks: AtomicBool,
    keys: std::sync::Mutex<Vec<String>>,
    behavior: AtomicUsize,
    entered: tokio::sync::Semaphore,
    resume: tokio::sync::Semaphore,
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
impl Fake {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            flat: AtomicBool::new(false),
            keyed: AtomicBool::new(false),
            checks: AtomicBool::new(false),
            keys: std::sync::Mutex::new(vec![]),
            behavior: AtomicUsize::new(0),
            entered: tokio::sync::Semaphore::new(0),
            resume: tokio::sync::Semaphore::new(0),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        })
    }
}
#[async_trait::async_trait]
impl adapters::Adapter for Fake {
    fn generation_modes(
        &self,
        _: &Model,
    ) -> Vec<memory_protocol::memory::providers::generation::Mode> {
        memory_protocol::memory::providers::generation::Mode::ALL.to_vec()
    }
    fn synthetic_probe(&self, model: &Model) -> Value {
        adapters::setup(model.capability)
    }
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        [
            Capability::Embedding,
            Capability::Rerank,
            Capability::StructuredGeneration,
        ]
        .into_iter()
        .flat_map(|capability| {
            ["fixture-model", "fixture-judge"].map(move |model| adapters::CatalogEntry {
                model: model.into(),
                revision: "r1".into(),
                catalog_revision: "c1".into(),
                allowed_parameters: vec![],
                capability,
                endpoints: vec![
                    adapters::Endpoint {
                        url: "https://provider.invalid/v1/embeddings".into(),
                        region: "fixture-region".into(),
                        placement: Placement::Cloud,
                    },
                    adapters::Endpoint {
                        url: "http://127.0.0.1:12345/model".into(),
                        region: "fixture-region".into(),
                        placement: Placement::SelfHosted,
                    },
                ],
            })
        })
        .collect()
    }
    fn sends(&self, _: &Model, _: &Value) -> bool {
        true
    }
    fn flat_rate(&self, _: &Model) -> bool {
        self.flat.load(Ordering::SeqCst)
    }
    fn credential(&self, _: &Model) -> Option<&'static str> {
        self.keyed.load(Ordering::SeqCst).then_some("fixture")
    }
    fn key_check(&self, provider: &str) -> Option<Model> {
        (self.checks.load(Ordering::SeqCst) && provider == "fixture").then(|| Model {
            provider: "fixture".into(),
            model: "fixture-model".into(),
            model_revision: "r1".into(),
            catalog_revision: "c1".into(),
            parameters: BTreeMap::new(),
            capability: Capability::StructuredGeneration,
            placement: Placement::Cloud,
            endpoint: "https://provider.invalid/v1/embeddings".into(),
            region: "fixture-region".into(),
            credential: None,
            space: None,
        })
    }
    async fn check_key(
        &self,
        _: &Model,
        key: &super::super::credentials::Material,
    ) -> std::result::Result<(), adapters::Failure> {
        if key.0.starts_with(b"dead") {
            Err(adapters::Failure::Credentials)
        } else {
            Ok(())
        }
    }
    async fn call(
        &self,
        p: &Permit<'_>,
        m: &Model,
        c: Option<&super::super::credentials::Material>,
        input: &Value,
    ) -> std::result::Result<adapters::Reply, adapters::Failure> {
        let count = self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(p.internal);
        assert!(!p.reference.fence.policy_epochs.is_empty());
        if let Some(c) = c {
            assert!(c.header().unwrap().is_sensitive());
            self.keys
                .lock()
                .unwrap()
                .push(String::from_utf8(c.0.clone()).unwrap());
        } else if self.keyed.load(Ordering::SeqCst) {
            return Err(adapters::Failure::Credentials);
        }
        match self.behavior.load(Ordering::SeqCst) {
            1 => return Err(adapters::Failure::Credentials),
            2 => return Err(adapters::Failure::Quota),
            3 => tokio::time::sleep(std::time::Duration::from_secs(1)).await,
            4 => return Err(adapters::Failure::Unknown),
            5 if count == 0 => return Err(adapters::Failure::NotSent),
            6 => return Err(adapters::Failure::Unavailable),
            10 => {
                self.entered.add_permits(1);
                self.resume.acquire().await.unwrap().forget();
            }
            9 => {
                self.started.notify_one();
                self.release.notified().await;
            }
            _ => {}
        }
        Ok(adapters::Reply {
            value: match m.capability {
                Capability::Embedding => json!({"space":m.space,"vectors":[[1.0,0.0]]}),
                Capability::Rerank => json!({"scores":[{"id":"setup","score":0.8}]}),
                Capability::StructuredGeneration if input.get("mode").is_some() => {
                    json!({"output":crate::memory::providers::generation::fake_output(input)})
                }
                Capability::StructuredGeneration => {
                    json!({"output":{"result":"synthetic query expansion"}})
                }
            },
            observed_model: if self.behavior.load(Ordering::SeqCst) == 8 {
                "unapproved-provider-response".into()
            } else {
                m.model.clone()
            },
            billed_tokens: None,
            observed_revision: m.model_revision.clone(),
            cost: if self.behavior.load(Ordering::SeqCst) == 7 {
                Cost::Estimated { microusd: 5 }
            } else {
                Cost::Observed { microusd: 7 }
            },
        })
    }
}
struct Fixture {
    pool: PgPool,
    _scratch: Option<crate::db::scratch::ScratchDatabase>,
    service: Providers,
    scope: Scope,
    tenant_scope: Option<Scope>,
    fence: Fence,
    fake: Arc<Fake>,
}
impl Fixture {
    async fn new() -> Self {
        let (pool, scratch) = database::isolated_pool().await;
        let mut fixture = Self::seed(pool, Fake::new(), None).await;
        fixture._scratch = Some(scratch);
        fixture
    }
    async fn seed(pool: PgPool, fake: Arc<Fake>, tenant: Option<Uuid>) -> Self {
        let new_tenant = tenant.is_none();
        let (tenant, authority, installation) = if let Some(id) = tenant {
            let (authority,installation):(Uuid,Uuid)=sqlx::query_as("SELECT a.authority_id,v.installation_id FROM memory_facade_accounts a JOIN memory_facade_authorities v ON v.id=a.authority_id WHERE a.id=$1").bind(id).fetch_one(&pool).await.unwrap();
            (id, authority, installation)
        } else {
            let user: Uuid = sqlx::query_scalar(
                "INSERT INTO users(display_name) VALUES('synthetic providers') RETURNING id",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            let (tenant, authority, installation) =
                (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)").bind(authority).bind(installation).execute(&pool).await.unwrap();
            sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'fixture-owner')").bind(tenant).bind(user).bind(authority).execute(&pool).await.unwrap();
            (tenant, authority, installation)
        };
        let scope = Scope {
            tenant_id: tenant,
            actor_id: Uuid::new_v4(),
            installation_id: installation,
            authority_id: authority,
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
                "memory.manage_models".into(),
                "memory.manage_content".into(),
                "memory.inspect".into(),
                "memory.export".into(),
                "memory.erase".into(),
                "remember".into(),
            ],
            sensitivities: vec!["normal".into()],
            read_only: false,
        };
        sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project',$4)").bind(scope.binding_id).bind(tenant).bind(scope.repository_id).bind(&scope.upstream_project_id).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '1 hour')").bind(Uuid::new_v4()).bind(scope.binding_id).bind(scope.actor_id).bind(Uuid::new_v4()).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'learn')").bind(scope.binding_id).execute(&pool).await.unwrap();
        let tenant_scope = if new_tenant {
            let mut t = scope.clone();
            t.binding_id = Uuid::new_v4();
            t.repository_id = None;
            t.scope_type = "global_user".into();
            sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,scope_type,upstream_project_id) VALUES($1,$2,'global_user',$3)").bind(t.binding_id).bind(tenant).bind(&t.upstream_project_id).execute(&pool).await.unwrap();
            sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '1 hour')").bind(Uuid::new_v4()).bind(t.binding_id).bind(t.actor_id).bind(Uuid::new_v4()).bind(&t.capabilities).bind(&t.sensitivities).execute(&pool).await.unwrap();
            sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'learn')").bind(t.binding_id).execute(&pool).await.unwrap();
            Some(t)
        } else {
            None
        };
        let fence = Fence {
            policy_epochs: vec![1, 1, 1],
            permission_revision: 1,
            deletion_watermark: 0,
            mode: Mode::Learn,
            paused: false,
        };
        let mut adapters: BTreeMap<String, Arc<dyn adapters::Adapter>> = BTreeMap::new();
        adapters.insert("fixture".into(), fake.clone());
        let service = Providers::new(
            pool.clone(),
            AuthoritySelection::OwnedFixture,
            Arc::new(Custody::fixture()),
            adapters,
        );
        Self {
            _scratch: None,
            pool,
            service,
            scope,
            tenant_scope,
            fence,
            fake,
        }
    }
    fn request(&self, method: &str, path: &str, revision: i64, body: Value) -> Dispatch {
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
    async fn call(&self, method: &str, path: &str, revision: i64, body: Value) -> DispatchReply {
        let tenant = path == "/settings/memory-budget" && body["scope"] == "tenant";
        let mut request = self.request(method, path, revision, body);
        if tenant {
            request.scope = self.tenant_scope.clone().unwrap();
        }
        self.service.dispatch(request).await
    }
    async fn ok(&self, method: &str, path: &str, revision: i64, body: Value) -> Value {
        let r = self.call(method, path, revision, body).await;
        assert_eq!(r.status, 200, "{}", r.body);
        r.body
    }
    fn assignment(&self) -> Assignment {
        Assignment::Model {
            selection: Box::new(Model {
                provider: "fixture".into(),
                model: "fixture-model".into(),
                model_revision: "r1".into(),
                catalog_revision: "c1".into(),
                parameters: BTreeMap::new(),
                capability: Capability::Embedding,
                placement: Placement::Cloud,
                endpoint: "https://provider.invalid/v1/embeddings".into(),
                region: "fixture-region".into(),
                credential: None,
                space: Some("fixture-embedding-r1".into()),
            }),
        }
    }
    async fn draft(&self, assignment: Assignment) -> i64 {
        self.ok(
            "PATCH",
            "/settings/model-surfaces/memory.embedding/assignment",
            0,
            json!({"action":"draft","assignment":assignment}),
        )
        .await["revision"]
            .as_i64()
            .unwrap()
    }
    async fn policies(&self, tenant: bool) {
        for scope in if tenant {
            vec!["tenant", "project"]
        } else {
            vec!["project"]
        } {
            self.ok(
                "PUT",
                "/settings/memory-budget",
                0,
                json!({"scope":scope,"policy":policy()}),
            )
            .await;
        }
    }
    async fn test(&self, revision: i64) -> Value {
        self.ok(
            "POST",
            "/settings/model-surfaces/memory.embedding/test",
            revision,
            Value::Null,
        )
        .await
    }
}
fn policy() -> Policy {
    Policy {
        cloud_allowed: true,
        endpoints: vec!["https://provider.invalid/v1/embeddings".into()],
        regions: vec!["fixture-region".into()],
        sensitivities: vec!["normal".into()],
        diagnostic_body_capture: false,
        limits: Limits {
            requests_per_hour: 100,
            concurrency: 4,
            spend_microusd_per_hour: 1000,
            max_attempts: 2,
            // Ordinary assertions must not race a 200ms shared-runner slice.
            // Dedicated deadline tests explicitly select their short budget.
            timeout_ms: 2_000,
        },
    }
}

mod throwaway;
mod throwaway_pipeline;
