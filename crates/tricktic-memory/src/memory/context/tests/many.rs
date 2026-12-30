//! EX-295: a briefing with really 5 and really 30 memories. Its text is the one
//! that the code before wrote (commit bc6a19f4, `fixtures/briefing-mem295.json`),
//! and it asks the same number of statements for both.
use super::*;
use crate::memory::retrieval::tests::statements;

async fn memories(f: &Fixture, amount: usize) {
    let records = (0..amount)
        .map(|n| {
            let mut r = f.record.clone();
            r.id = format!("mem_many_{n:02}");
            r.lineage_id = Uuid::new_v4();
            r.title = format!("Fixture context note {n:02}");
            r.summary = format!("Kiln {n:02} of the fixture context");
            r.content = format!("Fixture context: kiln {n:02} fires at {} degrees.", 900 + n);
            r
        })
        .collect();
    f.import(records).await;
}

/// The text without what is new in every run: ids, the clock and how old a
/// memory is (its relevance).
fn text(pack: &TaskContextPack) -> Value {
    fn clean(v: &mut Value) {
        match v {
            Value::Object(o) => {
                for key in [
                    "generated_at",
                    "relevance_score",
                    "elapsed_ms",
                    "latency_ms",
                ] {
                    if o.contains_key(key) {
                        o.insert(key.into(), json!("*"));
                    }
                }
                o.values_mut().for_each(clean);
            }
            Value::Array(a) => a.iter_mut().for_each(clean),
            Value::String(s) => {
                let hex = |c: char| c.is_ascii_hexdigit() || c == '-';
                let mut out = String::new();
                let mut rest = s.as_str();
                while let Some(c) = rest.chars().next() {
                    let run = rest.find(|c: char| !hex(c)).unwrap_or(rest.len());
                    if run >= 32 {
                        out.push('#');
                        rest = &rest[run..];
                    } else {
                        let step = run.max(c.len_utf8());
                        out.push_str(&rest[..step]);
                        rest = &rest[step..];
                    }
                }
                *s = out;
            }
            _ => (),
        }
    }
    let mut value = json!(pack);
    clean(&mut value);
    value
}

async fn requests(f: &Fixture) -> [(&'static str, ComposeRequest); 2] {
    let mut plain = f.request();
    plain.max_tokens = 16000;
    let mut integrated = integrated::request(f).await;
    integrated.subject = plain.subject.clone();
    integrated.max_tokens = 16000;
    integrated.recall_composition.as_mut().unwrap().max_bytes = 16000;
    [("plain", plain), ("integrated", integrated)]
}

#[tokio::test]
async fn a_briefing_of_5_and_of_30_memories_reads_as_before_with_the_same_statements() {
    let mut texts = serde_json::Map::new();
    let mut counts = std::collections::BTreeMap::<_, Vec<_>>::new();
    for amount in [5, 30] {
        let f = fixture_with_pool(statements::pool().await).await;
        memories(&f, amount).await;
        for (name, q) in requests(&f).await {
            let (pack, asked) =
                statements::during(f.context.compose(&f.scope, &f.fence, name, q)).await;
            let pack = pack.unwrap();
            let refs: i64 = sqlx::query_scalar(
                "SELECT count(DISTINCT s->>'id') FROM memory_context_packs p,jsonb_array_elements(p.sources) s
                 WHERE p.pack_id=$1 AND s->>'family'='items'",
            )
            .bind(&pack.pack_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
            // A task start offers only what its automatic gate lets through.
            if name == "plain" {
                assert_eq!(refs, amount as i64, "the briefing rests on all of them");
            }
            eprintln!("{name}, {amount}: {refs} memories");
            texts.insert(format!("{name}, {amount}"), text(&pack));
            counts.entry(name).or_default().push(asked);
        }
    }
    for (name, asked) in &counts {
        eprintln!(
            "{name}: {} and {} statements",
            asked[0].len(),
            asked[1].len()
        );
    }
    let found = serde_json::to_string_pretty(&texts).unwrap() + "\n";
    if let Some(path) = std::env::var_os("MEM295_BRIEFING") {
        std::fs::write(path, &found).unwrap();
        return;
    }
    assert!(
        found == include_str!("fixtures/briefing-mem295.json"),
        "{found}"
    );
    for (name, asked) in counts {
        assert_eq!(asked[0], asked[1], "{name}");
        // The other kind also counts the start of a task and its A/B test.
        if name == "plain" {
            assert!(asked[1].len() <= 60, "{:#?}", asked[1]);
        }
    }
}
