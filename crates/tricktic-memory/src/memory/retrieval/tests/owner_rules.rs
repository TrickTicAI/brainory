//! EX-184: owner rules reach a task start by theme, then reranker, from the
//! store; an agent fetches a theme's rules through recall.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub(super) fn space() -> ModelSpace {
    ModelSpace {
        model: "fixture".into(),
        revision: "rules".into(),
        dimensions: 4,
        normalization: "unit".into(),
        query_encoding: "query".into(),
        document_encoding: "document".into(),
        assignment_revision: 1,
    }
}

/// Text about git, checks or reporting points one way; anything else another.
fn direction(text: &str) -> Vec<f64> {
    let t = text.to_lowercase();
    if t.contains("git") || t.contains("worktree") {
        vec![1.0, 0.0, 0.0, 0.0]
    } else if t.contains("check") || t.contains("test") {
        vec![0.0, 1.0, 0.0, 0.0]
    } else if t.contains("report") {
        vec![0.0, 0.0, 1.0, 0.0]
    } else {
        vec![0.0, 0.0, 0.0, 1.0]
    }
}

pub(super) struct Model {
    pub(super) rerank_fails: AtomicBool,
}
#[async_trait::async_trait]
impl provider::Provider for Model {
    fn space(&self) -> ModelSpace {
        space()
    }
    fn cloud(&self) -> bool {
        false
    }
    async fn embed(&self, q: &str) -> std::result::Result<provider::Embedding, ()> {
        Ok(provider::Embedding {
            space: space(),
            vector: direction(q),
        })
    }
    /// A rule applies when it shares a direction with the query.
    async fn rerank(
        &self,
        q: &str,
        docs: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        if self.rerank_fails.load(Ordering::SeqCst) {
            return Err(());
        }
        Ok(docs
            .iter()
            .map(|d| {
                let same = direction(&d.title) == direction(q) && direction(q)[3] == 0.0;
                (d.id.clone(), if same { 0.9 } else { 0.1 })
            })
            .collect())
    }
}

const RULES: [(&str, &str); 4] = [
    ("Use one worktree per task", "Git and worktrees"),
    ("Run focused checks only", "Validation and CI gates"),
    ("Report results in the browser", "Reporting to the owner"),
    ("Answer in English", "every task"),
];

async fn global(model: Arc<Model>) -> (Fixture, Vec<Record>) {
    global_with_rules(model, &RULES).await
}

pub(super) async fn global_with_rules(
    model: Arc<Model>,
    rules: &[(&str, &str)],
) -> (Fixture, Vec<Record>) {
    let mut g = empty_fixture().await;
    g.scope = Scope {
        scope_type: "global_user".into(),
        upstream_project_id: "fixture-global".into(),
        repository_id: None,
        ..g.scope.clone()
    };
    sqlx::query("UPDATE memory_facade_bindings SET repository_id=NULL,scope_type='global_user',upstream_project_id='fixture-global' WHERE id=$1")
        .bind(g.scope.binding_id).execute(&g.pool).await.unwrap();
    let mut records = vec![];
    let mut items = vec![];
    for (n, (title, _)) in rules.iter().enumerate() {
        let mut r = g.record.clone();
        r.id = format!("mem_rule_{n}");
        r.lineage_id = Uuid::new_v4();
        r.scope_type = "global_user".into();
        r.scope_id = "fixture-global".into();
        r.applicability = Applicability::OwnerPreference;
        r.title = (*title).into();
        r.summary = (*title).into();
        r.content = (*title).into();
        let mut v = version(r.clone());
        v.sources[0].id = format!("source-rule-{n}");
        items.push(v);
        records.push(r);
    }
    import(&g, items).await.unwrap();
    sqlx::query("INSERT INTO memory_retrieval_config(binding_id,model_space,provider_allowed) VALUES($1,$2,true)")
        .bind(g.scope.binding_id).bind(json!(space())).execute(&g.pool).await.unwrap();
    for r in &records {
        sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,$3,$4,$5)")
            .bind(g.scope.tenant_id).bind(&r.id).bind(r.revision).bind(json!(space())).bind(direction(&r.title))
            .execute(&g.pool).await.unwrap();
    }
    let themes = [
        ("every task", "Applies whatever the work"),
        ("Git and worktrees", "Branches, worktrees, git history"),
        ("Validation and CI gates", "Tests and checks"),
        ("Reporting to the owner", "How results are reported"),
    ];
    for (position, (name, description)) in themes.iter().enumerate() {
        sqlx::query("INSERT INTO memory_rule_themes(binding_id,name,description,position) VALUES($1,$2,$3,$4)")
            .bind(g.scope.binding_id).bind(name).bind(description).bind(position as i32).execute(&g.pool).await.unwrap();
    }
    for (r, (_, theme)) in records.iter().zip(rules.iter().copied()) {
        sqlx::query("INSERT INTO memory_rule_tags(tenant_id,binding_id,lineage_id,item_revision,themes,source) VALUES($1,$2,$3,$4,$5,'backfill')")
            .bind(g.scope.tenant_id).bind(g.scope.binding_id).bind(r.lineage_id).bind(r.revision).bind(vec![theme])
            .execute(&g.pool).await.unwrap();
    }
    g.retrieval.provider = Some(model);
    (g, records)
}

