use super::*;
use crate::memory::{
    domain::{self, Applicability, Record, Source, Version, FIXTURE_SCHEMA, SOURCE_REVISION},
    jobs::{
        self,
        registry::{Descriptor, Failure, Handler, PurposeClass, Step},
    },
    ports::Permit,
    providers::credentials::{Custody, Material},
    store::items::{fixture::FixturePage, AuthoritySelection},
};
use memory_protocol::{
    memory::{
        jobs::{Purpose, Reference, SourceRef, Submission, VERSION},
        ActorKind, Dispatch, DispatchReply, Fence, Scope, ADAPTER_VERSION,
    },
    Uuid,
};
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicUsize, Ordering},
};
mod background_fallback;
mod composition;
mod controls;
mod fixture;
mod live;
mod sources;
mod transport;
mod vendors;
mod worker;

#[test]
fn formation_wire_is_strict_nullable_and_legacy_compatible() {
    let request = Request::new(Mode::Distill, json!({}));
    let fact = json!({"title":"Decision","content":"Use isolated checkouts.","summary":"","tags":[],"kind":"semantic"});
    validate::output(&request, &json!({"facts":[fact.clone()]})).unwrap();
    let mut structured = fact;
    structured["knowledge"] = json!({"version":"memory.formation.v1","category":"decision","state":"accepted",
        "subject":"Studio worktree rule","claim":"Use isolated checkouts.","reasons":["Preserve canonical main."],
        "alternatives":[],"conditions":["task development"],"exceptions":[],"steps":[],
        "evidence":[{"source_id":"source","quote":"Use isolated checkouts."}]});
    validate::output(&request, &json!({"facts":[structured.clone()]})).unwrap();
    for category in ["decision", "cause_effect", "procedure", "fact"] {
        for state in ["accepted", "proposed", "supported", "uncertain"] {
            let mut candidate = structured.clone();
            candidate["knowledge"]["category"] = json!(category);
            candidate["knowledge"]["state"] = json!(state);
            candidate["knowledge"]["steps"] = json!(["Create isolated checkout"]);
            let valid = serde_json::from_value::<memory_protocol::memory::formation::Knowledge>(
                candidate["knowledge"].clone(),
            )
            .unwrap()
            .valid();
            assert_eq!(
                validate::output(&request, &json!({"facts":[candidate]})).is_ok(),
                valid,
                "{category}/{state}"
            );
        }
    }
    structured["knowledge"]["invented_authority"] = json!(true);
    assert!(validate::output(&request, &json!({"facts":[structured.clone()]})).is_err());
    structured["knowledge"] = Value::Null;
    validate::output(&request, &json!({"facts":[structured.clone()]})).unwrap();
    structured["unrecognized"] = json!(true);
    assert!(validate::output(&request, &json!({"facts":[structured]})).is_err());
    assert!(validate::output(&request, &json!("invalid JSON shape")).is_err());
    let schema = schemas::schema(Mode::Distill);
    let fact_schema = &schema["properties"]["facts"]["items"];
    assert_eq!(
        fact_schema["required"].as_array().unwrap().len(),
        fact_schema["properties"].as_object().unwrap().len()
    );
}

/// EX-228: the Judge may say whose words a lesson is and give one of three
/// reasons not to save it. Both are optional; nothing else is accepted.
#[test]
fn quality_votes_take_owner_words_and_three_rejection_reasons() {
    let request = Request::new(
        Mode::Quality,
        json!({"candidates":[{"id":"fact-0","title":"t","content":"c"}],"source_evidence":{}}),
    );
    let vote = |extra: Value| {
        let mut v = json!({"id":"fact-0","score":0.4,"reason":"new_lesson: kept"});
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        validate::output(&request, &json!({"results":[v]}))
    };
    vote(json!({})).unwrap();
    vote(json!({"owner_words":true,"rejection":""})).unwrap();
    for reason in ["already_known", "not_lasting", "not_supported"] {
        vote(json!({"owner_words":false,"rejection":reason})).unwrap();
    }
    assert!(vote(json!({"rejection":"low_score"})).is_err());
    assert!(vote(json!({"owner_words":"yes"})).is_err());
    assert!(vote(json!({"invented":true})).is_err());
    let mut missing = json!({"id":"fact-0","score":0.4});
    assert!(validate::output(&request, &json!({"results":[missing.clone()]})).is_err());
    missing["reason"] = json!("new_lesson: kept");
    validate::output(&request, &json!({"results":[missing]})).unwrap();
    // Other modes keep their exact fields.
    let correction = Request::new(Mode::Correction, json!({"candidates":[{"id":"fact"}]}));
    assert!(validate::output(
        &correction,
        &json!({"results":[{"id":"fact","score":0.0,"reason":"unrelated: no","relationship":"unrelated","owner_words":true}]})
    )
    .is_err());
}

#[test]
fn owner_correction_numbers_are_requested_and_legacy_responses_still_validate() {
    let request = Request::new(Mode::Distill, json!({}));
    let schema = schemas::schema(Mode::Distill);
    let item = &schema["properties"]["owner_corrections"]["items"];
    assert!(item["required"]
        .as_array()
        .unwrap()
        .contains(&json!("message")));
    let mut response = json!({"facts":[],"owner_corrections":[{
        "prefix":"Use teal labels.", "focus":"Use teal labels.", "subject":"labels",
        "replaces":false, "lifetime":"enduring"
    }]});
    validate::output(&request, &response).unwrap();
    response["owner_corrections"][0]["message"] = json!("1");
    validate::output(&request, &response).unwrap();
    for bad in [json!(1), json!("1234567"), Value::Null] {
        response["owner_corrections"][0]["message"] = bad;
        assert!(validate::output(&request, &response).is_err());
    }
}
