//! EX-67: the delivery and write ledgers, the scoreboard and the alarm
//! settings through the adapter, on a disposable database.
use super::ade_routes_tests::{owner, Owner};
use super::*;

/// An owner-created candidate promoted into an item: (candidate, item, revision).
async fn item(o: &Owner, title: &str) -> (String, String, i64) {
    let (status, created) = o
        .dispatch(
            "POST",
            "/api/v1/memory/candidates",
            None,
            json!({
                "title": title,
                "content": format!("{title}: a synthetic durable fact."),
                "scope": {"type": o.scope.scope_type, "id": o.scope.upstream_project_id},
                "sources": [{"type": "manual", "id": "mem67-note"}],
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let candidate = created["candidate"]["id"].as_str().unwrap().to_owned();
    let (status, reviewed) = o
        .dispatch(
            "POST",
            &format!("/api/v1/memory/candidates/{candidate}/promote"),
            None,
            json!({"expected_revision": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    let (id, revision): (String, i64) = sqlx::query_as(
        "SELECT result_id,(SELECT revision FROM memory_item_versions WHERE id=c.result_id) FROM memory_write_candidates c WHERE id=$1",
    )
    .bind(&candidate)
    .fetch_one(&o.pool)
    .await
    .unwrap();
    (candidate, id, revision)
}

/// A capture source for one session: (incarnation).
async fn session(o: &Owner, session: Uuid, run: Option<Uuid>, internal: bool) -> Uuid {
    let incarnation = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,run_id,incarnation,lineage,internal) VALUES($1,$2,$3,$4,$5,$6,$7,'{}','claude',$8,$9,$10,$11)")
        .bind(Uuid::new_v4()).bind(o.scope.binding_id).bind(o.scope.actor_id).bind(session)
        .bind(Uuid::new_v4()).bind(Uuid::new_v4()).bind(o.scope.repository_id.unwrap_or_else(Uuid::new_v4))
        .bind(run).bind(incarnation).bind(Uuid::new_v4()).bind(internal)
        .execute(&o.pool).await.unwrap();
    incarnation
}

struct Receipt<'a> {
    purpose: &'a str,
    traffic: Option<&'a str>,
    session: Option<Uuid>,
    hook: bool,
    items: &'a [&'a (String, String, i64)],
    minutes_ago: i64,
}
async fn receipt(o: &Owner, r: Receipt<'_>) -> Uuid {
    let id = Uuid::new_v4();
    let selection: Vec<Value> = r
        .items
        .iter()
        .map(
            |(_, item, revision)| json!({"id": item, "revision": revision, "relevance_score": 0.5}),
        )
        .collect();
    sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,session_id,hook,traffic,learning_allowed,created_at) VALUES($1,$2,$3,$4,1,$5,$6,$7,$8,$9,clock_timestamp()-make_interval(mins=>$10::int))")
        .bind(id).bind(o.scope.binding_id).bind(o.scope.actor_id).bind(r.purpose).bind(json!(selection))
        .bind(r.session).bind(r.hook).bind(r.traffic).bind(r.purpose == "recall").bind(r.minutes_ago as i32)
        .execute(&o.pool).await.unwrap();
    if r.hook {
        sqlx::query("UPDATE memory_retrieval_receipts SET confirmed_at=created_at,emitted_positions=ARRAY(SELECT generate_series(1,jsonb_array_length(selection))) WHERE id=$1")
            .bind(id).execute(&o.pool).await.unwrap();
    }
    id
}
async fn label(o: &Owner, receipt: Uuid, item: &(String, String, i64), source: &str, signal: &str) {
    let score = match signal {
        "positive" => 1.0,
        "negative" => -1.0,
        _ => 0.0,
    };
    sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
        .bind(Uuid::new_v4()).bind(o.scope.binding_id).bind(o.scope.tenant_id).bind(receipt)
        .bind(&item.1).bind(item.2).bind(source).bind(signal).bind(score).bind(o.scope.actor_id)
        .execute(&o.pool).await.unwrap();
}

async fn get(o: &Owner, path: &str, query: &str) -> (StatusCode, Value) {
    o.dispatch(
        "GET",
        path,
        (!query.is_empty()).then_some(query),
        Value::Null,
    )
    .await
}
/// The rows of one successful ledger page.
async fn page_rows(o: &Owner, path: &str, key: &str, query: String) -> Vec<Value> {
    let (status, page) = get(o, path, &query).await;
    assert_eq!(status, StatusCode::OK, "{query}: {page}");
    page[key].as_array().unwrap().clone()
}
async fn health(o: &Owner) -> Value {
    get(o, "/api/v1/memory/health", "").await.1
}
async fn configure(o: &Owner, body: Value) -> (StatusCode, Value) {
    o.dispatch("PUT", "/api/v1/memory/health/config", None, body)
        .await
}

/// The six kinds of recall a binding records, two of them user traffic.
struct World {
    a: (String, String, i64),
    b: (String, String, i64),
    run: Uuid,
    user_session: Uuid,
    internal_session: Uuid,
}
async fn world(o: &Owner) -> World {
    let a = item(o, "mem67 deploy flag").await;
    let b = item(o, "mem67 scratch database").await;
    let (run, user_session, internal_session) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    session(o, user_session, Some(run), false).await;
    session(o, internal_session, None, true).await;
    let r1 = receipt(
        o,
        Receipt {
            purpose: "recall",
            traffic: None,
            session: Some(user_session),
            hook: true,
            items: &[&a, &b],
            minutes_ago: 30,
        },
    )
    .await;
    let r2 = receipt(
        o,
        Receipt {
            purpose: "recall",
            traffic: None,
            session: Some(internal_session),
            hook: false,
            items: &[&a],
            minutes_ago: 25,
        },
    )
    .await;
    let r3 = receipt(
        o,
        Receipt {
            purpose: "internal",
            traffic: Some("probe"),
            session: None,
            hook: false,
            items: &[&b],
            minutes_ago: 20,
        },
    )
    .await;
    receipt(
        o,
        Receipt {
            purpose: "recall_test",
            traffic: None,
            session: None,
            hook: false,
            items: &[&a],
            minutes_ago: 15,
        },
    )
    .await;
    receipt(
        o,
        Receipt {
            purpose: "setup",
            traffic: None,
            session: None,
            hook: false,
            items: &[&a],
            minutes_ago: 10,
        },
    )
    .await;
    let r6 = receipt(
        o,
        Receipt {
            purpose: "recall",
            traffic: None,
            session: None,
            hook: false,
            items: &[&a],
            minutes_ago: 5,
        },
    )
    .await;
    // An ID the grant cannot see is left out of the ledger.
    sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection) VALUES($1,$2,$3,'recall',1,'[{\"id\":\"mem_not_visible\",\"revision\":1}]')")
        .bind(Uuid::new_v4()).bind(o.scope.binding_id).bind(o.scope.actor_id).execute(&o.pool).await.unwrap();
    label(o, r1, &a, "explicit.v1", "positive").await;
    label(o, r1, &b, "judged.v1", "negative").await;
    // Excluded populations and a retired label never become user quality.
    label(o, r2, &a, "explicit.v1", "positive").await;
    label(o, r3, &b, "explicit.v1", "positive").await;
    label(o, r6, &a, "implicit.v1.retired", "positive").await;
    World {
        a,
        b,
        run,
        user_session,
        internal_session,
    }
}

#[tokio::test]
async fn injections_mark_purposes_filter_and_page_from_recall_receipts() {
    let o = owner("project").await;
    let w = world(&o).await;
    let (status, page) = get(
        &o,
        "/api/v1/memory/injections",
        "limit=50&include_diagnostics=false",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let rows = page["injections"].as_array().unwrap();
    // r6, setup, replay, probe, internal session, then r1's two items.
    let purposes: Vec<&str> = rows
        .iter()
        .map(|r| r["purpose"].as_str().unwrap())
        .collect();
    assert_eq!(
        purposes,
        ["user", "setup", "replay", "probe", "internal", "user", "user"]
    );
    assert!(rows
        .iter()
        .all(|r| r["memory_item_id"].is_string() && r["injected_at"].is_string()));
    assert!(!page.to_string().contains("mem_not_visible"));
    assert!(
        !page.to_string().contains("synthetic durable fact"),
        "no content"
    );
    let first = &rows[5];
    assert_eq!(first["rank"], 1);
    assert_eq!(first["memory_item_id"], json!(w.a.1));
    assert_eq!(first["session_id"], json!(w.user_session));
    assert_eq!(first["run_id"], json!(w.run));
    assert_eq!(first["delivery"], "hook");
    assert_eq!(first["relevance_score"], 0.5);
    assert_eq!(rows[6]["rank"], 2);
    assert!(page["snapshot_revision"].is_string());
    assert!(page["next_cursor"].is_null());

    let only = |q: String| page_rows(&o, "/api/v1/memory/injections", "injections", q);
    assert_eq!(only("purpose=user".into()).await.len(), 3);
    assert_eq!(only("purpose=probe".into()).await.len(), 1);
    assert_eq!(only(format!("run_id={}", w.run)).await.len(), 2);
    assert_eq!(only("run_id=not-a-run".into()).await.len(), 0);
    let internal = only(format!("session_id={}", w.internal_session)).await;
    assert_eq!(internal.len(), 1);
    assert_eq!(internal[0]["purpose"], "internal");
    assert_eq!(only("delivery=hook".into()).await.len(), 2);
    let since = (time::OffsetDateTime::now_utc() - time::Duration::minutes(12))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
        .replace('+', "%2B");
    assert_eq!(only(format!("since={since}")).await.len(), 2);

    // One row per page reaches every row once, inside one snapshot.
    let mut seen = vec![];
    let mut cursor = String::new();
    let mut snapshot = None;
    loop {
        let q = if cursor.is_empty() {
            "limit=1".to_owned()
        } else {
            format!("limit=1&cursor={cursor}")
        };
        let (status, page) = get(&o, "/api/v1/memory/injections", &q).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        if snapshot.is_none() {
            // A delivery recorded after the listing began stays out of it.
            receipt(
                &o,
                Receipt {
                    purpose: "recall",
                    traffic: None,
                    session: None,
                    hook: true,
                    items: &[&w.b],
                    minutes_ago: 0,
                },
            )
            .await;
        }
        assert_eq!(
            *snapshot.get_or_insert(page["snapshot_revision"].clone()),
            page["snapshot_revision"]
        );
        seen.extend(
            page["injections"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].clone()),
        );
        match page["next_cursor"].as_str() {
            Some(next) => cursor = next.to_owned(),
            None => break,
        }
    }
    assert_eq!(
        seen,
        rows.iter().map(|r| r["id"].clone()).collect::<Vec<_>>()
    );

    for bad in [
        "limit=0",
        "limit=51",
        "purpose=everyone",
        "colour=blue",
        "cursor=v1.x",
        "delivery=push",
        "since=yesterday",
        "limit=1&limit=2",
    ] {
        assert_eq!(
            get(&o, "/api/v1/memory/injections", bad).await.0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
}

#[tokio::test]
async fn write_decisions_list_consolidation_outcomes_with_codes_only() {
    let o = owner("project").await;
    let a = item(&o, "mem67 decided fact").await;
    let b = item(&o, "mem67 older fact").await;
    let (run, user_session) = (Uuid::new_v4(), Uuid::new_v4());
    let user = session(&o, user_session, Some(run), false).await;
    let internal = session(&o, Uuid::new_v4(), None, true).await;
    let mut ids = vec![];
    for (n, (op, reason, candidate, target, incarnation)) in [
        ("add", "unscored", Some(&a.0), None, user),
        (
            "noop",
            "pending_candidate_reinforced",
            None,
            Some(&b.1),
            user,
        ),
        (
            "supersede",
            "The model said: replace the old fact",
            None,
            Some(&b.1),
            internal,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let job = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_jobs(id,binding_id,actor_id,kind,version,request_key,lineages,incarnations,state) VALUES($1,$2,$3,'memory.consolidate',1,$4,'{}','{}','succeeded')")
            .bind(job).bind(o.scope.binding_id).bind(o.scope.actor_id).bind(Uuid::new_v4()).execute(&o.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_consolidation_runs(job_id,tenant_id,binding_id,actor_id,reflection,sensitivity,fact_count,dropped,lineages,incarnations) VALUES($1,$2,$3,$4,false,'normal',1,0,'{}',ARRAY[$5::uuid])")
            .bind(job).bind(o.scope.tenant_id).bind(o.scope.binding_id).bind(o.scope.actor_id).bind(incarnation).execute(&o.pool).await.unwrap();
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_consolidation_decisions(id,job_id,tenant_id,binding_id,actor_id,ordinal,operation,reason,candidate_id,target_id,lineages,incarnations,created_at) VALUES($1,$2,$3,$4,$5,0,$6,$7,$8,$9,'{}',ARRAY[$10::uuid],clock_timestamp()-make_interval(mins=>$11::int))")
            .bind(id).bind(job).bind(o.scope.tenant_id).bind(o.scope.binding_id).bind(o.scope.actor_id)
            .bind(op).bind(reason).bind(candidate).bind(target).bind(incarnation).bind(10 - n as i32)
            .execute(&o.pool).await.unwrap();
        ids.push(id);
    }
    let (status, page) = get(&o, "/api/v1/memory/write-decisions", "limit=50").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let rows = page["decisions"].as_array().unwrap();
    assert_eq!(
        rows.iter().map(|r| r["id"].clone()).collect::<Vec<_>>(),
        ids.iter().rev().map(|i| json!(i)).collect::<Vec<_>>()
    );
    let (supersede, noop, add) = (&rows[0], &rows[1], &rows[2]);
    assert_eq!(add["op"], "add");
    assert_eq!(add["reason"], "unscored");
    assert_eq!(add["memory_candidate_id"], json!(a.0));
    assert_eq!(add["memory_item_id"], json!(a.1));
    assert_eq!(add["purpose"], "user");
    assert_eq!(add["session_id"], json!(user_session));
    assert_eq!(add["run_id"], json!(run));
    assert_eq!(
        noop["memory_item_id"],
        json!(b.1),
        "the item that already held the fact"
    );
    assert_eq!(supersede["predecessor_memory_item_id"], json!(b.1));
    assert!(supersede["reason"].is_null(), "free text is never shown");
    assert_eq!(supersede["purpose"], "internal");

    let count = |q: String| page_rows(&o, "/api/v1/memory/write-decisions", "decisions", q);
    assert_eq!(count("op=noop".into()).await.len(), 1);
    assert_eq!(count("purpose=user".into()).await.len(), 2);
    assert_eq!(count(format!("session_id={user_session}")).await.len(), 2);
    assert_eq!(count(format!("run_id={run}")).await.len(), 2);
    let (_, first) = get(&o, "/api/v1/memory/write-decisions", "limit=2").await;
    let cursor = first["next_cursor"].as_str().unwrap();
    let (_, second) = get(
        &o,
        "/api/v1/memory/write-decisions",
        &format!("limit=2&cursor={cursor}"),
    )
    .await;
    assert_eq!(second["decisions"][0]["id"], json!(ids[0]));
    assert!(second["next_cursor"].is_null());
    assert_eq!(
        get(&o, "/api/v1/memory/write-decisions", "op=delete")
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn scoreboard_counts_user_traffic_only_and_never_fills_missing_figures() {
    let o = owner("project").await;
    // Nothing recorded yet: rates are missing with a reason, not zero.
    let (status, empty) = get(&o, "/api/v1/memory/scoreboard", "window_days=30&bucket=day").await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert!(empty["usefulness"]["usefulness_rate"].is_null());
    assert!(empty["usefulness"]["usefulness_coverage"].is_null());
    assert!(empty["promotion"]["promotion_rate"].is_null());
    let reasons: Vec<&str> = empty["missing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["figure"].as_str().unwrap())
        .collect();
    for figure in ["usefulness_rate", "usefulness_coverage", "retrieval"] {
        assert!(reasons.contains(&figure), "{figure}: {empty}");
    }
    assert!(empty["missing"]
        .as_array()
        .unwrap()
        .iter()
        .all(|m| m["reason"].is_string()));

    world(&o).await;
    let (status, s) = get(&o, "/api/v1/memory/scoreboard", "window_days=7&bucket=day").await;
    assert_eq!(status, StatusCode::OK, "{s}");
    assert_eq!(
        s["population"],
        json!({"purpose":"user","excluded":["probe","internal","setup","replay"],"retired_labels_excluded":true})
    );
    assert_eq!(s["window"]["window_days"], 7);
    assert_eq!(s["window"]["bucket"], "day");
    assert!(s["window"]["generated_at"].is_string());
    // r1 (two items) and r6 (one) are user traffic; the unseen-ID recall too.
    assert_eq!(s["recalls"]["recalls"], 3);
    assert_eq!(s["usefulness"]["injections"], 4);
    assert_eq!(s["usefulness"]["positive"], 1);
    assert_eq!(s["usefulness"]["negative"], 1);
    assert_eq!(s["usefulness"]["decided_injections"], 2);
    assert_eq!(s["usefulness"]["unknown"], 2);
    assert_eq!(s["usefulness"]["usefulness_rate"], 0.5);
    assert_eq!(s["usefulness"]["usefulness_coverage"], 0.5);
    assert_eq!(
        s["excluded_traffic"],
        json!({"internal":1,"probe":1,"replay":1,"setup":1})
    );
    assert_eq!(s["promotion"]["promoted"], 2);
    assert_eq!(s["promotion"]["promotion_rate"], 1.0);
    let series = s["series"].as_array().unwrap();
    assert!(series.len() >= 7 && series.len() <= 8, "{series:?}");
    assert_eq!(
        series
            .iter()
            .map(|b| b["recalls"].as_i64().unwrap())
            .sum::<i64>(),
        3
    );
    let (_, weekly) = get(
        &o,
        "/api/v1/memory/scoreboard",
        "window_days=30&bucket=week",
    )
    .await;
    assert_eq!(weekly["window"]["bucket"], "week");
    for bad in ["window_days=0", "window_days=91", "bucket=month", "days=7"] {
        assert_eq!(
            get(&o, "/api/v1/memory/scoreboard", bad).await.0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
}

#[tokio::test]
async fn alarm_settings_are_stored_per_binding_with_revision_checks() {
    let o = owner("project").await;
    let other = owner("project").await;
    let fact = item(&o, "mem67 warm binding").await;
    // A binding first used days ago with no recall since is stale.
    receipt(
        &o,
        Receipt {
            purpose: "recall",
            traffic: None,
            session: None,
            hook: true,
            items: &[&fact],
            minutes_ago: 3 * 24 * 60,
        },
    )
    .await;
    let h = health(&o).await;
    assert_eq!(h["revision"], 0);
    assert_eq!(
        h["configuration"],
        json!({"enabled": true, "stale_after_hours": 24})
    );
    assert!(
        h["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["code"] == "memory_traffic_stale"),
        "{h}"
    );

    let put = |body: Value| configure(&o, body);
    let (status, saved) = put(json!({"enabled": true, "stale_after_hours": 6, "banner_snooze_hours": 12, "expected_revision": 0})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["revision"], 1);
    let h = health(&o).await;
    assert_eq!(h["revision"], 1);
    assert_eq!(h["configuration"]["stale_after_hours"], 6);
    assert_eq!(h["silence"]["window_hours"], 6);
    assert_eq!(
        h["alarm"],
        json!({"banner_snooze_hours": 12, "renotify_after_hours": 24})
    );
    // Another binding keeps its own defaults.
    assert_eq!(
        health(&other).await["configuration"]["stale_after_hours"],
        24
    );

    // The revision the owner saw must still be current.
    assert_eq!(
        put(json!({"enabled": false, "stale_after_hours": 6, "expected_revision": 0}))
            .await
            .0,
        StatusCode::CONFLICT
    );
    for bad in [
        json!({"enabled": false, "stale_after_hours": 0, "expected_revision": 1}),
        json!({"enabled": false, "stale_after_hours": 721, "expected_revision": 1}),
        json!({"enabled": false, "stale_after_hours": 6, "renotify_after_hours": 0, "expected_revision": 1}),
        json!({"enabled": false, "stale_after_hours": 6, "colour": "blue", "expected_revision": 1}),
        json!({"enabled": false, "stale_after_hours": 6}),
    ] {
        assert_eq!(put(bad.clone()).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    // Monitoring off: traffic stays reported, its silence alarm does not.
    let (status, _) = put(json!({"enabled": false, "stale_after_hours": 6, "renotify_after_hours": 48, "expected_revision": 1})).await;
    assert_eq!(status, StatusCode::OK);
    let h = health(&o).await;
    assert_eq!(h["enabled"], false);
    assert_eq!(h["alarm"]["renotify_after_hours"], 48);
    assert_eq!(
        h["alarm"]["banner_snooze_hours"], 12,
        "omitted durations are kept"
    );
    assert!(h["components"]["traffic"].is_object());
    assert!(
        !h["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["component"] == "traffic"),
        "{h}"
    );
    assert_ne!(h["state"], "stale");

    // A read-only grant sees no configure action and cannot save.
    sqlx::query("UPDATE memory_facade_grants SET read_only=true WHERE binding_id=$1")
        .bind(o.scope.binding_id)
        .execute(&o.pool)
        .await
        .unwrap();
    let grant: Uuid = sqlx::query_scalar("SELECT id FROM memory_facade_grants WHERE binding_id=$1")
        .bind(o.scope.binding_id)
        .fetch_one(&o.pool)
        .await
        .unwrap();
    let (scope, fence) = o.authority.grant_principal(grant).await.unwrap();
    let health = super::super::health::Health::new(o.authority.store.clone());
    let h = health.health(&scope, &fence, false).await.unwrap();
    assert_eq!(h["allowed_actions"], json!([]));
    let change = serde_json::from_value(json!({"enabled": true, "stale_after_hours": 6})).unwrap();
    assert_eq!(
        health
            .configure(&scope, &fence, 2, change)
            .await
            .unwrap_err(),
        Error::Denied
    );
}

#[tokio::test]
async fn replay_inspection_routes_check_ids_and_the_binding() {
    let o = owner("project").await;
    let unknown = Uuid::new_v4();
    let (status, _) = get(&o, &format!("/api/memory/v1/recall-replays/{unknown}"), "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = get(&o, "/api/memory/v1/recall-replays/not-a-replay", "").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = o
        .dispatch(
            "POST",
            &format!("/api/memory/v1/recall-replays/{unknown}/cancel"),
            None,
            json!({"expected_revision": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = o
        .dispatch(
            "POST",
            &format!("/api/memory/v1/recall-replays/{unknown}/cancel"),
            None,
            json!({"expected_revision": 1, "force": true}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn reference_refresh_is_offered_only_when_a_worker_is_bound() {
    let o = owner("project").await;
    let refresh =
        |caps: &AuthorityCapabilities| caps.operations.iter().any(|op| op == REFERENCE_REFRESH);
    assert!(!refresh(&o.negotiate().await));
    let (status, reply) = o
        .dispatch("POST", "/api/v1/memory/references/refresh", None, json!({}))
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(reply["code"], "coverage_incomplete");
    let (_, status_body) = get(&o, "/api/v1/memory/references/status", "").await;
    assert_eq!(status_body["refresh_available"], false);

    let root = std::env::temp_dir().join(format!("mem67-refs-{}", Uuid::new_v4()));
    let config = json!({
        "contract": crate::memory::reference::checkouts::CONTRACT,
        "allowed_root": root,
        "checkouts": [{"binding_id": o.scope.binding_id, "root": root.join("repo"), "repository": "synthetic/repo"}],
    });
    let checkouts =
        crate::memory::reference::checkouts::Checkouts::parse(config.to_string().as_bytes())
            .unwrap();
    let bound = Owner {
        authority: o
            .authority
            .clone()
            .with_references(std::sync::Arc::new(checkouts))
            .unwrap(),
        pool: o.pool.clone(),
        scope: o.scope.clone(),
        fence: o.fence.clone(),
        ade: o.ade.clone(),
    };
    assert!(refresh(&bound.negotiate().await));
    let (status, body) = get(&bound, "/api/v1/memory/references/status", "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["refresh_available"], true);
    assert_eq!(body["source_revision"], 0, "configured, not yet registered");
    assert!(
        !body
            .to_string()
            .contains(&root.to_string_lossy().to_string()),
        "checkout paths stay private"
    );
}

#[tokio::test]
async fn briefing_credit_needs_output_and_independent_evidence() {
    let o = owner("project").await;
    let a = item(&o, "Shown fixture").await;
    let b = item(&o, "Omitted fixture").await;
    let sid = Uuid::new_v4();
    session(&o, sid, None, false).await;
    let id = receipt(
        &o,
        Receipt {
            purpose: "recall",
            traffic: None,
            session: Some(sid),
            hook: true,
            items: &[&a, &b],
            minutes_ago: 15,
        },
    )
    .await;
    sqlx::query("UPDATE memory_retrieval_receipts SET emitted_positions=ARRAY[1] WHERE id=$1")
        .bind(id)
        .execute(&o.pool)
        .await
        .unwrap();
    label(&o, id, &a, "implicit.v2", "positive").await;
    label(&o, id, &a, "repeat_recall.v1", "positive").await;
    label(&o, id, &b, "explicit.v1", "positive").await;
    let votes: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_feedback_votes WHERE receipt_id=$1")
            .bind(id)
            .fetch_one(&o.pool)
            .await
            .unwrap();
    assert_eq!(votes, 0);
    let task = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_causal_ab_tasks(binding_id,actor_id,session_id,task_key,task_kind) VALUES($1,$2,$3,$4,'task')")
        .bind(o.scope.binding_id).bind(o.scope.actor_id).bind(sid).bind(task).execute(&o.pool).await.unwrap();
    for source in ["client", "board"] {
        sqlx::query("INSERT INTO memory_causal_ab_outcomes(id,binding_id,actor_id,session_id,task_key,kind,value,source,idempotency_key,request_digest,observed_at) VALUES($1,$2,$3,$4,$5,'completion','pass',$6,$6,'fixture',clock_timestamp())")
            .bind(Uuid::new_v4()).bind(o.scope.binding_id).bind(o.scope.actor_id).bind(sid).bind(task).bind(source).execute(&o.pool).await.unwrap();
        let verified = i64::from(source == "board");
        if verified == 1 {
            label(&o, id, &a, "explicit.v1", "negative").await;
        }
        let (status, s) = get(&o, "/api/v1/memory/scoreboard", "").await;
        assert_eq!(status, StatusCode::OK);
        let b = &s["automatic_briefing"];
        assert_eq!(b["shown"], 1);
        assert_eq!(b["omitted"], 1);
        assert_eq!(b["helpful"], 0);
        assert_eq!(b["unhelpful"], verified);
        assert_eq!(b["passed"], verified);
        assert_eq!(b["unknown_outcomes"], 1 - verified);
        assert_eq!(b["rating_coverage"], verified as f64);
        assert_eq!(b["outcome_coverage"], verified as f64);
        assert_eq!(s["usefulness"]["positive"], 0);
        assert_eq!(s["usefulness"]["unknown"], 1 - verified);
    }
    let rows = page_rows(
        &o,
        "/api/v1/memory/injections",
        "injections",
        "delivery=hook".into(),
    )
    .await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["memory_item_id"], a.1);
}

#[tokio::test]
async fn briefing_warnings_reconcile_only_affected_evidence_and_keep_history() {
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("briefingwarnings").await;
    let o = super::ade_routes_tests::owner_with_pool(pool, "project").await;
    sqlx::query("UPDATE memory_usefulness_grading SET enabled=false WHERE singleton")
        .execute(&o.pool)
        .await
        .unwrap();
    let quiet = [
        "usefulness_judge_stalled",
        "judge_latency_over_one_hour",
        "retrieval_insufficient_cases",
        "retrieval_no_data",
        "injection_low_precision",
        "background_model_stalled",
    ];
    let active = [
        "promotion_audit_unavailable",
        "recall_failure_rate_high",
        "embedding_failure_rate_high",
    ];
    for code in quiet
        .into_iter()
        .chain(active)
        .chain(["capture_save_needs_review"])
    {
        sqlx::query("INSERT INTO memory_quality_alarms(binding_id,code,active) VALUES($1,$2,true) ON CONFLICT(binding_id,code) DO UPDATE SET active=true")
            .bind(o.scope.binding_id).bind(code).execute(&o.pool).await.unwrap();
    }
    let h = get(&o, "/api/v1/memory/health", "include_diagnostics=true")
        .await
        .1;
    let reasons = h["reasons"].to_string();
    for code in active {
        assert!(reasons.contains(code), "{code}");
    }
    assert!(reasons.contains("needs saving"));
    for code in quiet {
        assert!(!reasons.contains(code), "{code}");
    }
    let stored:i64=sqlx::query_scalar("SELECT count(*) FROM memory_quality_alarms WHERE binding_id=$1 AND active AND code=ANY($2)")
        .bind(o.scope.binding_id).bind(quiet.as_slice()).fetch_one(&o.pool).await.unwrap();
    assert_eq!(stored, quiet.len() as i64);
    let a = item(&o, "Telemetry fixture").await;
    let id = receipt(
        &o,
        Receipt {
            purpose: "recall",
            traffic: None,
            session: None,
            hook: true,
            items: &[&a],
            minutes_ago: 10,
        },
    )
    .await;
    // Advance the observation cutoff in this disposable fixture only.
    sqlx::query("UPDATE memory_usefulness_grading SET enabled=true WHERE singleton")
        .execute(&o.pool)
        .await
        .unwrap();
    let missing = || {
        sqlx::query_scalar::<_, bool>(include_str!("../quality/missing_grades.sql"))
            .bind(o.scope.binding_id)
            .bind(time::OffsetDateTime::now_utc() + time::Duration::hours(3))
            .fetch_one(&o.pool)
    };
    assert!(!missing().await.unwrap());
    label(&o, id, &a, "implicit.v2", "unknown").await;
    assert!(missing().await.unwrap());
    label(&o, id, &a, "judged.v1", "unknown").await;
    assert!(!missing().await.unwrap());
}