pub(super) fn start(task: &str) -> Recall {
    Recall {
        query: task.into(),
        automatic: true,
        query_source: Some("task_start".into()),
        ..query()
    }
}

#[tokio::test]
async fn owner_rules_reach_a_task_start_by_theme_and_nothing_unranked() {
    let model = Arc::new(Model {
        rerank_fails: AtomicBool::new(false),
    });
    let (g, records) = global(model.clone()).await;
    let task = "Fix the git worktree cleanup";

    // Off until the owner turns it on: the reply carries no rules at all.
    let off = g
        .retrieval
        .recall(&g.scope, &g.fence, start(task), true)
        .await
        .unwrap();
    assert!(off.get("rules_brief").is_none(), "{off}");
    sqlx::query(
        "INSERT INTO memory_rule_settings(binding_id,enabled,max_bytes) VALUES($1,true,4000)",
    )
    .bind(g.scope.binding_id)
    .execute(&g.pool)
    .await
    .unwrap();
    // The reporting rule is merged into an accepted section: the standing
    // brief carries it, so it is not delivered by theme.
    sqlx::query("INSERT INTO memory_rule_sections(id,tenant_id,binding_id,name,state,members,accepted_members) VALUES($1,$2,$3,'Reporting','accepted',$4,$4)")
        .bind(Uuid::new_v4()).bind(g.scope.tenant_id).bind(g.scope.binding_id)
        .bind(json!([{"lineage_id":records[2].lineage_id,"revision":1}])).execute(&g.pool).await.unwrap();

    let on = g
        .retrieval
        .recall(&g.scope, &g.fence, start(task), true)
        .await
        .unwrap();
    let brief = &on["rules_brief"];
    assert_eq!(brief["version"], rules::VERSION);
    assert_eq!(brief["state"], "delivered", "{brief}");
    assert_eq!(
        brief["items"],
        json!([{"id":"mem_rule_0","revision":1}]),
        "{brief}"
    );
    let text = brief["text"].as_str().unwrap();
    let recall_id = on["recall_id"].as_str().unwrap();
    assert!(text.starts_with(&rules::header(Some(recall_id))), "{text}");
    assert!(text.contains("Use one worktree per task") && text.contains("(mem_rule_0)"));
    assert!(
        !text.contains("memory_item_id="),
        "one receipt in the header: {text}"
    );
    assert!(
        text.contains("recall with theme"),
        "the agent learns how to fetch other kinds: {text}"
    );
    assert!(
        !text.contains("English") && !text.contains("browser"),
        "{text}"
    );
    assert!(brief["bytes"].as_u64().unwrap() <= 4000);
    assert!(brief["rerank"]["calls"].as_u64().unwrap() <= rules::MAX_RERANK_CALLS as u64);
    // The delivered rule joined the lookup's receipt, so it can be marked.
    let selection: Value =
        sqlx::query_scalar("SELECT selection FROM memory_retrieval_receipts WHERE id=$1::uuid")
            .bind(recall_id)
            .fetch_one(&g.pool)
            .await
            .unwrap();
    assert!(
        selection
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == "mem_rule_0"),
        "{selection}"
    );
    // Theme vectors were kept, in the binding's space.
    let kept: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_rule_theme_vectors WHERE binding_id=$1")
            .bind(g.scope.binding_id)
            .fetch_one(&g.pool)
            .await
            .unwrap();
    assert_eq!(kept, 4);

    // A task no rule applies to receives nothing.
    let unrelated = g
        .retrieval
        .recall(
            &g.scope,
            &g.fence,
            start("Write a poem about the sea"),
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        unrelated["rules_brief"]["state"], "silent",
        "{}",
        unrelated["rules_brief"]
    );
    assert_eq!(unrelated["rules_brief"]["text"], "");

    // EX-203: a failed reranker still delivers lexical matches in the
    // task's themes, never more than FALLBACK_RULES, never unrelated ones.
    model.rerank_fails.store(true, Ordering::SeqCst);
    let failed = g
        .retrieval
        .recall(
            &g.scope,
            &g.fence,
            start("Rebase the git worktree task"),
            true,
        )
        .await
        .unwrap();
    let brief = &failed["rules_brief"];
    assert_eq!(brief["fallback"], "lexical", "{brief}");
    assert_eq!(brief["floor"], rules::LEXICAL_FLOOR, "{brief}");
    let shown = brief["items"].as_array().unwrap();
    assert!(
        !shown.is_empty() && shown.len() <= rules::FALLBACK_RULES,
        "{brief}"
    );
    assert!(
        !brief["text"].as_str().unwrap_or("").contains("English"),
        "{brief}"
    );
    model.rerank_fails.store(false, Ordering::SeqCst);

    // An erased rule is never delivered.
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,1,$4)")
        .bind(g.scope.tenant_id).bind(g.scope.binding_id).bind(Uuid::new_v4()).bind(records[0].lineage_id)
        .execute(&g.pool).await.unwrap();
    let erased = g
        .retrieval
        .recall(&g.scope, &g.fence, start(task), true)
        .await
        .unwrap();
    assert_eq!(
        erased["rules_brief"]["state"], "silent",
        "{}",
        erased["rules_brief"]
    );
}

