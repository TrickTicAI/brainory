//! EX-309: who sees a paid provider's refusals, from when, and until when.
use super::*;
use crate::{
    db::scratch::ScratchDatabase,
    memory::{
        quality::Quality,
        retrieval::tests::{empty_fixture_with_pool, events::leg, Fixture},
    },
};
use memory_protocol::{memory::jobs::Purpose, Uuid};

const EMBEDDING: (&str, &str) = ("memory.embedding", "openrouter-voyage");
const RERANK: (&str, &str) = ("memory.rerank", "openrouter-voyage-rerank");

struct Site {
    /// The database's clock at the start. Every call is this long before it.
    start: OffsetDateTime,
    f: Fixture,
    global: Scope,
    _scratch: ScratchDatabase,
}
impl Site {
    async fn new() -> Self {
        let (pool, scratch) = ScratchDatabase::migrated("refusals").await;
        let f = empty_fixture_with_pool(pool).await;
        let global = leg(&f, true, f.scope.actor_id).await;
        for (surface, provider) in [EMBEDDING, RERANK] {
            sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active) VALUES($1,$2,jsonb_build_object('state','model','selection',jsonb_build_object('provider',$3::text,'placement','cloud')))")
                .bind(f.scope.binding_id).bind(surface).bind(provider).execute(&f.pool).await.unwrap();
        }
        let start = sqlx::query_scalar("SELECT date_trunc('second',now())")
            .fetch_one(&f.pool)
            .await
            .unwrap();
        Self {
            start,
            f,
            global,
            _scratch: scratch,
        }
    }
    /// A finished lookup call, this many seconds ago.
    async fn call(&self, (surface, provider): (&str, &str), ago: i64, failure: Option<Value>) {
        self.sent(surface, provider, ago, failure, 1, "recall")
            .await;
    }
    async fn sent(
        &self,
        surface: &str,
        provider: &str,
        ago: i64,
        failure: Option<Value>,
        attempts: i32,
        purpose: &str,
    ) {
        sqlx::query("INSERT INTO memory_provider_usage(id,tenant_id,binding_id,actor_id,surface,assignment_revision,assignment,state,purpose,attempts,requests_reserved,reserved_microusd,lineages,incarnations,expires_at,created_at,failure)
            VALUES($1,$2,$3,$4,$5,1,jsonb_build_object('provider',$6::text),$7,$11,$8,1,0,'{}','{}',now(),$9,$10)")
            .bind(Uuid::new_v4()).bind(self.f.scope.tenant_id).bind(self.f.scope.binding_id).bind(self.f.scope.actor_id)
            .bind(surface).bind(provider).bind(if failure.is_some() {"failed"} else {"succeeded"}).bind(attempts)
            .bind(self.at(ago)).bind(failure).bind(purpose)
            .execute(&self.f.pool).await.unwrap();
    }
    fn at(&self, ago: i64) -> OffsetDateTime {
        self.start - time::Duration::seconds(ago)
    }
    async fn refusing(&self) -> Value {
        self.health(&self.f.scope).await["components"]["providers"]["refusing"].clone()
    }
    async fn health(&self, scope: &Scope) -> Value {
        Health::new(self.f.store.clone())
            .health(scope, &self.f.fence, true)
            .await
            .unwrap()
    }
    async fn warned(&self) -> bool {
        self.health(&self.f.scope).await["components"]["providers"]["status"] == "degraded"
    }
}
fn http(class: &str, status: u16) -> Option<Value> {
    Some(json!({"class":class,"subtype":"http_error","api_status":status}))
}
fn reasons(health: &Value) -> Vec<&Value> {
    health["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["component"] == "providers" || r["component"] == "quality")
        .collect()
}

#[tokio::test]
async fn one_incident_is_shown_everywhere_until_the_next_successful_call() {
    let s = Site::new().await;
    s.call(EMBEDDING, 7200, None).await;
    s.call(RERANK, 7200, None).await;
    for ago in [600, 500, 400, 10] {
        s.call(EMBEDDING, ago, http("quota", 402)).await;
        s.call(RERANK, ago - 5, http("quota", 402)).await;
    }
    // Whichever memory the owner has open, there is one reason with the facts.
    for scope in [&s.f.scope, &s.global] {
        let health = s.health(scope).await;
        assert_eq!(health["state"], "degraded");
        let shown = reasons(&health);
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert_eq!(shown[0]["code"], "memory_provider_refused");
        let text = shown[0]["message"].as_str().unwrap();
        for part in [
            "OpenRouter refuses every call to find memories by meaning and to put the best match first.",
            "credit there is used up",
            "Saving still works",
            "Add credit at OpenRouter.",
        ] {
            assert!(text.contains(part), "{text}");
        }
        let refusing = &health["components"]["providers"]["refusing"];
        assert_eq!(refusing.as_array().unwrap().len(), 1);
        assert_eq!(refusing[0]["steps"], json!(["embedding", "rerank"]));
        assert_eq!(refusing[0]["cause"], "credit");
        assert_eq!(refusing[0]["api_status"], 402);
        // Re-ranking was first refused 5 seconds after embedding: both since then.
        assert_eq!(refusing[0]["since"], formatted(s.at(595)));
    }
    s.call(EMBEDDING, 0, None).await;
    let health = s.health(&s.f.scope).await;
    let left = &health["components"]["providers"]["refusing"][0]["steps"];
    assert_eq!(left, &json!(["rerank"]));
    s.call(RERANK, 0, None).await;
    assert!(!s.warned().await);
}

#[tokio::test]
async fn a_long_incident_keeps_its_beginning() {
    let s = Site::new().await;
    s.call(EMBEDDING, 90_000, None).await;
    for hour in 0..24 {
        s.call(EMBEDDING, 86_400 - hour * 3600, http("credentials", 401))
            .await;
    }
    let health = s.health(&s.f.scope).await;
    let first = &health["components"]["providers"]["refusing"][0];
    assert_eq!(first["cause"], "key");
    assert_eq!(first["since"], formatted(s.at(86_400)));
}

/// The project may still name a provider that no lookup has called for a day.
#[tokio::test]
async fn an_unused_provider_does_not_keep_its_alarm() {
    let s = Site::new().await;
    let refused = |ago| s.call(EMBEDDING, ago, http("quota", 402));
    for ago in [200_000, 190_000, 85_000] {
        refused(ago).await;
    }
    assert!(s.warned().await);
    sqlx::query("UPDATE memory_provider_usage SET created_at=created_at-interval '1 hour'")
        .execute(&s.f.pool)
        .await
        .unwrap();
    assert!(!s.warned().await);
    // The next refused call shows that nothing has changed since then.
    refused(0).await;
    let health = s.health(&s.f.scope).await;
    let first = &health["components"]["providers"]["refusing"][0];
    assert_eq!(first["since"], formatted(s.at(203_600)));
}

#[tokio::test]
async fn nothing_is_raised_without_a_lasting_refusal_by_a_provider_in_use() {
    let s = Site::new().await;
    // One refusal, then three within a moment.
    s.call(EMBEDDING, 900, http("quota", 429)).await;
    assert!(!s.warned().await);
    s.call(EMBEDDING, 890, None).await;
    for ago in [300, 299, 298] {
        s.call(EMBEDDING, ago, http("quota", 429)).await;
    }
    assert!(!s.warned().await);
    s.call(EMBEDDING, 290, None).await;
    // This service refused, or the provider was slow, away or answered badly.
    for ago in [280, 200, 100, 1] {
        s.sent(
            RERANK.0,
            RERANK.1,
            ago,
            Some(json!({"class":"quota"})),
            0,
            "recall",
        )
        .await;
        s.sent(RERANK.0, RERANK.1, ago, http("quota", 402), 0, "recall")
            .await;
        s.call(RERANK, ago, Some(json!({"class":"timeout","limit_ms":900})))
            .await;
        s.call(RERANK, ago, http("unavailable", 503)).await;
        s.call(RERANK, ago, http("rejected", 400)).await;
        // A provider that no memory uses any more.
        s.sent(
            RERANK.0,
            "former-provider",
            ago,
            http("quota", 402),
            1,
            "recall",
        )
        .await;
    }
    assert!(!s.warned().await);
}

/// Which purposes are calls in use. A new one does not compile here before
/// somebody has decided, and then has to be the same in the migration's list.
fn in_use(purpose: &Purpose) -> bool {
    match purpose {
        Purpose::Recall | Purpose::Learning | Purpose::Replay | Purpose::Management => true,
        // Tries a key or a model that is not installed yet.
        Purpose::Setup => false,
    }
}
const PURPOSES: [Purpose; 5] = [
    Purpose::Recall,
    Purpose::Learning,
    Purpose::Replay,
    Purpose::Setup,
    Purpose::Management,
];

/// EX-309 review: three failed tests of a new key reported an outage, and one
/// test that passed ended a real one.
#[tokio::test]
async fn only_calls_in_use_begin_or_end_an_incident() {
    // The list above has every purpose there is: serde names them all.
    let unknown = serde_json::from_value::<Purpose>(json!("no such purpose"));
    let known = unknown.unwrap_err().to_string().matches('`').count() / 2 - 1;
    assert_eq!(known, PURPOSES.len());
    for purpose in PURPOSES {
        let s = Site::new().await;
        let name = serde_json::to_value(&purpose).unwrap();
        let name = name.as_str().unwrap();
        let (surface, provider) = EMBEDDING;
        for ago in [900, 800, 700] {
            s.sent(surface, provider, ago, http("credentials", 401), 1, name)
                .await;
        }
        assert_eq!(s.warned().await, in_use(&purpose), "{name} refused");
        for ago in [600, 500, 400] {
            s.call(EMBEDDING, ago, http("quota", 402)).await;
        }
        assert!(s.warned().await);
        s.sent(surface, provider, 300, None, 1, name).await;
        assert_eq!(s.warned().await, !in_use(&purpose), "{name} succeeded");
    }
}

/// Nobody pays for a re-ranker on the owner's own server.
#[tokio::test]
async fn a_self_hosted_provider_is_not_a_paid_one() {
    let s = Site::new().await;
    let own = ("memory.rerank", "tei-rerank");
    sqlx::query("UPDATE memory_provider_assignments SET active=jsonb_build_object('state','model','selection',jsonb_build_object('provider',$1::text,'placement','self_hosted')) WHERE surface=$2")
        .bind(own.1).bind(own.0).execute(&s.f.pool).await.unwrap();
    for ago in [600, 400, 200] {
        s.call(own, ago, http("credentials", 401)).await;
    }
    assert!(!s.warned().await);
}

#[tokio::test]
async fn going_back_to_a_provider_does_not_bring_back_its_old_incident() {
    let s = Site::new().await;
    for ago in [900, 800, 600] {
        s.call(EMBEDDING, ago, http("quota", 402)).await;
    }
    assert!(s.warned().await);
    let choose = |binding: Uuid, ago| {
        sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active,active_checked_at) VALUES($1,$2,jsonb_build_object('state','model','selection',jsonb_build_object('provider',$3::text,'placement','cloud')),$4) ON CONFLICT(binding_id,surface) DO UPDATE SET active_checked_at=excluded.active_checked_at")
            .bind(binding).bind(EMBEDDING.0).bind(EMBEDDING.1).bind(s.at(ago)).execute(&s.f.pool)
    };
    choose(s.f.scope.binding_id, 500).await.unwrap();
    assert!(!s.warned().await);
    for ago in [400, 300, 200] {
        s.call(EMBEDDING, ago, http("quota", 402)).await;
    }
    assert_eq!(s.refusing().await[0]["since"], formatted(s.at(400)));
    // Another memory never stopped using it: then the incident is not over.
    choose(s.global.binding_id, 5000).await.unwrap();
    assert_eq!(s.refusing().await[0]["since"], formatted(s.at(900)));
}

