//! The measured service and worker (EX-294): the same library, schedule, pool
//! sizes and thread counts as `memory-service` and `memory-worker`, in two
//! processes, with every provider call answered here. Nothing is ever sent.
//!
//! `scripts/dev/speed/measure.py` copies this folder into the commit it
//! measures, builds it as a release and starts it through the ignored test
//! `measured_process`. It runs on the disposable database only.
use anyhow::{anyhow, bail, Result};
use memory_protocol::{
    memory::providers::{generation::Mode, Capability, Cost, Model, Surface},
    Uuid,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};
use tricktic_memory::{
    auth, db,
    memory::{
        jobs::{self, reindex},
        ports::Permit,
        providers::{
            catalog::{self, Kind, Listed, Unlisted},
            credentials::{Custody, Material},
            embeddings, generation,
            registry::{
                adapters::{Adapter, CatalogEntry, Failure, Reply},
                defaults, Providers,
            },
            rerank,
        },
        retrieval::models,
        runtime_authority::RuntimeAuthority,
        safety,
        service::{serving, settings, warmup, Authority},
    },
};

const WRITER: &str = "fixture/writer-small";
const OWNER: &str = "speed-owner";
const CAPABILITIES: &[&str] = &[
    "recall",
    "remember",
    "correct",
    "forget",
    "mcp",
    "memory.inspect",
    "memory.manage_content",
    "memory.manage_models",
    "memory.manage_policy",
    "memory.manage_clients",
    "memory.mark_useful",
    "memory.manage_recovery",
    "memory.export",
    "memory.erase",
];

fn setting(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}
fn required(name: &str) -> Result<String> {
    setting(name).ok_or_else(|| anyhow!("{name} is missing"))
}

// ------------------------------------------------------------ pretend answers

/// Word -> meaning, in English and Hebrew. A word that is not listed means itself.
fn meanings() -> &'static BTreeMap<String, String> {
    static WORDS: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    WORDS.get_or_init(|| {
        setting("SPEED_WORDS")
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    })
}
fn concepts(text: &str) -> BTreeSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 1)
        .map(|w| meanings().get(w).cloned().unwrap_or_else(|| w.into()))
        .filter(|w| w != "-")
        .collect()
}
/// FNV-1a: the same numbers in every run and on every computer.
fn hash(text: &str, salt: u64) -> u64 {
    text.bytes().fold(
        0xcbf2_9ce4_8422_2325 ^ salt.wrapping_mul(0x9e37_79b9_7f4a_7c15),
        |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3),
    )
}
/// Texts that share meanings point the same way, in either language.
fn embedding(text: &str, dimensions: usize) -> Vec<f64> {
    let mut vector = vec![0.0; dimensions];
    for concept in concepts(text) {
        for salt in 0..8 {
            let h = hash(&concept, salt);
            vector[(h >> 1) as usize % dimensions] += if h & 1 == 0 { 1.0 } else { -1.0 };
        }
    }
    let norm = vector.iter().map(|v| v * v).sum::<f64>().sqrt();
    if norm == 0.0 {
        vector[0] = 1.0;
    } else {
        vector.iter_mut().for_each(|v| *v /= norm);
    }
    vector
}
/// How many of the question's meanings a document holds; shorter wins a tie.
fn relevance(query: &str, document: &str) -> f64 {
    let (asked, held) = (concepts(query), concepts(document));
    let shared = asked.intersection(&held).count() as f64;
    let covered = shared / asked.len().max(1) as f64;
    let focused = shared / held.len().max(1) as f64;
    let score = 0.02 + 0.9 * covered + 0.05 * focused;
    // Deliberate damage, to prove that the answer check notices it.
    if setting("SPEED_DAMAGE").as_deref() == Some("ranking") {
        1.0 - score
    } else {
        score
    }
}
/// What one ranking was handed: the question, how many documents, and a checksum of
/// their ids and texts in their order (EX-295).
fn handed(input: &Value) -> Value {
    let documents = input["documents"].as_array().cloned().unwrap_or_default();
    let mut sum = Sha256::new();
    for part in documents.iter().flat_map(|d| [&d["id"], &d["text"]]) {
        let part = part.as_str().unwrap_or_default();
        sum.update((part.len() as u64).to_le_bytes());
        sum.update(part);
    }
    json!({"query": input["query"], "count": documents.len(), "documents": format!("{:x}", sum.finalize())})
}
/// Written down only while the measuring script has put the file there.
fn write_down(input: &Value) {
    let Some(home) = setting("SPEED_HOME") else {
        return;
    };
    let file = std::fs::OpenOptions::new()
        .append(true)
        .open(Path::new(&home).join("reranked.jsonl"));
    if let Ok(mut file) = file {
        // One write for the whole line: several rankings may run at once.
        file.write_all(format!("{}\n", handed(input)).as_bytes())
            .expect("the ranking is written down");
    }
}
/// The smallest valid answer of each Writer and Judge job.
fn written(input: &Value) -> Value {
    let evidence = &input["evidence"];
    let each = |key: &str| evidence[key].as_array().cloned().unwrap_or_default();
    match input["mode"].as_str().unwrap_or_default() {
        "bounded_recall" => {
            json!({"action":"abstain","query":"","id":"","relation":"","ids":[]})
        }
        "distill" | "reflection" => json!({"facts": []}),
        "entities" => json!({"items": each("items").iter().map(|item| json!({"id": item["id"],
            "entities": [{"name": "Speed memory", "kind": "concept", "aliases": []}]})).collect::<Vec<_>>()}),
        "usefulness" => {
            json!({"verdict": "unknown", "score": 0, "reason": "Insufficient evidence"})
        }
        mode => json!({"results": each("candidates").iter().map(|candidate| {
            let mut result = json!({"id": candidate["id"], "score": 0, "reason": "Not established"});
            if mode == "correction" {
                result["relationship"] = json!("unsure");
                result["reason"] = json!("unsure: missing evidence");
            }
            if mode == "promotion_audit" {
                result["approved"] = json!(false);
            }
            result
        }).collect::<Vec<_>>()}),
    }
}