#[tokio::test]
async fn an_agent_fetches_the_rules_of_a_theme_mid_task() {
    let model = Arc::new(Model {
        rerank_fails: AtomicBool::new(false),
    });
    let (g, _) = global(model).await;
    let asked = |theme: &str| Recall {
        query: "How should I run the checks?".into(),
        theme: Some(theme.into()),
        ..query()
    };
    let off = g
        .retrieval
        .recall(&g.scope, &g.fence, asked("Validation and CI gates"), false)
        .await
        .unwrap();
    assert_eq!(off["empty_reason"], "owner_rules_off", "{off}");
    sqlx::query(
        "INSERT INTO memory_rule_settings(binding_id,enabled,max_bytes) VALUES($1,true,4000)",
    )
    .bind(g.scope.binding_id)
    .execute(&g.pool)
    .await
    .unwrap();

    let found = g
        .retrieval
        .recall(&g.scope, &g.fence, asked("Validation and CI gates"), false)
        .await
        .unwrap();
    assert_eq!(found["memory_item_ids"], json!(["mem_rule_1"]), "{found}");
    assert_eq!(found["rule_theme"], "Validation and CI gates");
    assert!(
        found["recall_id"].is_string(),
        "delivered with its receipt, so it can be marked"
    );
    let listed = g
        .retrieval
        .recall(&g.scope, &g.fence, asked("?"), false)
        .await
        .unwrap();
    assert_eq!(listed["items"], json!([]));
    assert_eq!(
        listed["rule_themes"],
        json!([
            "Git and worktrees",
            "Validation and CI gates",
            "Reporting to the owner"
        ])
    );
    let unknown = g
        .retrieval
        .recall(&g.scope, &g.fence, asked("Cooking"), false)
        .await
        .unwrap();
    assert_eq!(unknown["empty_reason"], "theme_unknown");
    // A task start never takes a theme.
    let mut hooked = asked("Validation and CI gates");
    hooked.automatic = true;
    assert!(g
        .retrieval
        .recall(&g.scope, &g.fence, hooked, true)
        .await
        .is_err());
}

#[tokio::test]
async fn ranked_rules_through_both_final_hooks_and_scoreboard() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let titles: Vec<_> = (0..12)
        .map(|i| format!("Use git fixture branch number {i}"))
        .collect();
    let rules: Vec<_> = titles
        .iter()
        .map(|s| (s.as_str(), "Git and worktrees"))
        .collect();
    for agent in ["claude", "codex"] {
        let (g, _) = global_with_rules(
            Arc::new(Model {
                rerank_fails: AtomicBool::new(false),
            }),
            &rules,
        )
        .await;
        sqlx::query(
            "INSERT INTO memory_rule_settings(binding_id,enabled,max_bytes) VALUES($1,true,8000)",
        )
        .bind(g.scope.binding_id)
        .execute(&g.pool)
        .await
        .unwrap();
        let insight = crate::memory::insight::Insight::new(g.store.clone());
        for (links, expected, shown) in [(true, 12, 12), (false, 12, 24)] {
            let event=g.retrieval.event(&g.scope,&g.fence,json!({"action":"begin","automatic":true,"expected_legs":1,"event_id":Uuid::new_v4()})).await.unwrap();
            let mut q = start("Fix the git worktree cleanup");
            q.composition = Some(
                serde_json::from_value(
                    json!({"event_id":event["event_id"],"ticket":event["ticket"]}),
                )
                .unwrap(),
            );
            let mut recall = g
                .retrieval
                .recall(&g.scope, &g.fence, q, true)
                .await
                .unwrap();
            assert_eq!(recall["rules_brief"]["items"].as_array().unwrap().len(), 12);
            if links {
                recall["task_repo_passages"] = json!([{"line":"src/fixture.py:1","score":1}]);
            }
            let mut child = Command::new("python3")
                .args([
                    "-B",
                    "-c",
                    "from test_events import engine_fixture; engine_fixture()",
                ])
                .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../clients/agent"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(
                    &serde_json::to_vec(&json!({
                        "agent":agent,"event":event,"recall":recall,"expected":expected
                    }))
                    .unwrap(),
                )
                .unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success());
            let claim: Value = serde_json::from_slice(&output.stdout).unwrap();
            for _ in 0..2 {
                g.retrieval
                    .event(&g.scope, &g.fence, claim.clone())
                    .await
                    .unwrap();
            }
            let board = insight.scoreboard(&g.scope, &g.fence, None).await.unwrap();
            let evidence = &board["automatic_briefing"];
            assert_eq!(evidence["sections"]["theme"]["shown"], shown);
            assert_eq!(
                evidence["sections"]["theme"]["selected"],
                if links { 12 } else { 24 }
            );
            // The three task selections are the same revisions as rules.
            // Credit each appearance once, under the heading the hook used.
            assert_eq!(evidence["sections"]["task"]["shown"], 0);
            assert_eq!(
                evidence["sections"]["task"]["selected"],
                if links { 3 } else { 6 }
            );
            assert_eq!(
                evidence["omitted"],
                evidence["sections"]["task"]["selected"]
            );
            assert_eq!(evidence["unknown_items"], 0);
            assert_eq!(evidence["helpful"], 0);
            assert!(board["usefulness"]["usefulness_rate"].is_null());
        }
    }
}

