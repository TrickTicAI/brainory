//! EX-310: a whole global task start with each ranking model. Every memory is
//! an owner rule, so the rules step, the lookup and the corrections channel all
//! see the same rows. The adapter answers from a table and sends nothing.
use super::owner_rules::{global_with_rules, space, start, Model as Embeddings};
use super::*;
use crate::memory::providers::{
    credentials::{Custody, Material},
    registry::{adapters, Providers},
    rerank,
};
use memory_protocol::memory::providers::{Capability, Cost, Model, Placement};
use std::collections::BTreeSet;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

const ENDPOINT: &str = "http://127.0.0.1:9/rerank";
const RULES: usize = 45;
const TASK: &str = "Fix the git worktree cleanup";

/// One request as the provider got it.
#[derive(Clone)]
struct Sent {
    /// The task as the owner rules are asked, else a lookup's question.
    rules: bool,
    model: String,
    ids: Vec<usize>,
}
#[derive(Default)]
struct Table {
    sent: Mutex<Vec<Sent>>,
    fails: AtomicBool,
}
fn number(id: &str) -> usize {
    id.strip_prefix("mem_rule_").unwrap().parse().unwrap()
}
/// The provider's own scores, by question and rule.
fn raw(rules: bool, n: usize) -> f64 {
    match (rules, n) {
        // Around the 0.30 rule floor. 40 is past the closest 36.
        (true, 3) => 0.34,
        (true, 5) => 0.31,
        (true, 40) => 0.99,
        // The corrections channel has the same floor on the lookup's scores,
        // and task memory needs 0.60. 20 is past the closest 16.
        (false, 1) => 0.65,
        (false, 2) => 0.31,
        (false, 4) => 0.30,
        (false, 20) => 0.99,
        _ => 0.1,
    }
}
#[async_trait::async_trait]
impl adapters::Adapter for Table {
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        let mut entries = rerank::RerankAdapter::openrouter_voyage(None).catalog();
        for entry in &mut entries {
            entry.endpoints[0].url = ENDPOINT.into();
            entry.endpoints[0].placement = Placement::SelfHosted;
        }
        entries
    }
    fn synthetic_probe(&self, _: &Model) -> Value {
        Value::Null
    }
    fn sends(&self, _: &Model, _: &Value) -> bool {
        true
    }
    async fn call(
        &self,
        _: &crate::memory::ports::Permit<'_>,
        m: &Model,
        _: Option<&Material>,
        input: &Value,
    ) -> std::result::Result<adapters::Reply, adapters::Failure> {
        let ids: Vec<&str> = input["documents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_str().unwrap())
            .collect();
        let rules = input["query"] == TASK;
        self.sent.lock().unwrap().push(Sent {
            rules,
            model: m.model.clone(),
            ids: ids.iter().map(|id| number(id)).collect(),
        });
        if self.fails.load(Ordering::SeqCst) {
            return Err(adapters::Failure::Unknown);
        }
        let scores: Vec<_> = ids
            .iter()
            .map(|id| json!({"id":id,"score":raw(rules, number(id))}))
            .collect();
        Ok(adapters::Reply {
            value: json!({"scores":scores}),
            observed_model: m.model.clone(),
            billed_tokens: None,
            observed_revision: m.model_revision.clone(),
            cost: Cost::Observed { microusd: 0 },
        })
    }
}

fn selection(model: &str, revision: &str) -> Model {
    Model {
        provider: rerank::OPENROUTER_PROVIDER.into(),
        model: model.into(),
        model_revision: revision.into(),
        catalog_revision: rerank::CATALOG.into(),
        parameters: Default::default(),
        capability: Capability::Rerank,
        placement: Placement::SelfHosted,
        endpoint: ENDPOINT.into(),
        region: rerank::REGION.into(),
        credential: None,
        space: None,
    }
}
fn full() -> Model {
    selection(rerank::OPENROUTER_MODEL, rerank::OPENROUTER_REVISION)
}
fn lite() -> Model {
    selection(
        rerank::OPENROUTER_LITE_MODEL,
        rerank::OPENROUTER_LITE_REVISION,
    )
}

