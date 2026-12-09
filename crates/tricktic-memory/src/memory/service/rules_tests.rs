//! EX-184: the owner's rules routes, the save path's tagging, and erasure.
use super::ade_routes_tests::{owner, Owner};
use super::*;

/// These tests hold many owner-route futures in one body, past libtest's
/// 2 MiB debug stack, so each runs on its own larger one.
fn large<F: std::future::Future<Output = ()> + 'static>(body: fn() -> F) {
    let run = std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(body())
        })
        .unwrap()
        .join();
    if let Err(panic) = run {
        std::panic::resume_unwind(panic);
    }
}

async fn call(
    o: &Owner,
    (scope, fence): &(Scope, Fence),
    method: &str,
    path: &str,
    revision: Option<i64>,
    key: &str,
    body: Value,
) -> (u16, Value) {
    let (path, query) = match path.split_once('?') {
        Some((p, q)) => (p, Some(q.to_owned())),
        None => (path, None),
    };
    // Boxed: the dispatch future is deep, past libtest's 2 MiB debug stack.
    let reply = Box::pin(o.authority.execute(Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope: scope.clone(),
        fence: fence.clone(),
        method: method.into(),
        path: if path.starts_with("/items/") {
            format!("/api/v1/memory{path}")
        } else {
            format!("/api/memory/v1{path}")
        },
        query,
        body,
        idempotency_key: (!key.is_empty()).then(|| key.to_owned()),
        expected_revision: revision.map(|r| r.to_string()),
        stream_cursor: None,
    }))
    .await;
    match reply {
        Ok(reply) => (reply.status, reply.body),
        Err(failure) => (failure.status.as_u16(), json!({"code":failure.code})),
    }
}

/// One plain owner rule in the owner's own memory: saved as a standing
/// instruction (the owner's certified route), then undesignated.
async fn rule(o: &Owner, g: &(Scope, Fence), text: &str) -> String {
    let key = format!("rule-{}", &Uuid::new_v4().simple().to_string()[..10]);
    let designation = json!({"version":1,"key":key,"intent":"owner_instruction","reason":"r","qualifications":""});
    let (status, added) = call(
        o,
        g,
        "POST",
        "/standing-instructions",
        None,
        &key,
        json!({"content":text,"title":text,"durable_instruction":designation}),
    )
    .await;
    assert_eq!(status, 200, "{added}");
    let id = added["item"]["id"].as_str().unwrap().to_owned();
    let revision = added["item"]["revision"].as_i64().unwrap();
    let (status, plain) = call(
        o,
        g,
        "PATCH",
        &format!("/items/{id}"),
        Some(revision),
        &format!("{key}:plain"),
        json!({"operation":"edit","expected_revision":revision,"durable_instruction":null}),
    )
    .await;
    assert_eq!(status, 200, "{plain}");
    plain["item"]["id"].as_str().unwrap().to_owned()
}

async fn listed(o: &Owner, g: &(Scope, Fence)) -> Vec<Value> {
    let (status, list) = call(
        o,
        g,
        "GET",
        "/owner-rules/rules?limit=50",
        None,
        "",
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{list}");
    list["items"].as_array().unwrap().clone()
}

fn find<'a>(items: &'a [Value], title: &str) -> &'a Value {
    items.iter().find(|i| i["title"] == title).unwrap()
}

#[test]
fn owner_backfills_reviews_a_section_and_reverts_with_a_receipt() {
    large(owner_backfills_reviews_a_section_and_reverts_with_a_receipt_body);
}

