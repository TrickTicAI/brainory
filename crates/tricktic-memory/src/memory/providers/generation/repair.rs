//! EX-270: keep a Writer's answer when only its shape is wrong.
//!
//! In the week to 16 December 2026, 177 Writer calls failed as
//! `invalid_output`: 174 billed exactly the 4,096-token output ceiling and
//! were cut off mid-answer (the vendor reports `max_tokens`), and 3 finished
//! below it but broke a local limit the vendor grammar does not enforce
//! (Anthropic drops `maxLength`, `maxItems`, `minimum` and `maximum`). Every
//! retry of the same part was cut off again, so 18 of 19 failed consolidation
//! jobs lost the whole session part after five calls.
//!
//! Repair never calls a model and never touches an answer that already
//! validates. A cut-off answer keeps the facts that were completed before the
//! cut. Prose is never shortened: a missing qualification could reverse the
//! meaning. An invalid knowledge formation is cleared to its null
//! value; a fact that is empty, still malformed or carries a secret signal is
//! dropped on its own instead of failing every other fact. What
//! cannot be repaired stays invalid and the job's existing retry applies.
use super::*;

/// Writer modes whose answer is a list of independent facts.
pub(super) fn applies(mode: Mode) -> bool {
    matches!(mode, Mode::Distill | Mode::Guidance | Mode::Reflection)
}

/// The facts a cut-off `{"facts":[...` answer completed before the cut.
/// `None` when no fact was complete.
pub(super) fn salvage(text: &str) -> Option<Value> {
    // A stop at the ceiling just after the closing brace is a whole answer.
    if let Ok(whole @ Value::Object(_)) = serde_json::from_str::<Value>(text.trim()) {
        return Some(whole);
    }
    let text = text.trim_start();
    let rest = text.strip_prefix('{')?.trim_start();
    let rest = rest.strip_prefix("\"facts\"")?.trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let mut rest = rest.strip_prefix('[')?;
    let mut facts = Vec::new();
    loop {
        rest = rest.trim_start();
        if facts.is_empty() {
            if rest.starts_with(']') {
                break;
            }
        } else if let Some(next) = rest.strip_prefix(',') {
            rest = next.trim_start();
        } else {
            break; // `]` (a whole answer) or the cut itself.
        }
        let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        match stream.next() {
            Some(Ok(fact @ Value::Object(_))) => {
                let used = stream.byte_offset();
                facts.push(fact);
                rest = &rest[used..];
            }
            _ => break, // A fact the cut interrupted is never kept.
        }
    }
    (!facts.is_empty()).then(|| json!({ "facts": facts }))
}

