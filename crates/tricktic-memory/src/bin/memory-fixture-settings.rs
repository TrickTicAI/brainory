//! The settings site, its account API and the agent API on a disposable
//! database, with every provider call answered here instead of sent. It is the
//! service the settings browser journey drives (`scripts/dev/settings_journey.py`).
//!
//! It runs only inside the scratch database wrapper, invents its own account
//! and never contacts a provider: the installed Search, Ranking and OpenRouter
//! adapters keep their catalogs, prices and checks, and only their network
//! call is replaced. The OpenAI, Gemini, Grok and Anthropic adapters, the
//! Codex subscription and the Claude subscription run unchanged, against
//! stand-ins the runner starts on this computer: local vendor servers and
//! fake `codex` and `claude` executables
//! (`scripts/tests/fixtures/settings_fake_providers.py`).
//!
//! With `--showcase` it is the service the public screenshots are taken on
//! (`apps/settings/tests/showcase-journey.mjs`): two invented projects, model
//! lists without prices, a month of earlier daily scores, and stand-ins for
//! the entity extractor and the usefulness grader, so every page has data.
//!
//! With `--worker` it is also the job runner the integrated client journey
//! (`scripts/tests/integrated_client_journey.py`) qualifies installed agent
//! routes against: the worker's own schedule (`jobs::startup::run`) with the
//! learning, re-index and data-safety duties of a serving worker, over the
//! same locally answered providers, and continuous indexing on every tick.
//! With `--reference-root` it also binds the reference worker to the Git
//! checkouts there, one per seeded project, as a host's configuration would.
use anyhow::{anyhow, bail, Result};
use memory_protocol::{
    memory::providers::{generation::Mode, Capability, Cost, Model, Surface},
    Uuid,
};
use rand::RngCore;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::Write,
    net::SocketAddr,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tricktic_memory::{
    auth, db,
    memory::{
        jobs::{self, reindex},
        ports::Permit,
        providers::{
            catalog::{self, Kind, Listed, Price, Unlisted},
            credentials::{Custody, Material},
            embeddings, generation,
            registry::{
                adapters::{Adapter, CatalogEntry, Class, Failure, Reply, Report},
                defaults, Providers,
            },
            rerank,
        },
        quality::scorecard,
        reference,
        retrieval::models,
        runtime_authority::RuntimeAuthority,
        safety,
        service::{serving, settings, Authority},
        store::items::AuthoritySelection,
    },
};

const OWNER: &str = "settings-journey-owner";
const OWNER_CAPABILITIES: &[&str] = &[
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
    // EX-63: Storage & recovery and Your data, as a first-run owner has them.
    "memory.manage_recovery",
    "memory.export",
    "memory.erase",
];
/// A key the fake provider refuses, as a real one refuses a revoked key.
const REFUSED_KEY_PREFIX: &[u8] = b"bad";
/// A listed model whose every answer is in the wrong form.
const FAILING_MODEL: &str = "fixture/fails-its-test";
/// A model the account lists with no price.
const UNPRICED_MODEL: &str = "fixture/judge-large";
/// Set by `--showcase`: public pictures show no price or cost (owner rule).
static SHOWCASE: AtomicBool = AtomicBool::new(false);
fn showcase() -> bool {
    SHOWCASE.load(Ordering::Relaxed)
}

/// What the fake OpenRouter lists. The Judge model is listed without a
/// price, as a provider may list one: it is offered all the same (ADR 0005).
/// The last entry is on the public list but not offered to this account.
fn listed(account: bool) -> Vec<Listed> {
    let generation = |model: &str, name: &str, input, output| Listed {
        kind: Kind::Generation,
        model: model.into(),
        revision: "fixture-r1".into(),
        name: name.into(),
        structured_output: true,
        price: (model != UNPRICED_MODEL && !showcase()).then_some(Price {
            input_microusd_per_million_tokens: input,
            output_microusd_per_million_tokens: output,
        }),
    };
    let mut all = vec![
        Listed {
            kind: Kind::Embedding,
            model: embeddings::OPENROUTER_VOYAGE_MODEL.into(),
            revision: "fixture-r1".into(),
            name: "Voyage 4 Large".into(),
            structured_output: false,
            price: (!showcase()).then_some(Price {
                input_microusd_per_million_tokens: 120_000,
                output_microusd_per_million_tokens: 0,
            }),
        },
        generation(
            "fixture/writer-small",
            "Fixture Writer Small",
            150_000,
            600_000,
        ),
        generation(UNPRICED_MODEL, "Fixture Judge Large", 0, 0),
        generation(
            FAILING_MODEL,
            "Fixture model that fails its test",
            100_000,
            400_000,
        ),
    ];
    if !account {
        all.push(generation(
            "fixture/other-accounts-only",
            "Fixture model this account cannot use",
            100_000,
            400_000,
        ));
    }
    all
}

fn refused(key: &Material) -> bool {
    key.header()
        .map(|value| value.as_bytes().starts_with(REFUSED_KEY_PREFIX))
        .unwrap_or(true)
}

struct FakeLists;
#[async_trait::async_trait]
impl catalog::Source for FakeLists {
    fn credential(&self) -> &'static str {
        "openrouter"
    }
    async fn prices(&self) -> std::result::Result<Vec<Listed>, Unlisted> {
        Ok(listed(false))
    }
    async fn account(&self, key: &Material) -> std::result::Result<Vec<Listed>, Unlisted> {
        if refused(key) {
            return Err(Unlisted::Credentials);
        }
        Ok(listed(true))
    }
}

