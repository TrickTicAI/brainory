//! EX-310: `rerank-3-lite` beside `rerank-3`, on the scale of `rerank-3`.
use super::{fixture::*, *};
use memory_protocol::memory::jobs::Purpose;
use rank::Budget;
use scale::QueryKind::{self, Asked, OwnerRules, TaskStart};

const KINDS: [QueryKind; 3] = [OwnerRules, TaskStart, Asked];

fn openrouter(model: &str, revision: &str) -> Model {
    Model {
        provider: OPENROUTER_PROVIDER.into(),
        model: model.into(),
        model_revision: revision.into(),
        endpoint: OPENROUTER_ENDPOINT.into(),
        region: REGION.into(),
        ..model_base()
    }
}
fn model_base() -> Model {
    Model {
        placement: Placement::Cloud,
        ..local_model(false)
    }
}
fn full() -> Model {
    openrouter(OPENROUTER_MODEL, OPENROUTER_REVISION)
}
fn lite() -> Model {
    openrouter(OPENROUTER_LITE_MODEL, OPENROUTER_LITE_REVISION)
}

#[test]
fn every_table_is_monotone_and_keeps_both_ends() {
    for kind in KINDS {
        let map = kind.mapping();
        assert_eq!(map.points().first(), Some(&(0.0, 0.0)), "{kind:?}");
        assert_eq!(map.points().last(), Some(&(1.0, 1.0)), "{kind:?}");
        for w in map.points().windows(2) {
            assert!(w[0].0 < w[1].0 && w[0].1 < w[1].1, "{kind:?} {w:?}");
        }
        for (raw, mapped) in map.points() {
            assert_eq!(map.apply(*raw), *mapped, "{kind:?} {raw}");
        }
        let mut last = -1.0;
        for step in 0..=10_000 {
            let mapped = map.apply(f64::from(step) / 10_000.0);
            assert!((0.0..=1.0).contains(&mapped));
            assert!(mapped > last, "{kind:?} {step}");
            last = mapped;
        }
    }
}

#[test]
fn each_kind_of_query_has_its_own_numbers_and_its_name_in_the_report() {
    let at = |kind: QueryKind, raw| kind.mapping().apply(raw);
    // Halfway between two points, by kind.
    assert!((at(OwnerRules, 0.775) - 0.7415).abs() < 1e-9);
    assert!((at(TaskStart, 0.775) - 0.8).abs() < 1e-9);
    assert!((at(Asked, 0.775) - 0.8035).abs() < 1e-9);
    // The same raw score passes one 0.30 floor and not the other.
    assert!(at(OwnerRules, 0.32) < 0.30 && at(TaskStart, 0.32) > 0.30);
    for (kind, query) in [
        (OwnerRules, "owner_rules"),
        (TaskStart, "task_start_lookup"),
        (Asked, "asked_recall"),
    ] {
        assert_eq!(
            kind.mapping().report(),
            json!({"version":"rerank-3-lite.to.rerank-3.v1","query":query})
        );
    }
}

#[test]
fn only_the_exact_lite_contract_is_mapped_and_gets_the_release_reference() {
    let reference = |m: &Model| rank::operating_point(Surface::Rerank, m, None);
    assert_eq!(reference(&lite()).value, Some(0.75));
    assert_eq!(
        reference(&lite()).source,
        "release_reference_mem310_lite_mapped_v1"
    );
    assert_eq!(
        reference(&full()).source,
        "release_reference_mem98_runtime_v1"
    );
    for kind in KINDS {
        assert!(scale::mapping(Surface::Rerank, &lite(), kind).is_some());
        assert!(scale::mapping(Surface::Rerank, &full(), kind).is_none());
        assert!(scale::mapping(Surface::LearnedRerank, &lite(), kind).is_none());
    }
    let changes: [fn(&mut Model); 6] = [
        |m| m.provider.push_str("-other"),
        |m| m.model.push_str("-other"),
        |m| m.model_revision.push_str("-other"),
        |m| m.catalog_revision.push_str("-other"),
        |m| m.capability = Capability::Embedding,
        |m| {
            m.parameters.insert("changed".into(), json!(true));
        },
    ];
    for change in changes {
        let mut m = lite();
        change(&mut m);
        assert_eq!(reference(&m).value, None, "{m:?}");
        assert!(scale::mapping(Surface::Rerank, &m, Asked).is_none());
        assert_eq!(TaskStart.window(&m, true), MAX_CANDIDATES);
    }
}