struct Lists;
#[async_trait::async_trait]
impl catalog::Source for Lists {
    fn credential(&self) -> &'static str {
        "openrouter"
    }
    async fn prices(&self) -> std::result::Result<Vec<Listed>, Unlisted> {
        let entry = |kind, model: &str, structured_output| Listed {
            kind,
            model: model.into(),
            revision: "fixture-r1".into(),
            name: model.into(),
            structured_output,
            price: None,
        };
        Ok(vec![
            entry(Kind::Embedding, embeddings::OPENROUTER_VOYAGE_MODEL, false),
            entry(Kind::Generation, WRITER, true),
        ])
    }
    async fn account(&self, _: &Material) -> std::result::Result<Vec<Listed>, Unlisted> {
        self.prices().await
    }
}

/// An installed adapter with its network call answered here.
struct Pretend(Arc<dyn Adapter>);
#[async_trait::async_trait]
impl Adapter for Pretend {
    fn catalog(&self) -> Vec<CatalogEntry> {
        self.0.catalog()
    }
    fn generation_modes(&self, model: &Model) -> Vec<Mode> {
        self.0.generation_modes(model)
    }
    fn generation_retention(
        &self,
        model: &Model,
    ) -> Option<memory_protocol::memory::providers::generation::Retention> {
        self.0.generation_retention(model)
    }
    fn synthetic_probe(&self, model: &Model) -> Value {
        self.0.synthetic_probe(model)
    }
    fn sends(&self, model: &Model, input: &Value) -> bool {
        self.0.sends(model, input)
    }
    fn estimate(&self, model: &Model, input: &Value) -> Option<u64> {
        self.0.estimate(model, input)
    }
    fn flat_rate(&self, model: &Model) -> bool {
        self.0.flat_rate(model)
    }
    fn credential(&self, model: &Model) -> Option<&'static str> {
        self.0.credential(model)
    }
    fn listing(&self) -> Option<&'static str> {
        self.0.listing()
    }
    fn key_check(&self, provider: &str) -> Option<Model> {
        self.0.key_check(provider)
    }
    async fn check_key(&self, _: &Model, _: &Material) -> std::result::Result<(), Failure> {
        Ok(())
    }
    fn renews_credential(&self, model: &Model) -> bool {
        self.0.renews_credential(model)
    }
    async fn call(
        &self,
        _: &Permit<'_>,
        model: &Model,
        key: Option<&Material>,
        input: &Value,
    ) -> std::result::Result<Reply, Failure> {
        if key.is_none() {
            return Err(Failure::Credentials);
        }
        if model.capability == Capability::Rerank {
            write_down(input);
        }
        // A real provider takes time. Zero by default, so that counts do not
        // depend on how often something is asked while a call is running.
        let delay = setting("SPEED_PROVIDER_MS").and_then(|v| v.parse().ok());
        if let Some(delay) = delay.filter(|ms| *ms > 0) {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        let list = |key: &str| input[key].as_array().cloned().unwrap_or_default();
        let value = match model.capability {
            Capability::Embedding => {
                let dimensions = input["dimensions"].as_u64().unwrap_or(1024) as usize;
                let vectors: Vec<_> = list("texts")
                    .iter()
                    .map(|text| embedding(text.as_str().unwrap_or_default(), dimensions))
                    .collect();
                json!({"space": model.space, "vectors": vectors})
            }
            Capability::Rerank => {
                let query = input["query"].as_str().unwrap_or_default();
                let scores: Vec<_> = list("documents")
                    .iter()
                    .map(|d| {
                        json!({"id": d["id"],
                        "score": relevance(query, d["text"].as_str().unwrap_or_default())})
                    })
                    .collect();
                json!({"scores": scores})
            }
            Capability::StructuredGeneration => json!({"output": written(input)}),
        };
        Ok(Reply {
            value,
            observed_model: model.model.clone(),
            billed_tokens: None,
            observed_revision: model.model_revision.clone(),
            cost: Cost::Observed { microusd: 0 },
        })
    }
}

