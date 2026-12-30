//! EX-298 opt-in timing of whole lookups on a disposable restore. Provider
//! answers are invented after a fixed delay and there is no network client for
//! the JEV selector, so nothing is sent or paid.
//! Prints stage timings and one digest of the selected IDs, never content.
use super::*;
use crate::memory::providers::{
    credentials::{Custody, Material},
    embeddings, jev, registry,
    registry::{adapters, Providers},
    rerank,
};
use memory_protocol::memory::providers::{Cost, Model};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Invented {
    real: Box<dyn adapters::Adapter>,
    vectors: Arc<Vec<Vec<f64>>>,
    delay: Duration,
    calls: Arc<AtomicUsize>,
}
fn place(text: &str) -> usize {
    let digest = Sha256::digest(text.as_bytes());
    usize::from(digest[0]) * 256 + usize::from(digest[1])
}
#[async_trait::async_trait]
impl adapters::Adapter for Invented {
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        self.real.catalog()
    }
    fn synthetic_probe(&self, m: &Model) -> Value {
        self.real.synthetic_probe(m)
    }
    fn sends(&self, _: &Model, _: &Value) -> bool {
        true
    }
    fn credential(&self, m: &Model) -> Option<&'static str> {
        self.real.credential(m)
    }
    async fn call(
        &self,
        _: &crate::memory::ports::Permit<'_>,
        m: &Model,
        _: Option<&Material>,
        input: &Value,
    ) -> std::result::Result<adapters::Reply, adapters::Failure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        let value = if let Some(texts) = input["texts"].as_array() {
            json!({"space":m.space,"vectors":texts.iter()
                .map(|t| &self.vectors[place(t.as_str().unwrap()) % self.vectors.len()])
                .collect::<Vec<_>>()})
        } else {
            json!({"scores":input["documents"].as_array().unwrap().iter().map(|d| {
                let id = d["id"].as_str().unwrap();
                json!({"id":id,"score":place(id) as f64 / 65536.0})
            }).collect::<Vec<_>>()})
        };
        Ok(adapters::Reply {
            value,
            observed_model: m.model.clone(),
            observed_revision: m.model_revision.clone(),
            billed_tokens: None,
            cost: Cost::Observed { microusd: 0 },
        })
    }
}

/// The JEV selector is the one provider that is not an adapter: the production
/// composition gives it a real HTTP client. This one gives it none.
struct Offline(rerank::retrieval::RetrievalProvider);
struct Nowhere;
#[async_trait::async_trait]
impl jev::wire::Transport for Nowhere {
    async fn send(
        &self,
        _: Vec<u8>,
        _: &Material,
        _: tokio::time::Instant,
    ) -> registry::Result<Vec<u8>> {
        Err(registry::Error::Unavailable)
    }
    fn reaches_network(&self) -> bool {
        false
    }
}
#[async_trait::async_trait]
impl provider::Provider for Offline {
    fn jev_selector(&self) -> Option<jev::Selector> {
        Some(jev::Selector::fixture(
            self.0.rerank.providers.clone(),
            Arc::new(Nowhere),
        ))
    }
    fn scoped_reranker(&self) -> Option<&rerank::Rerank> {
        self.0.scoped_reranker()
    }
    fn scoped_embeddings(&self) -> Option<&Providers> {
        self.0.scoped_embeddings()
    }
    fn space(&self) -> ModelSpace {
        self.0.space()
    }
    fn cloud(&self) -> bool {
        self.0.cloud()
    }
    async fn embed(&self, q: &str) -> std::result::Result<provider::Embedding, ()> {
        self.0.embed(q).await
    }
    async fn rerank(
        &self,
        q: &str,
        d: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        self.0.rerank(q, d).await
    }
}
/// Why these lookups may not start. Checked before the first one: no client
/// that can leave the machine, and no selector switched on, which would also
/// time another path than the one described.
async fn refusal(pool: &crate::db::PgPool, provider: &dyn provider::Provider) -> Option<String> {
    if provider.jev_selector().is_some_and(|s| s.reaches_network()) {
        return Some("the JEV selector has a real endpoint".into());
    }
    let on: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_jev_config WHERE configuration->>'mode' IS DISTINCT FROM 'off'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    (on > 0).then(|| format!("the JEV selector is switched on for {on} projects of the copy"))
}
#[tokio::test]
async fn the_timing_refuses_a_real_endpoint_and_a_selector_that_is_on() {
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("lookuptiming").await;
    let f = empty_fixture_with_pool(pool).await;
    let scoped = || {
        let providers = Providers::new(
            f.pool.clone(),
            AuthoritySelection::OwnedFixture,
            Arc::new(Custody::fixture()),
            Default::default(),
        );
        rerank::retrieval::RetrievalProvider::scoped(rerank::Rerank::new(
            f.pool.clone(),
            AuthoritySelection::OwnedFixture,
            providers,
        ))
    };
    let real = refusal(&f.pool, &scoped()).await;
    assert_eq!(real.unwrap(), "the JEV selector has a real endpoint");
    let offline = Offline(scoped());
    for (mode, refused) in [("off", false), ("diagnostic", true), ("enabled", true)] {
        sqlx::query("INSERT INTO memory_jev_config(binding_id,configuration) VALUES($1,$2) ON CONFLICT(binding_id) DO UPDATE SET configuration=excluded.configuration")
            .bind(f.scope.binding_id).bind(json!({"mode":mode}))
            .execute(&f.pool).await.unwrap();
        assert_eq!(
            refusal(&f.pool, &offline).await.is_some(),
            refused,
            "{mode}"
        );
    }
}

