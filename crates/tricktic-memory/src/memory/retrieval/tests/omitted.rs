//! EX-295: a delivery names what it left out, and asks nothing more for it.
use super::*;

fn ranked(id: String) -> Ranked {
    Ranked {
        id,
        revision: 1,
        candidate: false,
        lexical: 0.0,
        semantic: None,
        rerank: None,
        score: 0.0,
    }
}

#[tokio::test]
async fn a_delivery_asks_the_same_with_no_and_with_200_omitted_candidates() {
    let f = empty_fixture_with_pool(statements::pool().await).await;
    let items = (0..203)
        .map(|n| {
            let mut v = version(f.record.clone());
            v.record.id = format!("mem_{n:03}");
            v.record.lineage_id = Uuid::new_v4();
            v.record.title = format!("synthetic fact {n}");
            v.sources[0].id = format!("source-{n}");
            v
        })
        .collect::<Vec<_>>();
    for page in items.chunks(50) {
        import(&f, page.to_vec()).await.unwrap();
    }
    let q = query();
    let deliver = |omitted: usize| {
        let (f, q) = (&f, &q);
        async move {
            let mut a = f.retrieval.gate(&f.scope, &f.fence).await.unwrap();
            let (model_space, _, _, configuration_revision) =
                f.retrieval.config(&mut a).await.unwrap();
            let result = SelectionResult {
                corrections: vec![],
                selected: (0..3).map(|n| ranked(format!("mem_{n:03}"))).collect(),
                omitted: (3..3 + omitted)
                    .map(|n| ranked(format!("mem_{n:03}")))
                    .collect(),
                semantic: false,
                degradation: None,
                reranking: None,
                automatic_gate: None,
                deliberate_evidence: None,
                jev: None,
                searched: None,
                snapshot: Snapshot {
                    scope: f.scope.clone(),
                    query_digest: replay::query_digest(q).unwrap(),
                    configuration_revision,
                    source_revision: a.snapshot,
                    build: BUILD.into(),
                    model_space,
                    policy: f.fence.clone(),
                },
            };
            let work = f
                .retrieval
                .deliver(a, q, result, false, false, Purpose::Recall);
            let (reply, asked) = statements::during(work).await;
            (reply.unwrap(), asked)
        }
    };
    let (none, few) = deliver(0).await;
    let (all, many) = deliver(200).await;
    // Both are real deliveries of the same three memories.
    assert_eq!(none["items"].as_array().unwrap().len(), 3);
    assert_eq!(all["items"].as_array().unwrap().len(), 3);
    let named = |v: &Value| v.to_string().matches("below_relevance_threshold").count();
    assert_eq!((named(&none), named(&all)), (0, 200));
    println!("delivery: {} and {} statements", few.len(), many.len());
    assert!(few.len() > 3, "{few:?}");
    assert_eq!(few, many);
}