fn providers(context: RuntimeAuthority, custody: Arc<Custody>) -> Result<Providers> {
    let book = catalog::Book::new(BTreeMap::from([(
        catalog::openrouter::SOURCE.to_owned(),
        Arc::new(Lists) as Arc<dyn catalog::Source>,
    )]));
    let shipped = models::shipped(Surface::Embedding, embeddings::OPENROUTER_VOYAGE)
        .ok_or_else(|| anyhow!("the release ships no Search model"))?;
    let mut search = embeddings::ApiEmbedding::openrouter_voyage(None);
    if let Some(listed_as) = shipped.listed_as {
        search = search.quoted(catalog::Quote::new(book.clone(), listed_as));
    }
    let installed: [(&str, Arc<dyn Adapter>); 3] = [
        (embeddings::OPENROUTER_VOYAGE, Arc::new(search)),
        (
            rerank::OPENROUTER_PROVIDER,
            Arc::new(rerank::RerankAdapter::openrouter_voyage(None)),
        ),
        (
            generation::LIVE_PROVIDER,
            Arc::new(generation::OpenRouterLive::new(book.clone())),
        ),
    ];
    let installed = installed
        .into_iter()
        .map(|(name, a)| (name.to_owned(), Arc::new(Pretend(a)) as Arc<dyn Adapter>))
        .collect();
    Ok(Providers::with_context(context, custody, installed)
        .with_catalog(book)
        .with_shipped_search())
}

// ------------------------------------------------------------ the invented owner

/// Fixed identities, so that every fill gives the same ids.
pub fn fixed(name: &str) -> Uuid {
    let (a, b) = (hash(name, 1), hash(name, 2));
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&a.to_be_bytes());
    bytes[8..].copy_from_slice(&b.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

/// One account as a fresh install holds it: global memory and the projects.
async fn seed(pool: &db::PgPool, projects: &[String]) -> Result<Value> {
    let (user, authority, account, actor) = (
        fixed("user"),
        fixed("authority"),
        fixed("account"),
        fixed("actor"),
    );
    sqlx::query("INSERT INTO users(id,display_name) VALUES($1,'speed owner')")
        .bind(user)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)")
        .bind(authority).bind(fixed("installation")).execute(pool).await?;
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,$4)")
        .bind(account).bind(user).bind(authority).bind(OWNER).execute(pool).await?;
    let capabilities: Vec<String> = CAPABILITIES.iter().map(|c| (*c).into()).collect();
    let mut bindings = serde_json::Map::new();
    let scopes = std::iter::once(("global_user", OWNER.to_owned()))
        .chain(projects.iter().map(|p| ("project", p.clone())));
    for (kind, name) in scopes {
        let binding = fixed(&format!("binding:{name}"));
        let repository = (kind == "project").then(|| fixed(&format!("repository:{name}")));
        sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,$4,$5)")
            .bind(binding).bind(account).bind(repository).bind(kind).bind(&name).execute(pool).await?;
        sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode,paused) VALUES($1,false,ARRAY[1,1,1],1,false,'off',true)")
            .bind(binding).execute(pool).await?;
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$1,$4,ARRAY['normal','internal','sensitive'],false,now()+interval '1 day')")
            .bind(fixed(&format!("grant:{name}"))).bind(binding).bind(actor).bind(&capabilities).execute(pool).await?;
        serving::enable(pool, binding, false).await?;
        let key = if kind == "project" { &name } else { "global" };
        bindings.insert(key.into(), json!(binding));
    }
    let token = format!("memhost_{}", Uuid::new_v4().simple());
    sqlx::query("INSERT INTO memory_host_credentials(id,account_id,token_hash,expires_at) VALUES($1,$2,$3,clock_timestamp()+interval '1 day')")
        .bind(fixed("host")).bind(account).bind(auth::hash_secret(&token)).execute(pool).await?;
    sqlx::query("INSERT INTO memory_first_run(account_id) VALUES($1)")
        .bind(account)
        .execute(pool)
        .await?;
    let setup = settings::issue_setup_code(pool, Some(account), false).await?;
    Ok(
        json!({"account": account, "bindings": bindings, "host_token": token, "setup_code": setup.code}),
    )
}