/// Selected IDs by run, round, session and leg.
type Selections = std::collections::BTreeMap<(usize, u64, u64, usize), String>;
/// The same for the same selections, in whatever order the lookups ended.
fn digest(selections: &Selections) -> String {
    let mut all = Sha256::new();
    for (place, ids) in selections {
        all.update(format!("{place:?} {ids}\n"));
    }
    hex::encode(all.finalize())
}
#[test]
fn the_digest_covers_every_session_and_not_the_order_they_ended_in() {
    let mut picks: Vec<_> = (0..3)
        .map(|session| ((4, 0, session, 0), format!("[\"m{session}\"]")))
        .collect();
    let first = digest(&picks.iter().cloned().collect());
    picks.reverse();
    assert_eq!(digest(&picks.iter().cloned().collect()), first);
    picks[0].1 = "[]".into();
    assert_ne!(digest(&picks.into_iter().collect()), first);
}

async fn principal(pool: &crate::db::PgPool, binding: Uuid) -> (Scope, Fence) {
    let row = sqlx::query("SELECT s.*,g.actor_id,g.capabilities,g.sensitivities,g.read_only,g.actor_kind,g.revision AS grant_revision,b.revision AS binding_revision,b.repository_id,b.scope_type,b.upstream_project_id,a.id AS tenant_id,a.upstream_owner_id,v.installation_id,v.epoch,v.id AS authority_id FROM memory_item_store_state s JOIN memory_facade_bindings b ON b.id=s.binding_id JOIN memory_facade_accounts a ON a.id=b.account_id JOIN memory_facade_authorities v ON v.id=a.authority_id JOIN memory_facade_grants g ON g.binding_id=b.id WHERE b.id=$1 AND g.actor_kind='agent' AND g.revoked_at IS NULL AND NOT g.read_only AND g.expires_at>clock_timestamp() AND security_authority_current(g.security_generation) AND 'recall'=ANY(g.capabilities) ORDER BY cardinality(g.sensitivities) DESC,g.id LIMIT 1")
        .bind(binding).fetch_one(pool).await.unwrap();
    let scope = Scope {
        tenant_id: row.get("tenant_id"),
        actor_id: row.get("actor_id"),
        installation_id: row.get("installation_id"),
        authority_id: row.get("authority_id"),
        authority_epoch: row.get("epoch"),
        binding_id: binding,
        binding_revision: row.get("binding_revision"),
        repository_id: row.get("repository_id"),
        scope_type: row.get("scope_type"),
        upstream_owner_id: row.get("upstream_owner_id"),
        upstream_project_id: row.get("upstream_project_id"),
        actor_kind: ActorKind::Agent,
        grant_revision: row.get("grant_revision"),
        capabilities: row.get("capabilities"),
        sensitivities: row.get("sensitivities"),
        read_only: false,
    };
    let fence = Fence {
        policy_epochs: row.get("policy_epochs"),
        permission_revision: row.get("permission_revision"),
        deletion_watermark: row.get("deletion_watermark"),
        paused: row.get("paused"),
        mode: match row.get::<String, _>("mode").as_str() {
            "learn" => Mode::Learn,
            other => panic!("the copy's busiest project is not learning: {other}"),
        },
    };
    (scope, fence)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "EX-298 opt-in timing; needs a disposable restore in TRICKTIC_LOOKUP_COPY_URL"]
