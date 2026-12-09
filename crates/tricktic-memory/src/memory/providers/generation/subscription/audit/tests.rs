use super::*;

fn audit_input(count: usize) -> Value {
    json!(Request::new(
        Mode::PromotionAudit,
        json!({
            "candidates":(0..count).map(|i| json!({
                // Deliberately overlap a wire slot name; mapping must be one pass.
                "id":if i == 0 { "candidate_10".to_owned() } else { format!("original-memory-{i}") },
                "title":format!("Synthetic fact {i}"),"content":"Synthetic private evidence",
                "revision":7
            })).collect::<Vec<_>>(),
            "counterexamples":[{"id":"counterexample-only","content":"Synthetic counterexample"}]
        })
    ))
}

#[test]
fn promotion_audit_reproduces_schema_success_followed_by_id_rejection() {
    let input = audit_input(2);
    let mut wrong = fake_output(&input);
    wrong["results"][0]["id"] = json!("counterexample-only");
    // This was considered structured success by the CLI's generic schema.
    validate::check(&schemas::schema(Mode::PromotionAudit), &wrong).unwrap();
    assert!(response(&input, &json!({"output":wrong})).is_err());
    assert_eq!(
        validate::audit_failure(&input, &wrong),
        "audit_candidate_ids"
    );
    let (schema, _) = audit::input(&request(&input).unwrap()).unwrap();
    assert!(validate::check(&schema, &wrong).is_err());
}

#[tokio::test]
async fn promotion_audit_cli_requires_every_slot_and_maps_by_key_without_id_disclosure() {
    for count in [1, 2, 10] {
        let input = audit_input(count);
        let m = model(HAIKU);
        let f = mode_fixture(
            Mode::PromotionAudit,
            reply(Mode::PromotionAudit, &m),
            r#"
schema=json.loads(arg('--json-schema'))
slots=['candidate_'+str(i+1) for i in range(len(evidence['candidates']))]
assert schema['properties']['results']['type'] == 'object'
assert set(schema['properties']['results']['required']) == set(slots)
assert not schema['properties']['results']['additionalProperties']
assert [c['id'] for c in evidence['candidates']] == slots
assert all(c['revision'] == 7 and c['content'] == 'Synthetic private evidence' for c in evidence['candidates'])
assert evidence['counterexamples'][0]['id'] == 'counterexample-only'
assert all('original-memory-' not in a and 'Synthetic private evidence' not in a and 'counterexample-only' not in a for a in args)
for s in slots:
    v=schema['properties']['results']['properties'][s]
    assert set(v['required']) == {'approved','score','reason'}
    assert 'id' not in v['properties'] and not v['additionalProperties']
assert 'results is an object' in arg('--system-prompt')
verdicts={s:{'approved':i%2==0,'score':(i+1)/10,'reason':'verdict for '+s} for i,s in reversed(list(enumerate(slots)))}
print(json.dumps({'type':'result','subtype':'success','is_error':False,'modelUsage':{arg('--model'):{}},'structured_output':{'results':verdicts}}))
sys.exit(0)
"#,
        );
        let reference = reference();
        let permit = Permit {
            reference: &reference,
            effect_id: Uuid::new_v4(),
            internal: true,
        };
        let token = Material(b"sk-ant-oat01-synthetic-fixture-only".to_vec());
        let result = f
            .adapter
            .call(&permit, &m, Some(&token), &input)
            .await
            .unwrap();
        response(&input, &result.value).unwrap();
        let output = result.value["output"]["results"].as_array().unwrap();
        assert_eq!(output.len(), count);
        for (i, verdict) in output.iter().enumerate() {
            assert_eq!(verdict["id"], input["evidence"]["candidates"][i]["id"]);
            assert_eq!(verdict["score"], json!((i + 1) as f64 / 10.0));
            assert_eq!(
                verdict["reason"],
                json!(format!("verdict for candidate_{}", i + 1))
            );
            assert_eq!(verdict["approved"], json!(i % 2 == 0));
        }
        assert_eq!(fs::read_dir(&f.root).unwrap().count(), 1);
    }
}

#[test]
fn promotion_audit_bad_slots_fail_closed() {
    let input = audit_input(2);
    let m = model(HAIKU);
    let verdict = json!({"approved":false,"score":0,"reason":"Insufficient evidence"});
    let valid = json!({"results":{"candidate_1":verdict,"candidate_2":verdict}});
    let mut missing = valid.clone();
    missing["results"]
        .as_object_mut()
        .unwrap()
        .remove("candidate_2");
    let mut extra = valid.clone();
    extra["results"]["counterexample-only"] = verdict.clone();
    let mut substituted = missing.clone();
    substituted["results"]["original-memory-1"] = verdict.clone();
    let mut malformed = valid.clone();
    malformed["results"]["candidate_2"]["approved"] = json!("false");
    let mut unexpected = valid.clone();
    unexpected["results"]["candidate_1"]["id"] = json!("original-memory-1");
    let mut secret = valid.clone();
    secret["results"]["candidate_2"]["reason"] =
        json!("Authorization: Bearer synthetic_long_credential_example");
    for (output, check) in [
        (missing, "audit_candidate_ids"),
        (extra, "audit_candidate_ids"),
        (substituted, "audit_candidate_ids"),
        (malformed, "audit_output_shape"),
        (unexpected, "audit_output_shape"),
        (secret, "audit_secret_signal"),
        (fake_output(&input), "audit_output_shape"),
    ] {
        let mut envelope = reply(Mode::PromotionAudit, &m);
        envelope["structured_output"] = output;
        // Exercise the output boundary directly: process startup and version
        // probing are unrelated to malformed audit slots. Transport/no-retry
        // behavior has its own fake-process tests.
        let Err(report) =
            ClaudeSubscription::decode(&m, &input, &serde_json::to_vec(&envelope).unwrap())
        else {
            panic!("invalid audit must not complete: {check}");
        };
        assert_eq!(
            (report.class, report.check),
            (Class::InvalidOutput, Some(check))
        );
        let receipt = serde_json::to_string(&report).unwrap();
        assert!(!receipt.contains("candidate_1"));
        assert!(!receipt.contains("original-memory-"));
        assert!(!receipt.contains("Bearer"));
    }
}

#[test]
fn promotion_audit_duplicate_wire_keys_never_become_a_single_verdict() {
    let m = model(HAIKU);
    let input = synthetic(Mode::PromotionAudit);
    let original = serde_json::to_string(&reply(Mode::PromotionAudit, &m)).unwrap();
    for bytes in [
        original.replace("\"candidate_1\":", "\"candidate_1\":{},\"candidate_1\":"),
        original.replace("\"approved\":false", "\"approved\":true,\"approved\":false"),
        original.replace(
            "\"structured_output\":",
            "\"structured_output\":{},\"structured_output\":",
        ),
    ] {
        let report = ClaudeSubscription::decode(&m, &input, bytes.as_bytes())
            .err()
            .unwrap();
        assert_eq!(
            (report.class, report.check),
            (Class::InvalidOutput, Some("audit_duplicate_ids"))
        );
    }
}