/// An installed adapter with its network call answered locally.
struct Offline(Arc<dyn Adapter>);
#[async_trait::async_trait]
impl Adapter for Offline {
    fn catalog(&self) -> Vec<CatalogEntry> {
        self.0.catalog()
    }
    fn generation_modes(&self, model: &Model) -> Vec<Mode> {
        let mut modes = self.0.generation_modes(model);
        if model.model == "fixture/writer-small" {
            modes.push(Mode::BoundedRecall);
            modes.push(Mode::TaskStartChoice);
        }
        modes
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
        (model.model == "fixture/writer-small" && input["mode"] == "bounded_recall")
            || self.0.sends(model, input)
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
    async fn check_key(&self, _: &Model, key: &Material) -> std::result::Result<(), Failure> {
        if refused(key) {
            Err(Failure::Credentials)
        } else {
            Ok(())
        }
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
        if key.is_none_or(refused) {
            return Err(Failure::Credentials);
        }
        if model.model == FAILING_MODEL {
            return Err(Failure::Reported(Report {
                class: Class::InvalidOutput,
                subtype: "unparseable",
                terminal_reason: None,
                api_error: None,
                api_status: None,
                check: Some("schema"),
                reset_at: None,
            }));
        }
        // Long enough for a page to show work in progress.
        tokio::time::sleep(Duration::from_millis(120)).await;
        let (value, microusd) = match model.capability {
            Capability::Embedding => (embedding(model, input), 40),
            Capability::Rerank => (ranking(input), 25),
            Capability::StructuredGeneration => (json!({"output": written(input)}), 1_800),
        };
        Ok(Reply {
            value,
            observed_model: model.model.clone(),
            billed_tokens: None,
            observed_revision: model.model_revision.clone(),
            cost: if showcase() {
                Cost::Unknown
            } else {
                Cost::Observed { microusd }
            },
        })
    }
}

/// One unit vector per text, different for different texts.
fn embedding(model: &Model, input: &Value) -> Value {
    let dimensions = input["dimensions"].as_u64().unwrap_or(1024) as usize;
    let vectors: Vec<Vec<f64>> = input["texts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|text| {
            let seed = text
                .as_str()
                .unwrap_or_default()
                .bytes()
                .fold(7usize, |sum, byte| {
                    sum.wrapping_mul(31).wrapping_add(byte.into())
                });
            let mut vector = vec![0.0; dimensions];
            vector[seed % dimensions.max(1)] = 1.0;
            vector
        })
        .collect();
    json!({"space": model.space, "vectors": vectors})
}

fn ranking(input: &Value) -> Value {
    let scores: Vec<Value> = input["documents"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(index, document)| json!({"id": document["id"], "score": 0.9 / (index + 1) as f64}))
        .collect();
    json!({"scores": scores})
}