// ------------------------------------------------------------ the processes

fn private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?
        .write_all(bytes)?;
    Ok(())
}

/// The wrapper's own database: its container, user and database name.
fn disposable_url() -> Result<String> {
    let container = required("TRICKTIC_TEST_CONTAINER")?;
    let ours = container.strip_prefix("tricktic-mem-test-");
    if !ours.is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit())) {
        bail!("disposable wrapper identity required");
    }
    let url = required("TRICKTIC_MEMORY_DATABASE_URL")?;
    let parsed = reqwest::Url::parse(&url).map_err(|_| anyhow!("invalid database address"))?;
    if parsed.host_str() != Some("127.0.0.1") || parsed.path() != "/memory_test" {
        bail!("disposable scratch database required");
    }
    Ok(url)
}

/// The worker's pool, with the settings of `jobs::startup::connect_pool`.
async fn worker_pool(url: &str) -> Result<db::PgPool> {
    use sqlx::ConnectOptions;
    let options = url
        .parse::<sqlx::postgres::PgConnectOptions>()?
        .disable_statement_logging();
    Ok(sqlx::postgres::PgPoolOptions::new()
        .max_connections(db::WORKER_CONNECTIONS)
        .min_connections(0)
        .acquire_timeout(Duration::from_secs(2))
        .after_connect(|c, _| {
            Box::pin(async move {
                for set in [
                    "SET application_name='tricktic-memory-worker'",
                    "SET statement_timeout='5s'",
                    "SET lock_timeout='1s'",
                ] {
                    sqlx::query(set).execute(&mut *c).await?;
                }
                Ok(())
            })
        })
        .connect_with(options)
        .await?)
}

async fn service(url: &str, home: &Path, custody: Arc<Custody>) -> Result<()> {
    let pool = db::connect_url(url).await?;
    let mut state = json!({});
    if let Some(projects) = setting("SPEED_SEED") {
        db::run_migrations(&pool).await?;
        let projects: Vec<String> = projects.split(',').map(Into::into).collect();
        state = seed(&pool, &projects).await?;
    }
    let context = RuntimeAuthority::serving(pool.clone());
    let authority = Authority::with_context(context.clone())
        .with_providers(providers(context, custody.clone())?)
        .ok_or_else(|| anyhow!("composition rejected"))?
        .with_safety(safety::Settings::local(home.join("backups"), Some(custody)));
    let api = tokio::net::TcpListener::bind(required("SPEED_API")?).await?;
    let site = tokio::net::TcpListener::bind(required("SPEED_SITE")?).await?;
    let (api_address, site_address) = (api.local_addr()?, site.local_addr()?);
    if !api_address.ip().is_loopback() || !site_address.ip().is_loopback() {
        bail!("the measured service listens on this computer only");
    }
    let config = settings::SettingsConfig::new(Some(&site_address.to_string()), None)?
        .with_agent_listen(api_address);
    let pages = authority.settings(config).router();
    let agents = authority.router();
    // As memory-service does before it answers its first lookup.
    let _ = warmup::warm_up(&pool).await;
    state["api"] = json!(format!("http://{api_address}"));
    state["site"] = json!(format!("http://{site_address}/"));
    private_file(
        Path::new(&required("SPEED_STATE")?),
        &serde_json::to_vec(&state)?,
    )?;
    let stop = || async {
        let _ = tokio::signal::ctrl_c().await;
    };
    let pages = axum::serve(site, pages).with_graceful_shutdown(stop());
    let agents = axum::serve(api, agents).with_graceful_shutdown(stop());
    tokio::try_join!(async { pages.await }, async { agents.await })?;
    pool.close().await;
    Ok(())
}