/// 45 owner rules of one theme; the lower its number, the closer to the task.
/// The last one alone names two files a task may name.
async fn fixture(model: Model) -> (Fixture, Arc<Table>) {
    let titles: Vec<String> = (0..RULES)
        .map(|n| match n {
            44 => "Read git release_notes.md before worktree_cleanup.rs".into(),
            _ => format!("Keep git worktree habit {n}"),
        })
        .collect();
    let rules: Vec<_> = titles
        .iter()
        .map(|t| (t.as_str(), "Git and worktrees"))
        .collect();
    let embeddings = Arc::new(Embeddings {
        rerank_fails: AtomicBool::new(true),
    });
    let (mut g, records) = global_with_rules(embeddings.clone(), &rules).await;
    for (n, r) in records.iter().enumerate() {
        let away = n as f64 * 0.01;
        sqlx::query(
            "UPDATE memory_retrieval_vectors SET embedding=$3 WHERE tenant_id=$1 AND item_id=$2",
        )
        .bind(g.scope.tenant_id)
        .bind(&r.id)
        .bind(vec![away.cos(), away.sin(), 0.0, 0.0])
        .execute(&g.pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO memory_rule_settings(binding_id,enabled,max_bytes) VALUES($1,true,8000)",
    )
    .bind(g.scope.binding_id)
    .execute(&g.pool)
    .await
    .unwrap();
    let policy = json!({"cloud_allowed":false,"endpoints":[ENDPOINT],"regions":[rerank::REGION],
        "sensitivities":g.scope.sensitivities,"diagnostic_body_capture":false,
        "limits":{"requests_per_hour":1000,"concurrency":8,"spend_microusd_per_hour":1000,"max_attempts":1,"timeout_ms":10000}});
    for id in [g.scope.tenant_id, g.scope.binding_id] {
        sqlx::query(
            "INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) VALUES($1,$2,$3)",
        )
        .bind(g.scope.tenant_id)
        .bind(id)
        .bind(&policy)
        .execute(&g.pool)
        .await
        .unwrap();
    }
    sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active_revision,active,active_health,active_checked_at) VALUES($1,'memory.rerank',1,$2,'ready',clock_timestamp())")
        .bind(g.scope.binding_id).bind(json!({"state":"model","selection":model})).execute(&g.pool).await.unwrap();
    let table = Arc::new(Table::default());
    let providers = Providers::new(
        g.pool.clone(),
        AuthoritySelection::OwnedFixture,
        Arc::new(Custody::fixture()),
        [(
            rerank::OPENROUTER_PROVIDER.to_owned(),
            table.clone() as Arc<dyn adapters::Adapter>,
        )]
        .into(),
    );
    g.retrieval.provider = Some(Arc::new(rerank::retrieval::RetrievalProvider {
        rerank: rerank::Rerank::new(g.pool.clone(), AuthoritySelection::OwnedFixture, providers),
        embedding: Some(embeddings),
        space: space(),
    }));
    (g, table)
}
fn numbers(items: &Value) -> BTreeSet<usize> {
    items
        .as_array()
        .unwrap()
        .iter()
        .map(|i| number(i["id"].as_str().unwrap()))
        .collect()
}
fn sizes(sent: &[Sent], rules: bool) -> Vec<usize> {
    let mut sizes: Vec<_> = sent
        .iter()
        .filter(|s| s.rules == rules)
        .map(|s| s.ids.len())
        .collect();
    sizes.sort();
    sizes
}