/// The smallest valid answer of each Writer and Judge job: nothing learned,
/// nothing approved.
fn written(input: &Value) -> Value {
    let evidence = &input["evidence"];
    let each = |key: &str| evidence[key].as_array().cloned().unwrap_or_default();
    match input["mode"].as_str().unwrap_or_default() {
        "bounded_recall" => {
            // Scratch-only recorded mechanics, never a model efficacy claim.
            let records = each("records");
            if let Some(item) = records.iter().find(|r| {
                r["content"]
                    .as_str()
                    .is_some_and(|s| s.contains("37 simultaneous transfers"))
            }) {
                json!({"action":"finish","query":"","id":"","relation":"","ids":[item["id"]]})
            } else if evidence["task"]
                .as_str()
                .is_some_and(|s| s.contains("dock uploader"))
            {
                json!({"action":"search","query":"Cargo intake guardrail","id":"","relation":"","ids":[]})
            } else {
                json!({"action":"abstain","query":"","id":"","relation":"","ids":[]})
            }
        }
        "distill" | "reflection" => json!({"facts": []}),
        "entities" => json!({"items": each("items").iter()
            .map(|item| json!({"id": item["id"], "entities": [{"name": "Fixture memory", "kind": "concept", "aliases": []}, {"name": "Fixture procedure", "kind": "workflow", "aliases": []}]})).collect::<Vec<_>>()}),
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

/// The adapters a released service installs for OpenRouter, each offline.
fn adapters(book: &catalog::Book) -> Result<BTreeMap<String, Arc<dyn Adapter>>> {
    let shipped = models::shipped(Surface::Embedding, embeddings::OPENROUTER_VOYAGE)
        .ok_or_else(|| anyhow!("the release ships no calibrated Search model"))?;
    let mut search = embeddings::ApiEmbedding::openrouter_voyage(None);
    if let Some(listed_as) = shipped.listed_as {
        search = search.quoted(catalog::Quote::new(book.clone(), listed_as));
    }
    let search: Arc<dyn Adapter> = Arc::new(search);
    let ranking: Arc<dyn Adapter> = Arc::new(rerank::RerankAdapter::openrouter_voyage(None));
    let writing: Arc<dyn Adapter> = Arc::new(generation::OpenRouterLive::new(book.clone()));
    Ok([
        (embeddings::OPENROUTER_VOYAGE, search),
        (rerank::OPENROUTER_PROVIDER, ranking),
        (generation::LIVE_PROVIDER, writing),
    ]
    .into_iter()
    .map(|(provider, adapter)| {
        (
            provider.to_owned(),
            Arc::new(Offline(adapter)) as Arc<dyn Adapter>,
        )
    })
    .collect())
}

struct Seeded {
    account: Uuid,
    host_token: String,
    /// EX-38: an ADE service credential on the owner's grant, as the ADE's
    /// server holds one. The embedded journey buys sign-in tickets with it.
    ade_token: String,
}

/// Where each stand-in vendor server answers. The adapters and model lists
/// are the ones every service installs; no model and no price is given here.
fn vendors(base: &str) -> Vec<(generation::Vendor, String)> {
    [
        (generation::Vendor::OpenAi, "/openai/v1/responses"),
        (generation::Vendor::Gemini, "/gemini/v1beta/models"),
        (generation::Vendor::Grok, "/grok/v1/chat/completions"),
        (generation::Vendor::Anthropic, "/anthropic/v1/messages"),
    ]
    .into_iter()
    .map(|(vendor, path)| (vendor, format!("{base}{path}")))
    .collect()
}

/// One account as a fresh install holds it: global memory and two projects,
/// each enabled and with the owner's grant, and a host credential for agent
/// sessions. No spend policy is seeded: the owner's first model test in the
/// site creates it (ADR 0002). Background model access starts closed; the
/// journey opens it from the site.
async fn seed(pool: &sqlx::PgPool, projects: [&str; 2]) -> Result<Seeded> {
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(display_name) VALUES('settings journey owner') RETURNING id",
    )
    .fetch_one(pool)
    .await?;
    let (authority, account) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)")
        .bind(authority).bind(Uuid::new_v4()).execute(pool).await?;
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,$4)")
        .bind(account).bind(user).bind(authority).bind(OWNER).execute(pool).await?;
    let capabilities: Vec<String> = OWNER_CAPABILITIES.iter().map(|c| (*c).into()).collect();
    // One owner actor for the account, as provisioning derives it.
    let owner_actor = Uuid::new_v4();
    let mut owner_grant = None;
    for (kind, name, repository) in [
        ("global_user", OWNER, None),
        ("project", projects[0], Some(Uuid::new_v4())),
        ("project", projects[1], Some(Uuid::new_v4())),
    ] {
        let binding = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,$4,$5)")
            .bind(binding).bind(account).bind(repository).bind(kind).bind(name).execute(pool).await?;
        sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode,paused) VALUES($1,false,ARRAY[1,1,1],1,false,'off',true)")
            .bind(binding).execute(pool).await?;
        let grant = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$1,$4,ARRAY['normal','internal','sensitive'],false,now()+interval '1 day')")
            .bind(grant).bind(binding).bind(owner_actor).bind(&capabilities).execute(pool).await?;
        owner_grant.get_or_insert(grant);
        serving::enable(pool, binding, false).await?;
    }
    let host_token = format!("memhost_{}", Uuid::new_v4().simple());
    sqlx::query("INSERT INTO memory_host_credentials(id,account_id,token_hash,expires_at) VALUES($1,$2,$3,clock_timestamp()+interval '1 day')")
        .bind(Uuid::new_v4()).bind(account).bind(auth::hash_secret(&host_token)).execute(pool).await?;
    let ade_token = format!("memade_{}", Uuid::new_v4().simple());
    sqlx::query("INSERT INTO memory_service_credentials(id,grant_id,token_hash,expires_at) VALUES($1,$2,$3,clock_timestamp()+interval '1 day')")
        .bind(Uuid::new_v4())
        .bind(owner_grant.ok_or_else(|| anyhow!("fixture owner grant missing"))?)
        .bind(auth::hash_secret(&ade_token))
        .execute(pool)
        .await?;
    Ok(Seeded {
        account,
        host_token,
        ade_token,
    })
}

/// The invented projects the public screenshots show.
const SHOWCASE_PROJECTS: [&str; 2] = ["checkout-service", "mobile-app"];
/// What the stand-in entity extractor finds, by name, in a memory's text.
const SHOWCASE_ENTITIES: &[(&str, &str)] = &[
    ("Payment gateway", "service"),
    ("Fraud check", "feature"),
    ("Deploy pipeline", "workflow"),
    ("Database migrations", "task"),
    ("PostgreSQL", "service"),
    ("Integration tests", "task"),
    ("Staging database", "resource"),
    ("Order service", "service"),
    ("Feature flags", "feature"),
    ("Checkout flow", "feature"),
    ("CI", "workflow"),
    ("Webhooks", "feature"),
    ("Redis", "service"),
    ("Cart cache", "resource"),
    ("Release builds", "workflow"),
    ("API client", "resource"),
    ("OpenAPI spec", "file"),
    ("Offline mode", "feature"),
    ("Order queue", "resource"),
    ("Screenshot tests", "task"),
    ("Accessibility", "concept"),
    ("Linter", "resource"),
    ("Pull requests", "workflow"),
    ("Production", "resource"),
];

/// Whether `text` names `name` as a whole word ("CI", not "decide").
fn mentions(text: &str, name: &str) -> bool {
    text.match_indices(name).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + name.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

/// The graph's normalized key: lower case, runs of other characters as one dash.
fn normalized(name: &str) -> String {
    let mut key = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            key.push(c.to_ascii_lowercase());
        } else if !key.ends_with('-') {
            key.push('-');
        }
    }
    key.trim_matches('-').into()
}