/// EX-309 review: the second cause was dropped, so a rejected key was hidden
/// behind the advice to wait.
#[tokio::test]
async fn two_causes_at_one_provider_are_two_entries() {
    let s = Site::new().await;
    for ago in [900, 800, 700] {
        s.call(EMBEDDING, ago, http("quota", 429)).await;
        s.call(RERANK, ago - 50, http("credentials", 401)).await;
    }
    let health = s.health(&s.f.scope).await;
    let refusing = &health["components"]["providers"]["refusing"];
    let facts = |n: usize| {
        let r = &refusing[n];
        json!([r["steps"], r["cause"], r["api_status"], r["since"]])
    };
    let expected = [
        json!([["embedding"], "limit", 429, formatted(s.at(900))]),
        json!([["rerank"], "key", 401, formatted(s.at(850))]),
    ];
    assert_eq!([facts(0), facts(1)], expected);
    assert_eq!(refusing.as_array().unwrap().len(), 2);
    let text = reasons(&health)[0]["message"].as_str().unwrap();
    for part in [
        "Raise the limit at OpenRouter",
        "Connect a working OpenRouter key",
    ] {
        assert!(text.contains(part), "{text}");
    }
}

/// Every entry names its own step, cause and remedy, and claims no more.
#[test]
fn the_words_are_true_for_each_combination() {
    let at = OffsetDateTime::UNIX_EPOCH;
    let row = |(surface, provider): (&str, &str), status| {
        (surface.to_string(), provider.to_string(), at, status)
    };
    let voyage = ("memory.rerank", "voyage-rerank");
    for (rows, says, never) in [
        (
            vec![row(EMBEDDING, 402)],
            vec![
                "OpenRouter refuses every call to find memories by meaning.",
                "only match words",
                "Add credit at OpenRouter.",
            ],
            "best match",
        ),
        (
            vec![row(RERANK, 403)],
            vec![
                "OpenRouter refuses every call to put the best match first.",
                "not always first",
                "Connect a working OpenRouter key under Models.",
            ],
            "match words",
        ),
        (
            vec![row(RERANK, 401), row(EMBEDDING, 403)],
            vec![
                "to find memories by meaning and to put the best match first.",
                "only match words",
                "not always first",
                "does not accept your key",
            ],
            "credit",
        ),
        (
            vec![row(EMBEDDING, 402), row(voyage, 402)],
            vec![
                "Add credit at OpenRouter.",
                "Voyage refuses every call to put the best match first.",
                "Add credit at Voyage.",
            ],
            "key",
        ),
    ] {
        let refusals = refusals::incidents(rows);
        let text = refusals::message(&refusals);
        for part in says {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(!text.contains(never), "{never}: {text}");
        // The pages put the same words together from the component.
        let c = refusals::component(&refusals);
        let mut page = String::new();
        for r in c["refusing"].as_array().unwrap() {
            let word = |key: &str| r[key].as_str().unwrap();
            page += &format!(
                "{}. This began {}: {}. {} ",
                word("what"),
                word("since"),
                word("why"),
                word("then")
            );
        }
        assert_eq!(page + c["note"].as_str().unwrap(), text);
    }
}

/// EX-309 review: an entry began with the first refusal of any step or provider
/// name in it, so it claimed refusals of calls that still succeeded, and one step
/// under two provider names read as both steps.
#[test]
fn each_entry_begins_when_all_its_calls_were_refused() {
    const NOON: i64 = 12 * 3600;
    const EMB: &[&str] = &["embedding"];
    const RANK: &[&str] = &["rerank"];
    const BOTH: &[&str] = &["embedding", "rerank"];
    let plain = ("memory.embedding", "openrouter");
    let voyage = ("memory.rerank", "voyage-rerank");
    let at = |seconds: i64| OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(seconds);
    let (two, five_past_two) = (NOON + 7200, NOON + 7500);
    // Name, rows (call, start, status), entries (provider, steps, start, cause).
    let cases = [
        (
            "a: re-ranking still succeeded until 14:05",
            vec![(EMBEDDING, NOON, 402), (RERANK, five_past_two, 402)],
            vec![
                ("OpenRouter", EMB, NOON, "credit"),
                ("OpenRouter", RANK, five_past_two, "credit"),
            ],
        ),
        (
            "b: one step under two provider names",
            vec![(plain, NOON, 402), (EMBEDDING, two, 402)],
            vec![("OpenRouter", EMB, two, "credit")],
        ),
        (
            "b, and re-ranking refused soon after the later start",
            vec![
                (plain, NOON, 402),
                (EMBEDDING, two, 402),
                (RERANK, five_past_two, 402),
            ],
            vec![("OpenRouter", BOTH, five_past_two, "credit")],
        ),
        (
            "b, and re-ranking refused soon after the earlier start",
            vec![
                (plain, NOON, 402),
                (EMBEDDING, two, 402),
                (RERANK, NOON + 300, 402),
            ],
            vec![
                ("OpenRouter", RANK, NOON + 300, "credit"),
                ("OpenRouter", EMB, two, "credit"),
            ],
        ),
        (
            "a second apart",
            vec![(EMBEDDING, NOON, 402), (RERANK, NOON + 1, 402)],
            vec![("OpenRouter", BOTH, NOON + 1, "credit")],
        ),
        (
            "exactly 10 minutes apart",
            vec![(EMBEDDING, NOON + 600, 429), (RERANK, NOON, 429)],
            vec![("OpenRouter", BOTH, NOON + 600, "limit")],
        ),
        (
            "just over 10 minutes apart",
            vec![(EMBEDDING, NOON + 601, 429), (RERANK, NOON, 429)],
            vec![
                ("OpenRouter", RANK, NOON, "limit"),
                ("OpenRouter", EMB, NOON + 601, "limit"),
            ],
        ),
        (
            "two statuses of one cause at the same time",
            vec![(EMBEDDING, NOON, 401), (RERANK, NOON, 403)],
            vec![("OpenRouter", BOTH, NOON, "key")],
        ),
        (
            "different causes",
            vec![(EMBEDDING, NOON, 402), (RERANK, NOON, 401)],
            vec![
                ("OpenRouter", EMB, NOON, "credit"),
                ("OpenRouter", RANK, NOON, "key"),
            ],
        ),
        (
            "two providers",
            vec![(EMBEDDING, NOON, 402), (voyage, NOON, 402)],
            vec![
                ("OpenRouter", EMB, NOON, "credit"),
                ("Voyage", RANK, NOON, "credit"),
            ],
        ),
    ];
    let mut wrong = vec![];
    for (name, calls, entries) in cases {
        let expected: Vec<Value> = entries
            .iter()
            .map(|(provider, steps, since, cause)| {
                json!([provider, steps, formatted(at(*since)), cause])
            })
            .collect();
        let mut seen: Option<Value> = None;
        // Both directions from each start: every order of up to three rows.
        for turn in 0..calls.len() * 2 {
            let mut rows: Vec<refusals::Row> = calls
                .iter()
                .map(|((surface, provider), since, status)| {
                    (
                        surface.to_string(),
                        provider.to_string(),
                        at(*since),
                        *status,
                    )
                })
                .collect();
            if turn >= rows.len() {
                rows.reverse();
            }
            rows.rotate_left(turn % calls.len());
            let refusals = refusals::incidents(rows);
            let component = refusals::component(&refusals);
            let facts: Vec<Value> = component["refusing"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| json!([r["provider"], r["steps"], r["since"], r["cause"]]))
                .collect();
            if facts != expected {
                wrong.push(format!("{name}, order {turn}: {}", json!(facts)));
            }
            if *seen.get_or_insert_with(|| component.clone()) != component {
                wrong.push(format!("{name}, order {turn}: depends on the order"));
            }
            let text = refusals::message(&refusals);
            for (provider, steps, since, _) in &entries {
                let calls = match *steps {
                    EMB => "find memories by meaning",
                    RANK => "put the best match first",
                    _ => "find memories by meaning and to put the best match first",
                };
                let says = format!(
                    "{provider} refuses every call to {calls}. This began {}:",
                    formatted(at(*since))
                );
                if !text.contains(&says) {
                    wrong.push(format!("{name}, order {turn}: no \"{says}\" in: {text}"));
                }
            }
            if text.matches("This began").count() != entries.len() {
                wrong.push(format!("{name}, order {turn}: entries in: {text}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// EX-309 review: a stored alarm deadlocked with another sweep, and after a
/// rollback the previous release would have shown it for good.
#[tokio::test]
async fn an_incident_leaves_nothing_behind() {
    let s = Site::new().await;
    for ago in [900, 800, 600] {
        s.call(EMBEDDING, ago, http("quota", 402)).await;
    }
    assert!(s.warned().await);
    Quality::refresh_managed_cli_alarms(s.f.store.context())
        .await
        .unwrap();
    let stored: Vec<String> =
        sqlx::query_scalar("SELECT code FROM memory_quality_alarms WHERE active")
            .fetch_all(&s.f.pool)
            .await
            .unwrap();
    assert_eq!(stored, [] as [&str; 0]);
}