/// Fit an invalid Writer answer to the mode schema. Returns the repaired
/// answer only when it then validates; a valid answer is returned unchanged.
pub(super) fn fit(r: &Request, output: &Value) -> Option<Value> {
    if validate::output(r, output).is_ok() {
        return Some(output.clone());
    }
    if !applies(r.mode) {
        return None;
    }
    let schema = schemas::schema(r.mode);
    let fact_schema = &schema["properties"]["facts"]["items"];
    let max_facts = schema["properties"]["facts"]["maxItems"].as_u64()? as usize;
    let facts = output.get("facts")?.as_array()?;
    let mut kept = Vec::new();
    for fact in facts {
        if validate::secret(fact) {
            continue;
        }
        let mut fact = fact.clone();
        if let Some(object) = fact.as_object_mut() {
            let fields = &fact_schema["properties"];
            object.retain(|key, _| fields.get(key).is_some());
            if let Some(tags) = object.get_mut("tags").and_then(Value::as_array_mut) {
                tags.retain(|tag| validate::check(&fields["tags"]["items"], tag).is_ok());
                tags.truncate(fields["tags"]["maxItems"].as_u64()? as usize);
            }
            // Old producers may omit the nullable knowledge field.
            object.entry("knowledge").or_insert(Value::Null);
        }
        if validate::check(fact_schema, &fact).is_err() && !fact["knowledge"].is_null() {
            // An illegal formation (say an accepted cause_effect) is never
            // published; the plain lesson keeps the nullable field empty.
            fact["knowledge"] = Value::Null;
        }
        let empty = ["title", "content"]
            .iter()
            .any(|k| fact[k].as_str().is_none_or(|s| s.trim().is_empty()));
        if empty || validate::check(fact_schema, &fact).is_err() {
            continue;
        }
        kept.push(fact);
        if kept.len() == max_facts {
            break;
        }
    }
    let repaired = json!({ "facts": kept });
    validate::output(r, &repaired).is_ok().then_some(repaired)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn writer(mode: Mode) -> Request {
        request(&synthetic(mode)).expect("synthetic request")
    }

    fn fact(n: usize) -> Value {
        json!({"title":format!("Lesson {n}"),"content":format!("Synthetic lesson number {n}."),
            "summary":"Synthetic.","tags":["synthetic"],"kind":"semantic","knowledge":null})
    }

    fn answer(facts: &[Value]) -> String {
        serde_json::to_string(&json!({ "facts": facts })).unwrap()
    }

    #[test]
    fn a_clean_answer_is_returned_unchanged() {
        let r = writer(Mode::Distill);
        let clean = json!({"facts":[fact(1),fact(2)]});
        assert_eq!(fit(&r, &clean), Some(clean));
        let empty = json!({"facts":[]});
        assert_eq!(fit(&r, &empty), Some(empty));
    }

    /// Defect class 1 (174 of 177 calls): the answer stops at the output
    /// ceiling in the middle of a fact.
    #[test]
    fn a_cut_off_answer_keeps_every_completed_fact() {
        let whole = answer(&[fact(1), fact(2), fact(3)]);
        // Only the closing brace is missing: every fact is complete.
        assert_eq!(
            salvage(&whole[..whole.len() - 1]),
            Some(json!({"facts":[fact(1),fact(2),fact(3)]}))
        );
        for cut in [
            whole.len() - 5,
            whole.len() - 20,
            whole.find("Lesson 3").unwrap(),
        ] {
            let salvaged = salvage(&whole[..cut]).expect("two complete facts");
            assert_eq!(salvaged, json!({"facts":[fact(1),fact(2)]}), "cut at {cut}");
            assert!(validate::output(&writer(Mode::Distill), &salvaged).is_ok());
        }
        // Cut inside a string that holds a bracket, a brace and a comma.
        let mut tricky = fact(2);
        tricky["content"] = json!("Use {\"a\": [1, 2]}, then } and ] in prose.");
        let whole = answer(&[fact(1), tricky.clone(), fact(3)]);
        let at = whole.find("then }").unwrap();
        assert_eq!(salvage(&whole[..at]), Some(json!({"facts":[fact(1)]})));
        assert_eq!(
            salvage(&whole[..whole.len() - 2]),
            Some(json!({"facts":[fact(1),tricky,fact(3)]}))
        );
        // Whitespace the model may put between tokens.
        let spaced = "{ \"facts\" : [\n  {\"title\":\"Lesson 1\",\"content\":\"Synthetic lesson number 1.\",\"summary\":\"Synthetic.\",\"tags\":[\"synthetic\"],\"kind\":\"semantic\",\"knowledge\":null} ,\n  {\"title\":\"Les";
        assert_eq!(salvage(spaced), Some(json!({"facts":[fact(1)]})));
    }

    #[test]
    fn a_cut_before_any_complete_fact_salvages_nothing() {
        let whole = answer(&[fact(1)]);
        for cut in [0, 1, 9, 12, whole.len() / 2] {
            assert_eq!(salvage(&whole[..cut]), None, "cut at {cut}");
        }
        assert_eq!(salvage("{\"facts\":[]}"), Some(json!({"facts":[]})));
        assert_eq!(salvage("not json"), None);
        assert_eq!(salvage("{\"other\":[{\"title\":\"x\"}]"), None);
        assert_eq!(salvage("{\"facts\":[1,"), None);
    }

    /// Defect class 2 (3 of 177 calls): a finished answer over a limit the
    /// vendor grammar does not enforce.
    #[test]
    fn a_cut_answer_never_shortens_a_completed_claim_or_its_qualifiers() {
        let r = writer(Mode::Distill);
        for (field, max) in [("title", 220), ("summary", 2_000), ("content", 20_000)] {
            let mut long = fact(1);
            long[field] = json!(format!("{} unless explicitly refused.", "é".repeat(max)));
            let text = answer(&[long, fact(2), fact(3)]);
            let partial = salvage(&text[..text.find("Lesson 3").unwrap()]).unwrap();
            assert_eq!(fit(&r, &partial), Some(json!({"facts":[fact(2)]})));
        }
        let mut formed = fact(1);
        formed["knowledge"] = json!({"version":"memory.formation.v1","subject":"s","claim":"c",
            "reasons":[],"alternatives":[],"conditions":[],"exceptions":[],"steps":[],
            "evidence":[{"source_id":"src","quote":"q".repeat(2_400)}],
            "category":"fact","state":"supported"});
        let mut tagged = fact(2);
        tagged["tags"] = json!(["synthetic", "x".repeat(61)]);
        let fixed = fit(&r, &json!({"facts":[formed,tagged]})).unwrap();
        assert_eq!(fixed, json!({"facts":[fact(1),fact(2)]}));
    }

    #[test]
    fn only_the_broken_fact_is_dropped() {
        let r = writer(Mode::Distill);
        let mut blank = fact(2);
        blank["title"] = json!("   ");
        let mut no_content = fact(3);
        no_content.as_object_mut().unwrap().remove("content");
        let mut wrong_kind = fact(4);
        wrong_kind["kind"] = json!("episodic");
        let mut secret = fact(5);
        secret["content"] = json!(format!("Token ghp_{}", "A1b2".repeat(9)));
        assert!(validate::secret(&secret), "fixture carries a secret signal");
        let mut extra = fact(6);
        extra["confidence"] = json!(0.9);
        let mut old = fact(7);
        old.as_object_mut().unwrap().remove("knowledge");
        let broken = json!({"facts":[fact(1),blank,no_content,wrong_kind,secret,extra,old]});
        assert!(validate::output(&r, &broken).is_err());
        let fixed = fit(&r, &broken).expect("repairable");
        assert_eq!(fixed, json!({"facts":[fact(1),fact(6),fact(7)]}));
    }

    #[test]
    fn an_illegal_formation_is_cleared_and_the_lesson_kept() {
        let r = writer(Mode::Distill);
        let mut illegal = fact(1);
        illegal["knowledge"] = json!({"version":"memory.formation.v1","subject":"s","claim":"c",
            "reasons":[],"alternatives":[],"conditions":[],"exceptions":[],"steps":[],"evidence":[],
            "category":"cause_effect","state":"accepted"});
        let fixed = fit(&r, &json!({"facts":[illegal]})).expect("repairable");
        assert_eq!(fixed, json!({"facts":[fact(1)]}));
    }

    #[test]
    fn unrepairable_answers_stay_invalid() {
        let r = writer(Mode::Distill);
        assert_eq!(fit(&r, &Value::Null), None);
        assert_eq!(fit(&r, &json!({"facts":"none"})), None);
        assert_eq!(fit(&r, &json!({"lessons":[fact(1)]})), None);
        // Other modes are never repaired.
        let usefulness = writer(Mode::Usefulness);
        assert_eq!(
            fit(
                &usefulness,
                &json!({"verdict":"positive","score":-1,"reason":"x"})
            ),
            None
        );
    }

    #[test]
    fn reflection_and_guidance_use_their_own_limits() {
        let reflection = writer(Mode::Reflection);
        let fixed = fit(
            &reflection,
            &json!({"facts":[fact(1),fact(2),fact(3),fact(4)]}),
        )
        .unwrap();
        assert_eq!(fixed["facts"].as_array().unwrap().len(), 3);
        let guidance = writer(Mode::Guidance);
        let mut long = fact(1);
        long["title"] = json!("t".repeat(400));
        let fixed = fit(&guidance, &json!({"facts":[long]})).unwrap();
        assert_eq!(fixed, json!({"facts":[]}));
    }
}