/// The reference checkout configuration a host writes, for the projects
/// under `root` (see [`reference::checkouts`]).
async fn reference_checkouts(
    pool: &sqlx::PgPool,
    account: Uuid,
    root: &std::path::Path,
) -> Result<Arc<reference::checkouts::Checkouts>> {
    let root = root
        .canonicalize()
        .map_err(|_| anyhow!("reference root unavailable"))?;
    let projects: Vec<(Uuid, String)> = sqlx::query_as("SELECT id,upstream_project_id FROM memory_facade_bindings WHERE account_id=$1 AND scope_type='project' ORDER BY upstream_project_id")
        .bind(account).fetch_all(pool).await?;
    let checkouts: Vec<Value> = projects
        .into_iter()
        .filter(|(_, name)| root.join(name).join(".git").is_dir())
        .map(|(binding, name)| json!({"binding_id": binding, "root": root.join(&name), "repository": name}))
        .collect();
    let file = json!({"contract": reference::checkouts::CONTRACT, "allowed_root": root, "checkouts": checkouts});
    reference::checkouts::Checkouts::parse(&serde_json::to_vec(&file)?)
        .map(Arc::new)
        .map_err(|_| anyhow!("reference checkout configuration rejected"))
}

/// A month of earlier daily scores for every binding, slowly improving, so
/// the Quality page has trends; bindings old enough for weekly counts; and
/// the daily care checks' results, which this fixture's worker does not run
/// (four of five pass: today's growth has no archive evidence). Today's
/// score is still computed live from the journey's own activity.
async fn showcase_history(pool: &sqlx::PgPool, account: Uuid) -> Result<()> {
    sqlx::query("UPDATE memory_facade_bindings SET registered_at=clock_timestamp()-interval '45 days' WHERE account_id=$1")
        .bind(account).execute(pool).await?;
    sqlx::query("INSERT INTO memory_scorecards(binding_id,day,definitions_version,source,scores) \
        SELECT b.id,(now() AT TIME ZONE 'UTC')::date-d,$2,'computed',jsonb_build_object('triggering',t,'results',r,'improvement',8.0,'overall',round((0.3*t+0.45*r+0.25*8.0)::numeric,2)) \
        FROM memory_facade_bindings b CROSS JOIN generate_series(1,30) d \
        CROSS JOIN LATERAL (SELECT round((8.2+(30-d)*0.03)::numeric,2)::float8 AS t,round((6.9+(30-d)*0.045)::numeric,2)::float8 AS r) s \
        WHERE b.account_id=$1")
        .bind(account).bind(scorecard::DEFINITIONS_VERSION).execute(pool).await?;
    sqlx::query("INSERT INTO memory_quality_runs(id,binding_id,kind,day,state,report) \
        SELECT gen_random_uuid(),b.id,r.kind,(now() AT TIME ZONE 'UTC')::date-r.ago,'completed',r.report \
        FROM memory_facade_bindings b CROSS JOIN (VALUES \
          ('thresholds',0,'{\"source\":\"f1_sweep\",\"reason\":\"F1 recommendation computed.\"}'::jsonb), \
          ('promotion_audit',0,'{\"sample_size\":12,\"precision\":0.92,\"precision_threshold\":0.9}'), \
          ('live_v1',0,'{\"p_at_1\":0.81}'),('live_v1',7,'{\"p_at_1\":0.78}'),('pulse',0,'{}')) r(kind,ago,report) \
        WHERE b.account_id=$1")
        .bind(account).execute(pool).await?;
    Ok(())
}