#[test]
fn a_stored_calibration_accepts_the_same_raw_scores_after_the_mapping() {
    for kind in KINDS {
        let map = kind.mapping();
        for limit in [0.0, 0.31, 0.45, 0.62, 0.95, 1.0] {
            let stored = rank::operating_point(Surface::Rerank, &lite(), Some(json!(limit)));
            let point = rank::mapped_point(stored, Some(map));
            assert_eq!(point.source, "stored_calibration");
            let threshold = point.value.unwrap();
            for step in 0..=1000 {
                let raw = f64::from(step) / 1000.0;
                assert_eq!(map.apply(raw) >= threshold, raw >= limit, "{raw} {limit}");
            }
        }
        // The release reference already is on the mapped scale.
        let reference = rank::operating_point(Surface::Rerank, &lite(), None);
        assert_eq!(rank::mapped_point(reference, Some(map)), reference);
        // Stored but unusable stays unusable. Without a table nothing changes.
        let unusable = rank::operating_point(Surface::Rerank, &lite(), Some(json!("invalid")));
        assert_eq!(rank::mapped_point(unusable, Some(map)).value, None);
        let own = rank::operating_point(Surface::Rerank, &full(), Some(json!(0.45)));
        assert_eq!(rank::mapped_point(own, None), own);
    }
}

#[test]
fn candidate_windows_depend_on_the_model_only_for_the_global_task_start() {
    for (m, global, expected) in [
        (full(), true, [24, 33, 24]),
        (full(), false, [24, 33, 24]),
        (lite(), true, [24, 16, 24]),
        (lite(), false, [24, 33, 24]),
    ] {
        assert_eq!(KINDS.map(|k| k.window(&m, global)), expected, "{}", m.model);
    }
}

#[test]
fn each_model_is_asked_and_answered_under_its_own_name() {
    let input = input();
    let answer = |m: &Model, name: &str| {
        let body = json!({"model":name,"results":[{"index":0,"relevance_score":0.9},{"index":1,"relevance_score":0.1}],
            "usage":{"total_tokens":10,"cost":0.0000002}});
        wire::decode(m, &input, &serde_json::to_vec(&body).unwrap(), None)
    };
    for (m, alias, other) in [
        (full(), "rerank-3", "rerank-3-lite"),
        (lite(), "rerank-3-lite", "rerank-3"),
    ] {
        let payload = wire::payload(&m, &input).unwrap();
        assert_eq!(payload["model"], json!(m.model));
        assert_eq!(payload["provider"]["only"], json!(["voyageai"]));
        for name in [m.model.as_str(), alias] {
            let reply = answer(&m, name).unwrap();
            assert_eq!(reply.observed_model, m.model);
            assert_eq!(reply.observed_revision, m.model_revision);
            // The adapter's reply, which the receipt keeps, is not mapped.
            assert_eq!(reply.value["scores"][0]["score"], 0.9);
        }
        for name in [
            other,
            &format!("voyageai/{other}"),
            &format!("mongodb/{alias}"),
        ] {
            assert!(answer(&m, name).is_err(), "{} answered {name}", m.model);
        }
        let mut mixed = m.clone();
        mixed.model_revision = format!("{other}.openrouter-contract.v1");
        assert!(wire::payload(&mixed, &input).is_err());
        assert!(!RerankAdapter::openrouter_voyage(None).sends(&mixed, &input));
        assert!(RerankAdapter::openrouter_voyage(None).sends(&m, &input));
        assert!(!RerankAdapter::voyage(None).sends(&m, &input));
    }
    let listed: Vec<_> = RerankAdapter::openrouter_voyage(None)
        .catalog()
        .into_iter()
        .map(|c| (c.model, c.revision))
        .collect();
    assert_eq!(
        listed,
        [full(), lite()].map(|m| (m.model, m.model_revision))
    );
}

#[test]
fn a_batch_fits_one_ordinary_request() {
    let mut record = crate::memory::domain::tests::record();
    let many = |r: &domain::Record, n: usize| scale::fits("task", std::iter::repeat_n(r, n));
    assert!(many(&record, DEFAULT_CANDIDATES));
    assert!(!many(&record, DEFAULT_CANDIDATES + 1));
    // Two bytes a letter: a full batch is over the request limit.
    record.content = "א".repeat(2000);
    assert!(many(&record, 12) && !many(&record, 18));
}

