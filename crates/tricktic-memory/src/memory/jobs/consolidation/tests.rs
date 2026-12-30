use super::*;
use fixture::*;
use std::sync::atomic::Ordering;
mod audit_alarms;
mod background;
mod components;
mod contradiction;
mod embedding;
mod fences;
mod fixture;
mod formation;
mod formation_replay;
mod learning;
mod lifecycle;
mod model_replay;
mod owner_corrections;
mod partial;
mod recovery;
mod retry;
mod settle;
mod source_limit;
mod workflow;

#[test]
fn empty_is_valid_and_bad_or_secret_schemas_fail_closed() {
    assert!(wire::facts(json!({"output":{"facts":[]}}))
        .unwrap()
        .0
        .is_empty());
    // An answer that is not a list of facts is refused as a whole.
    for value in [
        json!({"output":{}}),
        json!({"output":{"facts":"bad"}}),
        json!({"output":{"facts":[fixture::fact()],"extra":1}}),
        json!({"output":{"facts":vec![fixture::fact(); 33]}}),
    ] {
        assert!(wire::facts(value).is_err());
    }
    // EX-183: a fact that fails a check (empty, secret) is dropped and counted;
    // it is never kept, and it no longer takes the other facts with it.
    for bad in [
        json!({"title":"x","content":""}),
        json!({"title":"x","content":"Authorization: Bearer synthetic_long_credential_example"}),
    ] {
        let (kept, dropped) = wire::facts(json!({"output":{"facts":[bad]}})).unwrap();
        assert!(kept.is_empty());
        assert_eq!(dropped, 1);
    }
    assert!(wire::quality(json!({"output":{"verdict":"approve","score":1.1}})).is_err());
}

#[test]
fn writer_answer_is_read_fact_by_fact() {
    let long = "x".repeat(8193);
    let answer = json!({"output":{"facts":[
        fixture::fact_with("Kept synthetic lesson", "Keep this synthetic lesson."),
        fixture::fact_with("Too long", &long),
        {"title":"Not a fact","content":"x","unknown_field":true},
        fixture::fact_with("Second kept lesson", "Also keep this one."),
        fixture::fact_with("Third kept lesson", "And this one."),
        fixture::fact_with("Fourth valid lesson", "Kept too since EX-202."),
    ]}});
    let (kept, dropped) = wire::facts(answer).unwrap();
    assert_eq!(
        kept.iter().map(|f| f.title.as_str()).collect::<Vec<_>>(),
        [
            "Kept synthetic lesson",
            "Second kept lesson",
            "Third kept lesson",
            "Fourth valid lesson"
        ]
    );
    assert_eq!(dropped, 2);
    let check = |title: &str, content: &str| {
        wire::problem(&serde_json::from_value(fixture::fact_with(title, content)).unwrap())
    };
    assert_eq!(check("", "x"), Some("title"));
    assert_eq!(check("x", &long), Some("content"));
    assert_eq!(
        check("x", "token ghp_0123456789abcdefABCDEF"),
        Some("secret")
    );
    assert_eq!(check("Fine", "Fine content."), None);
}