/// Stand-ins for work this fixture does not run: the entity extractor links
/// each new memory to the names it mentions, the capture hook registers each
/// agent session, and the usefulness grader grades each memory a session
/// recalled (mostly helped). Each writes the rows that work would.
async fn stand_in_learning(pool: &sqlx::PgPool, account: Uuid) -> Result<()> {
    let items: Vec<(Uuid, String, i64, Uuid, String, String, Uuid)> = sqlx::query_as(
        "SELECT v.binding_id,v.id,v.revision,v.lineage_id,v.sensitivity,coalesce(v.payload->>'title','')||' '||coalesce(v.payload->>'content',''),s.incarnation_id \
         FROM memory_item_versions v JOIN memory_facade_bindings b ON b.id=v.binding_id \
         JOIN LATERAL (SELECT incarnation_id FROM memory_item_sources s WHERE s.tenant_id=v.tenant_id AND s.item_id=v.id AND s.payload IS NOT NULL ORDER BY s.id LIMIT 1) s ON true \
         WHERE b.account_id=$1 AND v.is_latest AND v.status='active' \
         AND NOT EXISTS(SELECT 1 FROM memory_graph_evidence e WHERE e.binding_id=v.binding_id AND e.family='items' AND e.source_id=v.id)",
    )
    .bind(account)
    .fetch_all(pool)
    .await?;
    for (binding, id, revision, lineage, sensitivity, text, incarnation) in items {
        let text = text.to_lowercase();
        let mut tx = pool.begin().await?;
        let evidence: Uuid = sqlx::query_scalar("INSERT INTO memory_graph_evidence(id,binding_id,tenant_id,family,source_id,revision,lineage,incarnation,sensitivity,applicability_key,lineages,incarnations) VALUES($1,$2,$3,'items',$4,$5,$6,$7,$8,$2,ARRAY[$6]::uuid[],ARRAY[$7]::uuid[]) RETURNING id")
            .bind(Uuid::new_v4()).bind(binding).bind(account).bind(&id).bind(revision).bind(lineage).bind(incarnation).bind(&sensitivity)
            .fetch_one(&mut *tx).await?;
        let mut entities = vec![];
        for (name, kind) in SHOWCASE_ENTITIES {
            if !mentions(&text, &name.to_lowercase()) {
                continue;
            }
            let entity: Uuid = sqlx::query_scalar("INSERT INTO memory_graph_entities(id,binding_id,applicability_key,kind,canonical_name,normalized_name) VALUES($1,$2,$2,$3,$4,$5) ON CONFLICT(binding_id,applicability_key,kind,normalized_name) WHERE merged_into IS NULL DO UPDATE SET updated_at=memory_graph_entities.updated_at RETURNING id")
                .bind(Uuid::new_v4()).bind(binding).bind(kind).bind(name).bind(normalized(name))
                .fetch_one(&mut *tx).await?;
            sqlx::query("INSERT INTO memory_graph_memberships(entity_id,evidence_id,names) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
                .bind(entity).bind(evidence).bind(json!([name])).execute(&mut *tx).await?;
            entities.push(entity);
        }
        for (i, left) in entities.iter().enumerate() {
            for right in &entities[i + 1..] {
                sqlx::query("INSERT INTO memory_graph_relations(id,source_entity_id,target_entity_id,evidence_id,relation_kind,confidence,valid_from,provenance) VALUES($1,$2,$3,$4,'relates_to','inferred',now(),$5) ON CONFLICT DO NOTHING")
                    .bind(Uuid::new_v4()).bind(left).bind(right).bind(evidence)
                    .bind(json!({"association":"co_mentioned","trust_tier":"derived_untrusted"}))
                    .execute(&mut *tx).await?;
            }
        }
        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1")
            .bind(binding).execute(&mut *tx).await?;
        tx.commit().await?;
    }
    // The capture hook registers each agent session that recalled memory.
    sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage) \
        SELECT gen_random_uuid(),r.binding_id,r.actor_id,r.session_id,gen_random_uuid(),gen_random_uuid(),coalesce(b.repository_id,gen_random_uuid()),'{}','claude',gen_random_uuid(),gen_random_uuid() \
        FROM (SELECT DISTINCT binding_id,actor_id,session_id FROM memory_retrieval_receipts WHERE session_id IS NOT NULL AND purpose='recall') r \
        JOIN memory_facade_bindings b ON b.id=r.binding_id \
        WHERE b.account_id=$1 AND NOT EXISTS(SELECT 1 FROM memory_capture_sources s WHERE s.actor_id=r.actor_id AND s.session_id=r.session_id)")
        .bind(account).execute(pool).await?;
    // Eight in ten recalled memories helped, one was mixed, one did not help.
    sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id,reason) \
        SELECT gen_random_uuid(),r.binding_id,b.account_id,r.id,x->>'id',(x->>'revision')::bigint,'judged.v1',g.signal,g.score,r.actor_id,g.reason \
        FROM memory_retrieval_receipts r JOIN memory_facade_bindings b ON b.id=r.binding_id CROSS JOIN LATERAL jsonb_array_elements(r.selection) x \
        JOIN memory_item_versions v ON v.tenant_id=b.account_id AND v.id=x->>'id' AND v.revision=(x->>'revision')::bigint \
        CROSS JOIN LATERAL (SELECT CASE WHEN h<8 THEN 'positive' WHEN h=8 THEN 'mixed' ELSE 'negative' END AS signal, \
          CASE WHEN h<8 THEN 0.8 WHEN h=8 THEN 0.2 ELSE -0.6 END AS score, \
          CASE WHEN h<8 THEN 'applied: the session followed it' WHEN h=8 THEN 'partial: partly applied' ELSE 'unrelated_outcome: not used' END AS reason \
          FROM (SELECT abs(hashtext(r.id::text||(x->>'id')))%10 AS h) n) g \
        WHERE b.account_id=$1 AND r.purpose='recall' AND r.session_id IS NOT NULL AND coalesce((x->>'candidate')::boolean,false)=false \
        ON CONFLICT DO NOTHING")
        .bind(account).execute(pool).await?;
    Ok(())
}

fn private_file(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.write_all(bytes)?;
    Ok(())
}

struct Options {
    site: SocketAddr,
    api: SocketAddr,
    state: PathBuf,
    tick: Duration,
    /// Where the stand-in vendor servers listen, on this computer.
    vendors: Option<String>,
    /// The stand-in `codex` and `claude` executables and their private
    /// scratch directory.
    codex: Option<PathBuf>,
    claude: Option<PathBuf>,
    scratch: Option<PathBuf>,
    /// How long a Codex sign-in waits for its approval.
    login_window: Duration,
    /// EX-38: the stand-in ADE page allowed to frame the site.
    embed_origin: Option<String>,
    /// EX-39: start as a new install does. Nothing is seeded: the database
    /// gets what `memory-service first-run` gives it, and nothing more.
    fresh: bool,
    /// EX-39: where an owner-installed certificate is kept; it is served on
    /// this computer only.
    tls_directory: Option<PathBuf>,
    /// EX-61: the public screenshots' service (see the module notes).
    showcase: bool,
    /// EX-95: run the serving worker's schedule (see the module notes).
    worker: bool,
    /// EX-95: with `--worker`, the private folder holding one Git checkout
    /// per seeded project, named as the project, that references index.
    reference_root: Option<PathBuf>,
}