#[tokio::test]
async fn a_task_start_with_the_cheaper_model_ranks_less_on_the_same_scale() {
    let (g, table) = fixture(lite()).await;
    let reply = g
        .retrieval
        .recall(&g.scope, &g.fence, start(TASK), true)
        .await
        .unwrap();
    let sent = table.sent.lock().unwrap().clone();
    assert!(sent.iter().all(|s| s.model == "voyageai/rerank-3-lite"));
    assert_eq!(sizes(&sent, true), [18, 18]);
    assert_eq!(sizes(&sent, false), [16]);
    let ranked: BTreeSet<_> = sent
        .iter()
        .filter(|s| s.rules)
        .flat_map(|s| s.ids.clone())
        .collect();
    assert_eq!(ranked, (0..36).collect(), "the closest rules");

    let brief = &reply["rules_brief"];
    assert_eq!(brief["candidates"], json!({"ranked":36,"cut":9}));
    assert_eq!(brief["rerank"]["scored"], 36);
    let mapping = |query| json!({"version":"rerank-3-lite.to.rerank-3.v1","query":query});
    assert_eq!(brief["rerank"]["score_mapping"], mapping("owner_rules"));
    let report = &reply["reranking"];
    assert_eq!(report["score_mapping"], mapping("task_start_lookup"));
    assert_eq!(report["candidate_limit"], 16);
    // Rule 3 passes the floor on the rule table. 0.31 is under it there (rule
    // 5) and over it on the lookup table, where the corrections channel reads
    // it (rule 2). Nothing outside a window has a score, so 20 and 40 stay out.
    assert_eq!(numbers(&brief["items"]), [1, 2, 3].into(), "{brief}");
    // Task memory: only 0.65, which is 0.624, passes the global 0.60.
    let items = reply["items"].as_array().unwrap();
    assert!(items
        .iter()
        .all(|i| i["id"] == "mem_rule_1" || i["memory_item_id"] == "mem_rule_1"));

    // The receipts keep what the provider said.
    let receipts: Vec<Value> = sqlx::query_scalar("SELECT response FROM memory_provider_usage WHERE binding_id=$1 AND surface='memory.rerank' AND state='succeeded'")
        .bind(g.scope.binding_id).fetch_all(&g.pool).await.unwrap();
    assert_eq!(receipts.len(), 3);
    let kept: Vec<f64> = receipts
        .iter()
        .flat_map(|r| r["scores"].as_array().unwrap())
        .map(|s| s["score"].as_f64().unwrap())
        .filter(|s| *s != 0.1)
        .collect();
    assert_eq!(kept.len(), 5);
    assert!([0.34, 0.31, 0.65, 0.30].iter().all(|s| kept.contains(s)));
}

#[tokio::test]
async fn rerank_3_keeps_its_numbers_and_its_raw_scale() {
    let (g, table) = fixture(full()).await;
    let reply = g
        .retrieval
        .recall(&g.scope, &g.fence, start(TASK), true)
        .await
        .unwrap();
    let sent = table.sent.lock().unwrap().clone();
    assert_eq!(sizes(&sent, true), [21, 24]);
    assert_eq!(sizes(&sent, false), [33]);
    let brief = &reply["rules_brief"];
    assert_eq!(brief["candidates"], json!({"ranked":45,"cut":0}));
    assert!(brief["rerank"].get("score_mapping").is_none());
    assert!(reply["reranking"].get("score_mapping").is_none());
    assert_eq!(reply["reranking"]["candidate_limit"], 33);
    assert_eq!(
        reply["reranking"]["threshold_source"],
        "release_reference_mem98_runtime_v1"
    );
    assert_eq!(
        numbers(&brief["items"]),
        [1, 2, 3, 4, 5, 20, 40].into(),
        "{brief}"
    );
}

#[tokio::test]
async fn an_asked_question_and_a_theme_keep_their_numbers_with_the_cheaper_model() {
    let (g, table) = fixture(lite()).await;
    let asked = Recall {
        query: "How do I clean a git worktree?".into(),
        ..query()
    };
    let reply = g
        .retrieval
        .recall(&g.scope, &g.fence, asked.clone(), false)
        .await
        .unwrap();
    assert_eq!(
        reply["reranking"]["score_mapping"],
        json!({"version":"rerank-3-lite.to.rerank-3.v1","query":"asked_recall"})
    );
    assert_eq!(sizes(&table.sent.lock().unwrap(), false), [24]);
    table.sent.lock().unwrap().clear();
    g.retrieval
        .recall(
            &g.scope,
            &g.fence,
            Recall {
                theme: Some("Git and worktrees".into()),
                ..asked
            },
            false,
        )
        .await
        .unwrap();
    assert_eq!(sizes(&table.sent.lock().unwrap(), false), [21, 24]);
}

#[tokio::test]
async fn an_outage_of_the_cheaper_model_still_searches_every_loaded_rule() {
    let (g, table) = fixture(lite()).await;
    table.fails.store(true, Ordering::SeqCst);
    let reply = g
        .retrieval
        .recall(
            &g.scope,
            &g.fence,
            start("Fix git worktree_cleanup.rs as release_notes.md says"),
            true,
        )
        .await
        .unwrap();
    let brief = &reply["rules_brief"];
    assert_eq!(brief["fallback"], "lexical", "{brief}");
    // Past the closest 36, and found by the names of its files.
    assert!(numbers(&brief["items"]).contains(&44), "{brief}");
}