/// Assign the cheaper model; the trained one is not configured.
async fn lite_fixture(count: usize) -> Fixture {
    let f = Fixture::controlled_candidates(false, count).await;
    f.configure().await;
    sqlx::query("DELETE FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2")
        .bind(f.scope.binding_id)
        .bind(Surface::LearnedRerank.key())
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE memory_provider_assignments SET active=$3 WHERE binding_id=$1 AND surface=$2",
    )
    .bind(f.scope.binding_id)
    .bind(Surface::Rerank.key())
    .bind(json!({"state":"model","selection":local_lite()}))
    .execute(&f.pool)
    .await
    .unwrap();
    f
}

#[tokio::test]
async fn the_outcome_is_mapped_once_and_the_receipt_keeps_the_raw_scores() {
    let f = &lite_fixture(MAX_CANDIDATES + 2).await;
    let first = f.records[0].id.clone();
    f.fake.scores.lock().unwrap().insert(first.clone(), 0.62);
    let query = memory_protocol::memory::retrieval::Recall {
        query: "Synthetic deploy".into(),
        ..Default::default()
    };
    let candidates: Vec<_> = f
        .records
        .iter()
        .map(|r| (r.id.clone(), r.revision))
        .collect();
    let rank = |budget| {
        f.service.rank_bounded(
            &f.scope,
            &f.fence,
            &query,
            &candidates,
            Purpose::Recall,
            budget,
        )
    };
    let current = |outcome: rank::Outcome| async move {
        let mut a = f
            .service
            .store
            .access(&f.scope, &f.fence, "recall", false)
            .await
            .unwrap();
        f.service.current(&mut a, &outcome).await.unwrap()
    };
    let at = |outcome: &rank::Outcome| outcome.scores.iter().find(|s| s.id == first).unwrap().score;

    let outcome = rank(Budget::for_lookup(20_000, true)).await.unwrap();
    assert_eq!(outcome.scores.len(), MAX_CANDIDATES, "a project lookup");
    assert_eq!(at(&outcome), TaskStart.mapping().apply(0.62));
    assert_eq!(outcome.threshold, Some(0.75));
    assert_eq!(
        outcome.report["score_mapping"],
        TaskStart.mapping().report()
    );
    assert_eq!(
        outcome.report["threshold_source"],
        "release_reference_mem310_lite_mapped_v1"
    );
    assert_eq!(outcome.report["score_policy"], "model_reference_calibrated");
    assert_eq!(outcome.report["candidate_limit"], MAX_CANDIDATES);
    let stored: Value = sqlx::query_scalar("SELECT response FROM memory_provider_usage WHERE binding_id=$1 ORDER BY created_at DESC LIMIT 1")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    let raw = stored["scores"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == json!(first));
    assert_eq!(raw.unwrap()["score"], 0.62);
    assert!(current(outcome).await);

    for (budget, kind) in [
        (Budget::for_lookup(20_000, false), Asked),
        (Budget::OWNER_RULES, OwnerRules),
    ] {
        let outcome = rank(budget).await.unwrap();
        assert_eq!(outcome.scores.len(), DEFAULT_CANDIDATES);
        assert_eq!(at(&outcome), kind.mapping().apply(0.62));
        assert_eq!(outcome.report["score_mapping"], kind.mapping().report());
    }

    // The owner's own calibration, measured on raw scores, comes first.
    let before = rank(Budget::for_lookup(20_000, true)).await.unwrap();
    sqlx::query(
        "INSERT INTO memory_rerank_calibrations(id,binding_id,model,evidence) VALUES($1,$2,$3,$4)",
    )
    .bind(Uuid::new_v4())
    .bind(f.scope.binding_id)
    .bind(json!(local_lite()))
    .bind(json!({"metrics":{"threshold":0.6}}))
    .execute(&f.pool)
    .await
    .unwrap();
    assert!(!current(before).await, "a changed limit ends the reuse");
    let owned = rank(Budget::for_lookup(20_000, true)).await.unwrap();
    assert_eq!(owned.threshold, Some(TaskStart.mapping().apply(0.6)));
    assert_eq!(owned.report["threshold_source"], "stored_calibration");
    assert_eq!(owned.report["score_policy"], "model_calibrated");
    assert!(at(&owned) >= owned.threshold.unwrap());
    assert!(current(owned).await, "the same limit on the same scale");
}