async fn mem298_lookup_overhead_on_a_restore() {
    let setting = |name: &str, default: u64| {
        std::env::var(name).map_or(default, |v| v.parse().expect("a whole number"))
    };
    let url = std::env::var("TRICKTIC_LOOKUP_COPY_URL").expect("the disposable restore");
    assert!(registry::tape::disposable(&url), "never a live database");
    let rounds = setting("TRICKTIC_LOOKUP_ROUNDS", 12);
    let pool = crate::db::connect_url(&url).await.unwrap();
    let project: Uuid = sqlx::query_scalar("SELECT r.binding_id FROM memory_retrieval_receipts r JOIN memory_facade_bindings b ON b.id=r.binding_id WHERE b.scope_type='project' AND r.learning_allowed GROUP BY r.binding_id ORDER BY count(*) DESC LIMIT 1")
        .fetch_one(&pool).await.unwrap();
    let global: Uuid = sqlx::query_scalar("SELECT g.id FROM memory_facade_bindings g JOIN memory_facade_bindings p ON p.account_id=g.account_id WHERE p.id=$1 AND g.scope_type='global_user' AND g.revoked_at IS NULL")
        .bind(project).fetch_one(&pool).await.unwrap();
    let legs = [
        principal(&pool, project).await,
        principal(&pool, global).await,
    ];
    // The copy's keys stay sealed. Synthetic ones take their place.
    let custody = Custody::fixture();
    let keys: Vec<(Uuid, String, Uuid, i64)> = sqlx::query_as("SELECT tenant_id,provider,id,revision FROM memory_provider_account_credentials WHERE NOT revoked")
        .fetch_all(&pool).await.unwrap();
    for (tenant, provider, id, revision) in keys {
        let sealed = custody
            .seal_account(tenant, &provider, id, revision, b"synthetic-key")
            .unwrap();
        sqlx::query("UPDATE memory_provider_account_credentials SET sealed=$2 WHERE id=$1")
            .bind(id)
            .bind(sealed)
            .execute(&pool)
            .await
            .unwrap();
    }
    let vectors: Vec<Vec<f64>> = sqlx::query_scalar("SELECT v.embedding FROM memory_retrieval_vectors v JOIN memory_item_versions m ON m.tenant_id=v.tenant_id AND m.id=v.item_id JOIN memory_retrieval_config c ON c.binding_id=m.binding_id AND c.model_space=v.model_space WHERE m.binding_id=$1 AND m.is_latest AND m.status='active' ORDER BY v.item_id LIMIT 200")
        .bind(project).fetch_all(&pool).await.unwrap();
    let vectors = Arc::new(vectors);
    let calls = [Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))];
    let invented = |real, delay, calls: &Arc<AtomicUsize>| -> Arc<dyn adapters::Adapter> {
        Arc::new(Invented {
            real,
            vectors: vectors.clone(),
            delay: Duration::from_millis(delay),
            calls: calls.clone(),
        })
    };
    let providers = Providers::new(
        pool.clone(),
        AuthoritySelection::Serving,
        Arc::new(custody),
        std::collections::BTreeMap::from([
            (
                embeddings::OPENROUTER_VOYAGE.to_owned(),
                invented(
                    Box::new(embeddings::ApiEmbedding::openrouter_voyage(None)),
                    setting("TRICKTIC_LOOKUP_EMBED_MS", 300),
                    &calls[0],
                ),
            ),
            (
                rerank::OPENROUTER_PROVIDER.to_owned(),
                invented(
                    Box::new(rerank::RerankAdapter::openrouter_voyage(None)),
                    setting("TRICKTIC_LOOKUP_RERANK_MS", 400),
                    &calls[1],
                ),
            ),
        ]),
    );
    let provider = Arc::new(Offline(rerank::retrieval::RetrievalProvider::scoped(
        rerank::Rerank::new(pool.clone(), AuthoritySelection::Serving, providers),
    )));
    if let Some(why) = refusal(&pool, provider.as_ref()).await {
        panic!("no lookup was started: {why}");
    }
    let retrieval = Arc::new(Retrieval {
        store: ItemStore::new(pool.clone(), AuthoritySelection::Serving),
        provider: Some(provider),
    });
    let mut choices = Selections::new();
    for (run, (name, hook, together, sessions)) in [
        ("warm_up", false, true, 1),
        ("asked", false, true, 1),
        ("task_start_in_turn", true, false, 1),
        ("task_start_together", true, true, 1),
        ("task_start_together_x3", true, true, 3),
    ]
    .into_iter()
    .enumerate()
    {
        let since: time::OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&pool)
            .await
            .unwrap();
        let before = [0, 1].map(|i| calls[i].load(Ordering::SeqCst));
        let (mut waits, mut errors, mut degraded) = (Vec::new(), 0, 0);
        let rounds = if name == "warm_up" { 3 } else { rounds };
        for round in 0..rounds {
            let mut set = tokio::task::JoinSet::new();
            for number in 0..sessions {
                let (retrieval, legs) = (retrieval.clone(), legs.clone());
                let text = format!("Fix the memory recall deploy test in release {name} {round} {number} and check the delivery");
                set.spawn(async move {
                    let session = Uuid::new_v4();
                    let ask = |leg: usize| {
                        let (scope, fence) = &legs[leg];
                        let q = Recall {
                            query: text.clone(),
                            session_id: Some(session),
                            automatic: hook,
                            query_source: hook.then(|| "task_start".into()),
                            ..Default::default()
                        };
                        retrieval.recall(scope, fence, q, hook)
                    };
                    let started = std::time::Instant::now();
                    let replies = if together {
                        let (a, b) = tokio::join!(ask(0), ask(1));
                        [a, b]
                    } else {
                        [ask(0).await, ask(1).await]
                    };
                    (number, started.elapsed().as_millis() as u64, replies)
                });
            }
            while let Some(done) = set.join_next().await {
                let (number, wait, replies) = done.unwrap();
                waits.push(wait);
                for (leg, reply) in replies.into_iter().enumerate() {
                    match reply {
                        Ok(r) => {
                            degraded += usize::from(r["degraded"] == true);
                            let ids = r["memory_item_ids"].to_string();
                            choices.insert((run, round, number, leg), ids);
                        }
                        Err(_) => errors += 1,
                    }
                }
            }
        }
        waits.sort_unstable();
        let stages: Vec<(String, i64, f64, f64)> = sqlx::query_as("SELECT k,count(*),percentile_cont(0.5) WITHIN GROUP(ORDER BY v),percentile_cont(0.9) WITHIN GROUP(ORDER BY v) FROM (SELECT k,v::float8 AS v FROM memory_recall_observations o,jsonb_each_text(o.timing->'stages_ms') e(k,v) WHERE o.created_at>=$1 UNION ALL SELECT '~'||k,(v->>0)::float8 FROM memory_recall_observations o,jsonb_each(o.timing->'detail'->'spans_ms_cancelled') e(k,v) WHERE o.created_at>=$1 UNION ALL SELECT '=total',(o.timing->>'total_ms')::float8 FROM memory_recall_observations o WHERE o.created_at>=$1) x GROUP BY k ORDER BY k")
            .bind(since).fetch_all(&pool).await.unwrap();
        println!(
            "{}",
            json!({"run":name,"lookups":waits.len(),"errors":errors,"degraded":degraded,
            "embedding_calls":calls[0].load(Ordering::SeqCst)-before[0],
            "rerank_calls":calls[1].load(Ordering::SeqCst)-before[1],
            "prompt_ms":{"p50":waits[waits.len()/2],"p90":waits[waits.len()*9/10]},
            "stages":stages.into_iter().map(|(k,_,a,b)| (k,json!([(a*10.0).round()/10.0,(b*10.0).round()/10.0]))).collect::<serde_json::Map<_,_>>()})
        );
    }
    println!("{}", json!({"selected_ids_digest":digest(&choices)}));
}