#[tokio::test]
async fn project_corrections_have_their_own_budget_and_lexical_fallback() {
    let f = empty_fixture().await;
    let mut versions = vec![];
    for n in 0..6 {
        let mut r = f.record.clone();
        r.id = format!("mem_correction_{n}");
        r.lineage_id = Uuid::new_v4();
        r.tags = json!(["owner-rule", "owner-correction"]);
        r.metadata = json!({"source":"owner_correction","owner_correction":{"version":1}});
        r.title = format!("Archive formatting {n}");
        r.summary = format!("Use the archive layout {n}.");
        r.content = format!(
            "{}\n\nPrevious agent action: Tried another layout.",
            r.summary
        );
        r.trust_tier = "derived_trusted".into();
        r.source_authority = "agent".into();
        let mut v = version(r);
        v.sources[0].id = format!("source-correction-{n}");
        versions.push(v);
    }
    import(&f, versions).await.unwrap();
    let mut q = start("Archive formatting");
    q.budget.max_items = Some(1);
    for _ in 0..2 {
        let reply = f
            .retrieval
            .recall(&f.scope, &f.fence, q.clone(), true)
            .await
            .unwrap();
        let brief = &reply["rules_brief"];
        assert_eq!(brief["fallback"], "lexical", "{reply}");
        assert!(brief["text"].as_str().unwrap().contains("archive layout"));
        assert_eq!(
            brief["items"].as_array().unwrap().len(),
            rules::FALLBACK_RULES
        );
        assert!(reply["items"].as_array().unwrap().len() <= 1);
    }
    for query in [
        start("Archive a poem"),
        Recall {
            standing_only: true,
            ..q.clone()
        },
    ] {
        let reply = f
            .retrieval
            .recall(&f.scope, &f.fence, query, true)
            .await
            .unwrap();
        assert_ne!(reply["rules_brief"]["state"], "delivered");
    }
    let asked = f
        .retrieval
        .recall(
            &f.scope,
            &f.fence,
            Recall {
                query: "Archive formatting".into(),
                ..query()
            },
            false,
        )
        .await
        .unwrap();
    assert!(asked.get("rules_brief").is_none());
}

#[tokio::test]
async fn unavailable_embedding_uses_lexical_global_rules_with_no_theme_vector() {
    let (mut g, _) = global(Arc::new(Model {
        rerank_fails: AtomicBool::new(true),
    }))
    .await;
    sqlx::query(
        "INSERT INTO memory_rule_settings(binding_id,enabled,max_bytes) VALUES($1,true,4000)",
    )
    .bind(g.scope.binding_id)
    .execute(&g.pool)
    .await
    .unwrap();
    g.retrieval.provider = None;
    let found = g
        .retrieval
        .recall(&g.scope, &g.fence, start("Worktree per task"), true)
        .await
        .unwrap();
    let brief = &found["rules_brief"];
    assert_eq!(brief["fallback"], "lexical", "{brief}");
    assert_eq!(brief["items"], json!([{"id":"mem_rule_0","revision":1}]));
    let every = g
        .retrieval
        .recall(&g.scope, &g.fence, start("Answer in English"), true)
        .await
        .unwrap();
    assert_ne!(every["rules_brief"]["state"], "delivered");
}