fn options() -> Result<Options> {
    let usage = || {
        anyhow!("usage: memory-fixture-settings --site ADDRESS --api ADDRESS --state NEW_PRIVATE_FILE [--tick-ms N] [--worker [--reference-root PRIVATE_DIRECTORY]] [--embed-origin LOOPBACK_ORIGIN] [--fresh | --showcase] [--tls-dir PRIVATE_DIRECTORY] [--vendors LOOPBACK_URL] [--codex FILE --claude FILE --scratch PRIVATE_DIRECTORY [--login-window-ms N]]")
    };
    let (mut site, mut api, mut state, mut tick) = (None, None, None, 1_000u64);
    let (mut vendors, mut codex, mut claude, mut scratch, mut window) =
        (None, None, None, None, 900_000u64);
    let mut embed_origin = None;
    let (mut fresh, mut showcase, mut tls_directory) = (false, false, None);
    let (mut worker, mut reference_root) = (false, None);
    let mut args = std::env::args().skip(1);
    while let Some(name) = args.next() {
        if name == "--fresh" || name == "--showcase" || name == "--worker" {
            fresh |= name == "--fresh";
            showcase |= name == "--showcase";
            worker |= name == "--worker";
            continue;
        }
        let value = args.next().ok_or_else(usage)?;
        match name.as_str() {
            "--site" => site = Some(value.parse().map_err(|_| usage())?),
            "--api" => api = Some(value.parse().map_err(|_| usage())?),
            "--state" => state = Some(PathBuf::from(value)),
            "--tick-ms" => tick = value.parse().map_err(|_| usage())?,
            "--vendors" => vendors = Some(value),
            "--codex" => codex = Some(PathBuf::from(value)),
            "--claude" => claude = Some(PathBuf::from(value)),
            "--scratch" => scratch = Some(PathBuf::from(value)),
            "--login-window-ms" => window = value.parse().map_err(|_| usage())?,
            "--embed-origin" => embed_origin = Some(value),
            "--tls-dir" => tls_directory = Some(PathBuf::from(value)),
            "--reference-root" => reference_root = Some(PathBuf::from(value)),
            _ => return Err(usage()),
        }
    }
    let options = Options {
        site: site.ok_or_else(usage)?,
        api: api.ok_or_else(usage)?,
        state: state.ok_or_else(usage)?,
        tick: Duration::from_millis(tick.clamp(100, 60_000)),
        vendors,
        codex,
        claude,
        login_window: Duration::from_millis(window.clamp(1_000, 900_000)),
        scratch,
        embed_origin,
        fresh,
        tls_directory,
        showcase,
        worker,
        reference_root,
    };
    if options.fresh && options.showcase
        || options.worker && (options.fresh || options.showcase)
        || options.reference_root.is_some() && !options.worker
    {
        return Err(usage());
    }
    if (options.codex.is_some() || options.claude.is_some()) && options.scratch.is_none() {
        return Err(usage());
    }
    if options.embed_origin.as_deref().is_some_and(|origin| {
        !origin.starts_with("http://127.0.0.1:") && !origin.starts_with("http://localhost:")
    }) {
        bail!("the settings fixture is framed from this computer only");
    }
    if !options.site.ip().is_loopback() || !options.api.ip().is_loopback() {
        bail!("the settings fixture listens on this computer only");
    }
    Ok(options)
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<()> {
    let container = std::env::var("TRICKTIC_TEST_CONTAINER").unwrap_or_default();
    if !regex::Regex::new(r"^tricktic-mem-test-[0-9a-f]{16}$")?.is_match(&container) {
        bail!("disposable wrapper identity required");
    }
    let url = std::env::var("TRICKTIC_MEMORY_DATABASE_URL")
        .map_err(|_| anyhow!("fixture configuration missing"))?;
    let parsed = reqwest::Url::parse(&url).map_err(|_| anyhow!("invalid fixture configuration"))?;
    if parsed.host_str() != Some("127.0.0.1") || parsed.path() != "/memory_test" {
        bail!("disposable scratch database required");
    }
    let options = options()?;
    SHOWCASE.store(options.showcase, Ordering::Relaxed);
    let pool = db::connect_url(&url).await?;
    db::run_migrations(&pool).await?;
    let untouched: bool =
        sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM memory_facade_accounts)")
            .fetch_one(&pool)
            .await?;
    if !untouched {
        bail!("the settings fixture needs an empty scratch database");
    }

    let home = options
        .state
        .parent()
        .ok_or_else(|| anyhow!("state file needs a directory"))?;
    let key_path = home.join(format!("fixture-custody-{}", Uuid::new_v4().simple()));
    let mut key = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut key);
    private_file(&key_path, &key)?;
    let custody = Custody::load(&key_path).map_err(|_| anyhow!("fixture custody key rejected"));
    let _ = std::fs::remove_file(&key_path);
    let custody = Arc::new(custody?);

    // The same composition as a serving process: real bindings an operator
    // enabled, the release's Search and Ranking rule, the live list for
    // Writer and Judge, the four vendors every service installs and the
    // subscriptions a host profile names, each with its own account model
    // list.
    let context = RuntimeAuthority::serving(pool.clone());
    let mut lists: BTreeMap<String, Arc<dyn catalog::Source>> = BTreeMap::from([(
        catalog::openrouter::SOURCE.to_owned(),
        Arc::new(FakeLists) as Arc<dyn catalog::Source>,
    )]);
    let mut others: BTreeMap<String, Arc<dyn Adapter>> = BTreeMap::new();
    let vendors = options.vendors.as_deref().map(vendors).unwrap_or_default();
    for (vendor, address) in &vendors {
        let list = generation::VendorGeneration::local_models(*vendor, address)
            .map_err(|_| anyhow!("the stand-in vendor address was rejected"))?;
        lists.insert(vendor.account().into(), Arc::new(list));
    }
    let codex = match (&options.codex, &options.scratch) {
        (Some(executable), Some(scratch)) => Some(
            generation::CodexSubscription::new(
                executable.clone(),
                scratch.clone(),
                pool.clone(),
                custody.clone(),
            )
            .map_err(|_| anyhow!("the stand-in Codex executable was rejected"))?
            .with_login_window(options.login_window),
        ),
        _ => None,
    };
    if let Some(codex) = &codex {
        lists.insert(generation::CODEX_SOURCE.into(), Arc::new(codex.clone()));
    }
    let mut claude_login = None;
    if let (Some(executable), Some(scratch)) = (&options.claude, &options.scratch) {
        let claude = generation::ClaudeSubscription::new(executable.clone(), scratch.clone())
            .map_err(|_| anyhow!("the stand-in Claude executable was rejected"))?;
        others.insert(generation::SUBSCRIPTION_PROVIDER.into(), Arc::new(claude));
        claude_login = Some(
            generation::ClaudeLogin::new(executable.clone(), scratch.clone())
                .map_err(|_| anyhow!("the stand-in Claude executable was rejected"))?
                .with_login_window(options.login_window),
        );
    }
    let site_listener = tokio::net::TcpListener::bind(options.site).await?;
    let api_listener = tokio::net::TcpListener::bind(options.api).await?;
    let site_address = site_listener.local_addr()?;
    let api_address = api_listener.local_addr()?;
    let (account, setup_code, host_token, ade_token) = if options.fresh {
        // EX-39: exactly what an installer runs on an empty database.
        let done = settings::first_run(&pool, &format!("http://{api_address}")).await?;
        let code = done.setup.map(|setup| setup.code);
        (done.account_id, code, None, None)
    } else {
        let projects = if options.showcase {
            SHOWCASE_PROJECTS
        } else {
            ["journey-alpha", "journey-beta"]
        };
        let seeded = seed(&pool, projects).await?;
        if options.showcase {
            showcase_history(&pool, seeded.account).await?;
        }
        // An install that agents set up, as before the first-run guide
        // existed: the site opens on its ordinary pages.
        sqlx::query("INSERT INTO memory_first_run(account_id) VALUES($1)")
            .bind(seeded.account)
            .execute(&pool)
            .await?;
        let setup = settings::issue_setup_code(&pool, Some(seeded.account), false).await?;
        (
            seeded.account,
            Some(setup.code),
            Some(seeded.host_token),
            Some(seeded.ade_token),
        )
    };
    let book = catalog::Book::new(lists);
    let codex = codex.map(|c| c.with_catalog(book.clone()));
    if let Some(codex) = &codex {
        others.insert(generation::CODEX_PROVIDER.into(), Arc::new(codex.clone()));
    }
    for (vendor, address) in &vendors {
        let adapter = generation::VendorGeneration::new(*vendor, book.clone())
            .local(address)
            .map_err(|_| anyhow!("the stand-in vendor address was rejected"))?;
        others.insert(vendor.provider().into(), Arc::new(adapter));
    }
    let mut installed = adapters(&book)?;
    installed.extend(others);
    let mut providers = Providers::with_context(context.clone(), custody.clone(), installed)
        .with_catalog(book)
        .with_shipped_search();
    if let Some(codex) = codex {
        providers = providers.with_codex(codex);
    }
    if let Some(login) = claude_login {
        providers = providers.with_claude_login(login);
    }
    // EX-63: a private backup folder beside the state file, never the
    // owner's own; no database is configured, so nothing is dumped here.
    let backups = home.join(format!("fixture-backups-{}", Uuid::new_v4().simple()));
    let mut authority = Authority::with_context(context.clone())
        .with_providers(providers.clone())
        .ok_or_else(|| anyhow!("fixture composition rejected"))?
        .with_safety(safety::Settings::local(backups, Some(custody.clone())));
    // With `--reference-root`, the checkouts a host would configure (EX-67):
    // each seeded project whose folder there is a Git checkout.
    let checkouts = match &options.reference_root {
        Some(root) => Some(reference_checkouts(&pool, account, root).await?),
        None => None,
    };
    if let Some(checkouts) = checkouts.clone() {
        authority = authority
            .with_references(checkouts)
            .map_err(|_| anyhow!("fixture reference worker unavailable"))?;
    }
    let indexer = reindex::Reindex::with_context(context.clone(), providers.clone())
        .map_err(|_| anyhow!("fixture re-index unavailable"))?;
    let mut background = tokio::task::JoinSet::new();
    if options.worker {
        // A serving worker's composition and schedule, with these providers:
        // learning, re-index and data-safety work, one runner for every job.
        let (mut registry, providers) =
            jobs::startup::learning_registry_with_context(context.clone(), providers)
                .map_err(|_| anyhow!("fixture worker registration failed"))?;
        reindex::register_with(
            &mut registry,
            reindex::Reindex::with_context(context.clone(), providers.clone())
                .map_err(|_| anyhow!("fixture re-index unavailable"))?,
        )
        .map_err(|_| anyhow!("fixture worker registration failed"))?;
        if let Some(checkouts) = checkouts {
            reference::checkouts::register(&mut registry, checkouts)
                .map_err(|_| anyhow!("fixture worker registration failed"))?;
        }
        let backups = home.join(format!("fixture-worker-{}", Uuid::new_v4().simple()));
        let worker = jobs::Worker::with_context(context.clone(), registry)
            .map_err(|_| anyhow!("fixture worker unavailable"))?
            .with_safety(safety::Settings::local(backups, Some(custody.clone())));
        background.spawn(async move {
            if let Err(error) = jobs::startup::run(worker).await {
                eprintln!("fixture worker stopped: {error}");
            }
        });
    } else {
        let mut registry = jobs::registry::Registry::default();
        reindex::register_with(&mut registry, indexer.clone())
            .map_err(|_| anyhow!("fixture worker registration failed"))?;
        let worker = jobs::Worker::new(pool.clone(), AuthoritySelection::Serving, registry);
        // The worker's own duties, on a schedule short enough for a browser test:
        // run queued jobs, bring projects to the account's models, advance a re-index.
        for _ in 0..2 {
            let worker = worker.clone();
            background.spawn(async move {
                loop {
                    if !matches!(worker.run_one().await, Ok(true)) {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            });
        }
    }
    if options.showcase {
        let (pool, account) = (pool.clone(), account);
        background.spawn(async move {
            loop {
                if let Err(error) = stand_in_learning(&pool, account).await {
                    eprintln!("showcase stand-in learning failed: {error:#}");
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        });
    }
    let (tick, continuous) = (options.tick, options.worker);
    background.spawn(async move {
        loop {
            let _ = defaults::reconcile(&context).await;
            // The worker's re-index tick, sooner than its own 30 seconds.
            if continuous {
                let _ = indexer.advance_continuous().await;
            }
            let _ = indexer.advance_accounts().await;
            tokio::time::sleep(tick).await;
        }
    });

    let mut config = settings::SettingsConfig::new(Some(&site_address.to_string()), None)?
        .with_embed_origins(options.embed_origin.as_deref())?
        .with_agent_listen(api_address);
    if let Some(directory) = options.tls_directory.clone() {
        config = config.with_certificate_home(std::net::Ipv4Addr::LOCALHOST.into(), directory);
    }
    let state = json!({
        "site": format!("http://{site_address}/"),
        "api": format!("http://{api_address}"),
        "account": account,
        "setup_code": setup_code,
        "host_token": host_token,
        "ade_token": ade_token,
        "embed_origin": options.embed_origin,
    });
    let site_settings = authority.settings(config);
    let fixture_pool = pool.clone();
    let fixture_token = host_token.clone();
    let site_router = site_settings.clone().router().route("/_fixture/background-pause", axum::routing::post(move |headers: axum::http::HeaderMap, axum::Json(paused): axum::Json<bool>| {
        let pool=fixture_pool.clone();
        let token=fixture_token.clone();
        async move {
            if token.as_deref().is_none_or(|expected| headers.get("x-fixture-token").and_then(|v|v.to_str().ok()) != Some(expected)) {
                return axum::http::StatusCode::FORBIDDEN;
            }
            let result = if paused {
                sqlx::query("INSERT INTO memory_background_accounts(tenant_id,provider,credential_revision,paused_until,reset_known,failures) SELECT tenant_id,provider,revision,clock_timestamp()+interval '2 hours',true,1 FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider='openrouter' AND NOT revoked ON CONFLICT(tenant_id,provider,credential_revision) DO UPDATE SET paused_until=excluded.paused_until,reset_known=true")
                    .bind(account).execute(&pool).await
            } else {
                sqlx::query("DELETE FROM memory_background_accounts WHERE tenant_id=$1").bind(account).execute(&pool).await
            };
            if result.is_ok() { axum::http::StatusCode::NO_CONTENT } else { axum::http::StatusCode::INTERNAL_SERVER_ERROR }
        }
    }).layer(axum::middleware::map_response(|mut response: axum::response::Response| async move {
        // This scratch-only route is added after the site's middleware. Keep
        // every answer under the same checked-in security policy as the site.
        let policy: std::collections::BTreeMap<String, String> = serde_json::from_str(include_str!("../../../../apps/settings/security-headers.json")).expect("site security policy");
        for (name, value) in policy {
            response.headers_mut().insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).expect("security header name"),
                axum::http::HeaderValue::from_str(&value).expect("security header value"),
            );
        }
        response.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
        response
    })));
    let api_router = authority.router();
    site_settings
        .open_address(site_router.clone(), api_router.clone())
        .await;
    // Written last: its appearance tells the runner both addresses answer.
    private_file(&options.state, &serde_json::to_vec(&state)?)?;

    let stop = || async {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("signal handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    };
    let site = axum::serve(site_listener, site_router).with_graceful_shutdown(stop());
    let api = axum::serve(api_listener, api_router).with_graceful_shutdown(stop());
    tokio::try_join!(async { site.await }, async { api.await })?;
    background.abort_all();
    pool.close().await;
    Ok(())
}