async fn owner_backfills_reviews_a_section_and_reverts_with_a_receipt_body() {
    let o = owner("global_user").await;
    let g = (o.scope.clone(), o.fence.clone());
    for text in ["Use worktrees", "Report in the browser", "Old rule"] {
        rule(&o, &g, text).await;
    }
    let (status, before) = call(&o, &g, "GET", "/owner-rules", None, "", Value::Null).await;
    assert_eq!(status, 200, "{before}");
    assert_eq!(
        before["setting"],
        json!({"enabled":false,"max_bytes":crate::memory::retrieval::rules::MAX_BYTES,"revision":0})
    );
    assert_eq!(before["rules"]["total"], 3);
    assert_eq!(before["rules"]["untagged"], 3);

    // The one switch: owner-revisioned, idempotent, bounded.
    let on = json!({"enabled":true,"max_bytes":4000});
    let (status, _) = call(
        &o,
        &g,
        "PUT",
        "/owner-rules/setting",
        Some(0),
        "s0",
        json!({"enabled":true,"max_bytes":100}),
    )
    .await;
    assert_eq!(status, 400);
    let (status, saved) = call(
        &o,
        &g,
        "PUT",
        "/owner-rules/setting",
        Some(0),
        "s1",
        on.clone(),
    )
    .await;
    assert_eq!(
        (status, saved["setting"]["revision"].as_i64()),
        (200, Some(1)),
        "{saved}"
    );
    let (_, replay) = call(
        &o,
        &g,
        "PUT",
        "/owner-rules/setting",
        Some(0),
        "s1",
        on.clone(),
    )
    .await;
    assert_eq!(replay, saved);
    let (status, _) = call(
        &o,
        &g,
        "PUT",
        "/owner-rules/setting",
        Some(0),
        "s2",
        on.clone(),
    )
    .await;
    assert_eq!(status, 409);

    let items = listed(&o, &g).await;
    let (git, report, old) = (
        find(&items, "Use worktrees"),
        find(&items, "Report in the browser"),
        find(&items, "Old rule"),
    );
    assert_eq!(report["content"], "Report in the browser");
    let vocabulary = json!([
        {"name":"every task","description":"Rules for every task"},
        {"name":"Git and worktrees","description":"Branches, worktrees, commits"},
        {"name":"Reporting to the owner","description":"How results reach the owner"}]);
    let backfill = json!({"vocabulary":vocabulary,
        "tags":[
            {"lineage_id":git["lineage_id"],"revision":git["revision"],"themes":["Git and worktrees"]},
            {"lineage_id":report["lineage_id"],"revision":report["revision"],"themes":["Reporting to the owner"]},
            {"lineage_id":old["lineage_id"],"revision":old["revision"].as_i64().unwrap()+5,"themes":["Git and worktrees"]},
            {"lineage_id":Uuid::new_v4(),"revision":1,"themes":["Nope"]}],
        "sections":[{"name":"Reporting to the owner","theme":"Reporting to the owner",
            "text":"- Report in the browser.","members":[{"lineage_id":report["lineage_id"],"revision":report["revision"]}]}]});
    let (status, applied) = call(
        &o,
        &g,
        "POST",
        "/owner-rules/backfill",
        None,
        "b1",
        backfill.clone(),
    )
    .await;
    assert_eq!(status, 200, "{applied}");
    let summary = &applied["summary"];
    assert_eq!(
        (summary["tagged"].as_i64(), summary["sections"].as_i64()),
        (Some(2), Some(1)),
        "{applied}"
    );
    let reasons: Vec<_> = summary["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["reason"].as_str().unwrap())
        .collect();
    assert_eq!(reasons, ["changed_since_listed", "unknown_theme"]);
    let (_, again) = call(
        &o,
        &g,
        "POST",
        "/owner-rules/backfill",
        None,
        "b1",
        backfill,
    )
    .await;
    assert_eq!(
        again, applied,
        "a retry with the same key replays the receipt"
    );
    let receipt = applied["rules_receipt_id"].as_str().unwrap().to_owned();

    let (_, view) = call(&o, &g, "GET", "/owner-rules", None, "", Value::Null).await;
    assert_eq!(view["rules"]["tagged"], 2, "{view}");
    assert_eq!(view["themes"].as_array().unwrap().len(), 3);
    let section = &view["sections"][0];
    assert_eq!(
        (section["state"].as_str(), section["proposed_text"].as_str()),
        (Some("proposed"), Some("- Report in the browser."))
    );
    let id = section["id"].as_str().unwrap().to_owned();
    // Nothing is delivered before the owner's review.
    let (_, standing) = call(
        &o,
        &g,
        "GET",
        "/standing-instructions",
        None,
        "",
        Value::Null,
    )
    .await;
    assert!(
        standing["items"].as_array().unwrap().is_empty(),
        "{standing}"
    );

    // The owner edits and accepts: it becomes a designated standing instruction.
    let (status, accepted) = call(&o, &g, "POST", &format!("/owner-rules/sections/{id}"), None, "a1",
        json!({"action":"accept","expected_revision":section["revision"],"text":"- Report results in the browser."})).await;
    assert_eq!(status, 200, "{accepted}");
    let section = &accepted["section"];
    assert_eq!(
        (section["state"].as_str(), section["needs_review"].as_bool()),
        (Some("accepted"), Some(false)),
        "{accepted}"
    );
    assert_eq!(section["item"]["designated"], true);
    let (_, standing) = call(
        &o,
        &g,
        "GET",
        "/standing-instructions",
        None,
        "",
        Value::Null,
    )
    .await;
    assert_eq!(
        standing["items"][0]["content"], "- Report results in the browser.",
        "{standing}"
    );

    // A merged rule changes: the section is flagged for review.
    let current = find(&listed(&o, &g).await, "Report in the browser").clone();
    let (status, _) = call(&o, &g, "PATCH", &format!("/items/{}", current["id"].as_str().unwrap()), current["revision"].as_i64(), "e1",
        json!({"operation":"edit","expected_revision":current["revision"],"content":"Report in the browser, never the terminal"})).await;
    assert_eq!(status, 200);
    let (_, view) = call(&o, &g, "GET", "/owner-rules", None, "", Value::Null).await;
    let section = view["sections"][0].clone();
    assert_eq!(section["needs_review"], true, "{section}");
    assert_eq!(section["review_reasons"][0]["reason"], "member_changed");
    // Its tags stayed with the rule's lineage across the correction.
    assert_eq!(view["rules"]["tagged"], 2);
    // Reviewing again (accept with the same text) clears the flag.
    let (status, reviewed) = call(
        &o,
        &g,
        "POST",
        &format!("/owner-rules/sections/{id}"),
        None,
        "a2",
        json!({"action":"accept","expected_revision":section["revision"]}),
    )
    .await;
    assert_eq!(
        status, 400,
        "an accepted section has no proposed text left: the owner sends the text"
    );
    let text = section["item"]["text"].clone();
    let (status, reviewed2) = call(
        &o,
        &g,
        "POST",
        &format!("/owner-rules/sections/{id}"),
        None,
        "a3",
        json!({"action":"accept","expected_revision":section["revision"],"text":text}),
    )
    .await;
    assert_eq!(status, 200, "{reviewed} {reviewed2}");
    assert_eq!(reviewed2["section"]["needs_review"], false, "{reviewed2}");

    // Revert: the backfill's tags and themes are retired, kept as history.
    let (status, reverted) = call(
        &o,
        &g,
        "POST",
        &format!("/owner-rules/receipts/{receipt}/revert"),
        None,
        "r1",
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{reverted}");
    assert_eq!(reverted["summary"]["tags_retired"], 2);
    let (status, _) = call(
        &o,
        &g,
        "POST",
        &format!("/owner-rules/receipts/{receipt}/revert"),
        None,
        "r2",
        Value::Null,
    )
    .await;
    assert_eq!(status, 409);
    let (_, view) = call(&o, &g, "GET", "/owner-rules", None, "", Value::Null).await;
    assert_eq!(
        (
            view["rules"]["tagged"].as_i64(),
            view["themes"].as_array().map(Vec::len)
        ),
        (Some(0), Some(0)),
        "{view}"
    );
    let kept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_rule_tags WHERE binding_id=$1 AND retired_at IS NOT NULL",
    )
    .bind(g.0.binding_id)
    .fetch_one(&o.pool)
    .await
    .unwrap();
    assert_eq!(kept, 2);

    // Withdrawing the accepted section removes its designation.
    let (status, withdrawn) = call(
        &o,
        &g,
        "POST",
        &format!("/owner-rules/sections/{id}"),
        None,
        "w1",
        json!({"action":"withdraw","expected_revision":reviewed2["section"]["revision"]}),
    )
    .await;
    assert_eq!(status, 200, "{withdrawn}");
    let (_, standing) = call(
        &o,
        &g,
        "GET",
        "/standing-instructions",
        None,
        "",
        Value::Null,
    )
    .await;
    assert!(
        standing["items"].as_array().unwrap().is_empty(),
        "{standing}"
    );
}

#[test]
fn rules_routes_are_the_owners_on_the_global_memory_only() {
    large(rules_routes_are_the_owners_on_the_global_memory_only_body);
}

async fn rules_routes_are_the_owners_on_the_global_memory_only_body() {
    let o = owner("project").await;
    let p = (o.scope.clone(), o.fence.clone());
    let (status, _) = call(&o, &p, "GET", "/owner-rules", None, "", Value::Null).await;
    assert_eq!(status, 403);
    let (status, _) = call(
        &o,
        &p,
        "PUT",
        "/owner-rules/setting",
        Some(0),
        "k",
        json!({"enabled":true,"max_bytes":4000}),
    )
    .await;
    assert_eq!(status, 403);
}

#[test]
fn the_save_path_tags_a_rule_when_its_vector_is_written_and_keeps_reviewed_themes() {
    large(the_save_path_tags_a_rule_when_its_vector_is_written_and_keeps_reviewed_themes_body);
}

async fn the_save_path_tags_a_rule_when_its_vector_is_written_and_keeps_reviewed_themes_body() {
    let o = owner("global_user").await;
    let g = (o.scope.clone(), o.fence.clone());
    let first = rule(&o, &g, "Use worktrees").await;
    let second = rule(&o, &g, "Report in the browser").await;
    let space = json!({"model":"m","revision":"r","dimensions":2,"normalization":"unit","query_encoding":"q","document_encoding":"d","assignment_revision":1});
    for (position, name) in ["every task", "Git and worktrees", "Reporting to the owner"]
        .iter()
        .enumerate()
    {
        sqlx::query("INSERT INTO memory_rule_themes(binding_id,name,description,position) VALUES($1,$2,'d',$3)")
            .bind(g.0.binding_id).bind(name).bind(position as i32).execute(&o.pool).await.unwrap();
    }
    for (name, v) in [
        ("every task", [0.7, 0.7]),
        ("Git and worktrees", [1.0, 0.0]),
        ("Reporting to the owner", [0.0, 1.0]),
    ] {
        sqlx::query("INSERT INTO memory_rule_theme_vectors(binding_id,name,model_space,embedding) VALUES($1,$2,$3,$4)")
            .bind(g.0.binding_id).bind(name).bind(&space).bind(v.to_vec()).execute(&o.pool).await.unwrap();
    }
    let vector = |id: &str, v: [f64; 2]| {
        let (pool, tenant, id, space) =
            (o.pool.clone(), g.0.tenant_id, id.to_owned(), space.clone());
        async move {
            sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) SELECT tenant_id,id,revision,$3,$4 FROM memory_item_versions WHERE tenant_id=$1 AND id=$2")
                .bind(tenant).bind(&id).bind(&space).bind(v.to_vec()).execute(&pool).await.unwrap();
        }
    };
    vector(&first, [0.9, 0.1]).await;
    let tags = |id: &str| {
        let (pool, id) = (o.pool.clone(), id.to_owned());
        async move {
            sqlx::query_as::<_, (Vec<String>, String)>("SELECT t.themes,t.source FROM memory_rule_current_tags t JOIN memory_item_versions v ON v.lineage_id=t.lineage_id AND v.binding_id=t.binding_id WHERE v.id=$1")
                .bind(&id).fetch_optional(&pool).await.unwrap()
        }
    };
    // Never `every task`, though it is closer than one of the others.
    assert_eq!(
        tags(&first).await,
        Some((vec!["Git and worktrees".to_string()], "save".to_string()))
    );
    // A rule saved before vectors existed is tagged by the catch-up.
    let caught: i32 = sqlx::query_scalar("SELECT memory_rule_tag_untagged($1,$2)")
        .bind(g.0.binding_id)
        .bind(&space)
        .fetch_one(&o.pool)
        .await
        .unwrap();
    assert_eq!(caught, 0, "the second rule has no vector yet");
    vector(&second, [0.0, 1.0]).await;
    assert_eq!(
        tags(&second).await.unwrap().0,
        vec!["Reporting to the owner"]
    );
    // A reviewed theme is carried over a correction; the save path leaves it.
    let lineage: Uuid =
        sqlx::query_scalar("SELECT lineage_id FROM memory_item_versions WHERE id=$1")
            .bind(&first)
            .fetch_one(&o.pool)
            .await
            .unwrap();
    sqlx::query("INSERT INTO memory_rule_tags(tenant_id,binding_id,lineage_id,item_revision,themes,source) SELECT tenant_id,binding_id,lineage_id,revision,ARRAY['Reporting to the owner'],'owner' FROM memory_item_versions WHERE id=$1")
        .bind(&first).execute(&o.pool).await.unwrap();
    let current = find(&listed(&o, &g).await, "Use worktrees").clone();
    let (status, edited) = call(&o, &g, "PATCH", &format!("/items/{}", current["id"].as_str().unwrap()), current["revision"].as_i64(), "fix",
        json!({"operation":"edit","expected_revision":current["revision"],"content":"Use worktrees, one per task"})).await;
    assert_eq!(status, 200, "{edited}");
    let corrected = edited["item"]["id"].as_str().unwrap().to_owned();
    vector(&corrected, [1.0, 0.0]).await;
    assert_eq!(
        tags(&corrected).await,
        Some((
            vec!["Reporting to the owner".to_string()],
            "owner".to_string()
        ))
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_rule_tags WHERE lineage_id=$1")
        .bind(lineage)
        .fetch_one(&o.pool)
        .await
        .unwrap();
    assert_eq!(rows, 2, "history kept, no save row over a reviewed one");
}

#[test]
fn erasing_a_merged_rule_withholds_the_section_and_clears_a_proposal() {
    large(erasing_a_merged_rule_withholds_the_section_and_clears_a_proposal_body);
}

async fn erasing_a_merged_rule_withholds_the_section_and_clears_a_proposal_body() {
    let o = owner("global_user").await;
    let g = (o.scope.clone(), o.fence.clone());
    rule(&o, &g, "Report in the browser").await;
    rule(&o, &g, "Report briefly").await;
    let items = listed(&o, &g).await;
    let (a, b) = (
        find(&items, "Report in the browser").clone(),
        find(&items, "Report briefly").clone(),
    );
    let member = |v: &Value| json!({"lineage_id":v["lineage_id"],"revision":v["revision"]});
    let (status, applied) = call(
        &o,
        &g,
        "POST",
        "/owner-rules/backfill",
        None,
        "b1",
        json!({
        "vocabulary":[{"name":"every task","description":"d"}],
        "sections":[{"name":"Reporting","text":"- Report in the browser.","members":[member(&a)]},
                    {"name":"Brevity","text":"- Report briefly.","members":[member(&b)]}]}),
    )
    .await;
    assert_eq!(status, 200, "{applied}");
    let (_, view) = call(&o, &g, "GET", "/owner-rules", None, "", Value::Null).await;
    let reporting = view["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "Reporting")
        .unwrap()
        .clone();
    let (status, _) = call(
        &o,
        &g,
        "POST",
        &format!(
            "/owner-rules/sections/{}",
            reporting["id"].as_str().unwrap()
        ),
        None,
        "a1",
        json!({"action":"accept","expected_revision":reporting["revision"]}),
    )
    .await;
    assert_eq!(status, 200);
    for (seq, v) in [(1, &a), (2, &b)] {
        sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,$4,$5)")
            .bind(g.0.tenant_id).bind(g.0.binding_id).bind(Uuid::new_v4()).bind(seq as i64)
            .bind(v["lineage_id"].as_str().unwrap().parse::<Uuid>().unwrap()).execute(&o.pool).await.unwrap();
    }
    let (_, view) = call(&o, &g, "GET", "/owner-rules", None, "", Value::Null).await;
    let sections = view["sections"].as_array().unwrap();
    assert_eq!(
        sections.len(),
        1,
        "the proposal lost its text and was withdrawn: {view}"
    );
    assert_eq!(
        (
            sections[0]["withheld"].as_bool(),
            sections[0]["needs_review"].as_bool()
        ),
        (Some(true), Some(true))
    );
    let text: Option<String> = sqlx::query_scalar(
        "SELECT proposed_text FROM memory_rule_sections WHERE binding_id=$1 AND name='Brevity'",
    )
    .bind(g.0.binding_id)
    .fetch_one(&o.pool)
    .await
    .unwrap();
    assert_eq!(text, None);
}

#[test]
fn the_owner_narrows_an_accepted_section_and_restores_it() {
    large(the_owner_narrows_an_accepted_section_and_restores_it_body);
}
async fn the_owner_narrows_an_accepted_section_and_restores_it_body() {
    // EX-203: the block every session receives keeps fewer rules; the
    // others go back to their themes. Accepting again with every rule restores it.
    let o = owner("global_user").await;
    let g = (o.scope.clone(), o.fence.clone());
    for text in ["Use worktrees", "Report in the browser"] {
        rule(&o, &g, text).await;
    }
    let items = listed(&o, &g).await;
    let (git, report) = (
        find(&items, "Use worktrees"),
        find(&items, "Report in the browser"),
    );
    let members = json!([{"lineage_id":git["lineage_id"],"revision":git["revision"]},
        {"lineage_id":report["lineage_id"],"revision":report["revision"]}]);
    let vocabulary = json!([
        {"name":"every task","description":"Rules for every task"},
        {"name":"Git and worktrees","description":"Branches, worktrees, commits"},
        {"name":"Reporting to the owner","description":"How results reach the owner"}]);
    let (status, applied) = call(&o, &g, "POST", "/owner-rules/backfill", None, "n1",
        json!({"vocabulary":vocabulary,"tags":[
            {"lineage_id":git["lineage_id"],"revision":git["revision"],"themes":["Git and worktrees"]},
            {"lineage_id":report["lineage_id"],"revision":report["revision"],"themes":["Reporting to the owner"]}],
            "sections":[{"name":"Reporting to the owner","theme":"Reporting to the owner",
                "text":"- Use worktrees.\n- Report in the browser.","members":members}]})).await;
    assert_eq!(status, 200, "{applied}");
    let (_, view) = call(&o, &g, "GET", "/owner-rules", None, "", Value::Null).await;
    let id = view["sections"][0]["id"].as_str().unwrap().to_owned();
    let (status, accepted) = call(
        &o,
        &g,
        "POST",
        &format!("/owner-rules/sections/{id}"),
        None,
        "n2",
        json!({"action":"accept","expected_revision":view["sections"][0]["revision"]}),
    )
    .await;
    assert_eq!(status, 200, "{accepted}");
    let revision = accepted["section"]["revision"].clone();
    let stored = |key: &'static str| {
        let pool = o.pool.clone();
        let binding = g.0.binding_id;
        async move {
            let v: Value = sqlx::query_scalar(&format!(
                "SELECT {key} FROM memory_rule_sections WHERE binding_id=$1"
            ))
            .bind(binding)
            .fetch_one(&pool)
            .await
            .unwrap();
            v.as_array().map_or(0, Vec::len)
        }
    };
    // Refused: a rule that is not the section's, an unknown theme, a subset on withdraw.
    for (key, body) in [
        (
            "n3",
            json!({"action":"accept","expected_revision":revision,"text":"- x","members":[Uuid::new_v4()]}),
        ),
        (
            "n4",
            json!({"action":"accept","expected_revision":revision,"text":"- x","theme":"Nope"}),
        ),
        (
            "n5",
            json!({"action":"accept","expected_revision":revision,"text":"- x","members":[]}),
        ),
        (
            "n6",
            json!({"action":"withdraw","expected_revision":revision,"members":[report["lineage_id"]]}),
        ),
    ] {
        let (status, refused) = call(
            &o,
            &g,
            "POST",
            &format!("/owner-rules/sections/{id}"),
            None,
            key,
            body,
        )
        .await;
        assert_eq!(status, 400, "{key}: {refused}");
    }
    // EX-203: the owner can give the rules room for twelve whole rules.
    let (_, view) = call(&o, &g, "GET", "/owner-rules", None, "", Value::Null).await;
    let (status, wide) = call(
        &o,
        &g,
        "PUT",
        "/owner-rules/setting",
        view["setting"]["revision"].as_i64(),
        "n0",
        json!({"enabled":true,"max_bytes":8000}),
    )
    .await;
    assert_eq!(
        (status, &wide["setting"]["max_bytes"]),
        (200, &json!(8000)),
        "{wide}"
    );
    // Narrowed: only the reporting rule stays merged; the section stands for every task.
    let (status, narrowed) = call(&o, &g, "POST", &format!("/owner-rules/sections/{id}"), None, "n7",
        json!({"action":"accept","expected_revision":revision,"text":"- Report results in the browser.",
            "members":[report["lineage_id"]],"theme":"every task"})).await;
    assert_eq!(status, 200, "{narrowed}");
    let section = &narrowed["section"];
    assert_eq!(
        (section["members"].as_i64(), section["theme"].as_str()),
        (Some(1), Some("every task")),
        "{section}"
    );
    assert_eq!(section["needs_review"], false, "{section}");
    assert_eq!(
        (stored("accepted_members").await, stored("members").await),
        (1, 2)
    );
    assert_eq!(section["item"]["text"], "- Report results in the browser.");
    // Restored: every rule merged again, with the earlier text and theme.
    let (status, restored) = call(&o, &g, "POST", &format!("/owner-rules/sections/{id}"), None, "n8",
        json!({"action":"accept","expected_revision":section["revision"],"text":"- Use worktrees.\n- Report in the browser.",
            "members":[git["lineage_id"],report["lineage_id"]],"theme":"Reporting to the owner"})).await;
    assert_eq!(status, 200, "{restored}");
    assert_eq!(restored["section"]["members"], 2, "{restored}");
    assert_eq!(restored["section"]["theme"], "Reporting to the owner");
    assert_eq!(
        (stored("accepted_members").await, stored("members").await),
        (2, 2)
    );
}