/// Backups as an installed worker makes and proves them: of its own database,
/// into its own folder. `disposable_url` has already checked that database.
fn backups(url: &str, home: &Path, custody: Arc<Custody>) -> safety::Settings {
    let mut settings = safety::Settings::local(home.join("backups"), Some(custody));
    settings.database_url = Some(url.into());
    settings.restore_url = Some(url.into());
    settings
}

/// The serving worker's composition: every job it runs, on this database.
fn composed(
    context: &RuntimeAuthority,
    url: &str,
    home: &Path,
    custody: Arc<Custody>,
) -> Result<(jobs::Worker, reindex::Reindex)> {
    let (mut registry, providers) = jobs::startup::learning_registry_with_context(
        context.clone(),
        providers(context.clone(), custody.clone())?,
    )
    .map_err(|_| anyhow!("worker registration failed"))?;
    let indexer = reindex::Reindex::with_context(context.clone(), providers)
        .map_err(|_| anyhow!("re-index unavailable"))?;
    reindex::register_with(&mut registry, indexer.clone())
        .map_err(|_| anyhow!("worker registration failed"))?;
    let worker = jobs::Worker::with_context(context.clone(), registry)
        .map_err(|_| anyhow!("worker unavailable"))?
        .with_safety(backups(url, home, custody));
    Ok((worker, indexer))
}

async fn worker(url: &str, home: &Path, custody: Arc<Custody>) -> Result<()> {
    let context = RuntimeAuthority::serving(worker_pool(url).await?);
    let (worker, _) = composed(&context, url, home, custody)?;
    jobs::startup::run(worker)
        .await
        .map_err(|error| anyhow!("worker stopped: {error}"))
}

/// Filling only: the worker's index duty and its jobs, without the pauses.
async fn index(url: &str, home: &Path, custody: Arc<Custody>) -> Result<()> {
    let context = RuntimeAuthority::serving(worker_pool(url).await?);
    let (worker, indexer) = composed(&context, url, home, custody)?;
    loop {
        let _ = defaults::reconcile(&context).await;
        let steps = indexer.advance_continuous().await.unwrap_or(0)
            + indexer.advance_accounts().await.unwrap_or(0);
        let ran = worker.run_one().await.unwrap_or(false);
        if steps == 0 && !ran {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

pub async fn run() -> Result<()> {
    let role = required("SPEED_ROLE")?;
    let url = disposable_url()?;
    let home = PathBuf::from(required("SPEED_HOME")?);
    let custody = Arc::new(
        Custody::load(&home.join("custody")).map_err(|_| anyhow!("custody key rejected"))?,
    );
    match role.as_str() {
        "service" => service(&url, &home, custody).await,
        "worker" => worker(&url, &home, custody).await,
        "index" => index(&url, &home, custody).await,
        _ => bail!("unknown role"),
    }
}

/// `scripts/dev/speed/fill.py` stores vectors it computed itself. Both must
/// give the same numbers, or the invented memories would not be found.
#[test]
fn the_pretend_embedding_is_the_one_the_fill_stores() {
    let found: Vec<(usize, f64)> = embedding("Crane מנוף", 1024)
        .into_iter()
        .enumerate()
        .filter(|(_, v)| *v != 0.0)
        .map(|(at, v)| (at, v * 4.0))
        .collect();
    let plus = [24, 162, 264, 497, 589, 818, 851, 963];
    let minus = [270, 504, 734, 823, 831, 912, 913, 1009];
    assert_eq!(found.len(), plus.len() + minus.len());
    for (at, value) in found {
        let sign = if plus.contains(&at) { 1.0 } else { -1.0 };
        assert!(plus.contains(&at) || minus.contains(&at), "{at}");
        assert!((value - sign).abs() < 1e-9, "{at}: {value}");
    }
}

#[test]
fn the_checksum_of_a_ranking_sees_every_id_text_and_place() {
    let ranking = |documents: &[(&str, &str)]| {
        let documents: Vec<_> = documents
            .iter()
            .map(|(id, text)| json!({"id": id, "text": text}))
            .collect();
        handed(&json!({"query": "q", "documents": documents}))["documents"].clone()
    };
    let first = ranking(&[("a", "one"), ("b", "two")]);
    assert_eq!(first, ranking(&[("a", "one"), ("b", "two")]));
    for other in [
        ranking(&[("b", "two"), ("a", "one")]),
        ranking(&[("a", "one"), ("b", "2")]),
        ranking(&[("a", "one"), ("c", "two")]),
        ranking(&[("a", "one")]),
        ranking(&[("a", "oneb"), ("", "two")]),
    ] {
        assert_ne!(first, other);
    }
}
