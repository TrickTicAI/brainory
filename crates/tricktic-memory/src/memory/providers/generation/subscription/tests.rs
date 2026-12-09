use super::*;
use memory_protocol::{
    memory::{
        jobs::{Purpose, Reference},
        ActorKind, Fence, Scope,
    },
    Uuid,
};
use std::{collections::BTreeMap, fs, os::unix::fs::PermissionsExt};

#[path = "audit/tests.rs"]
mod audit_tests;

struct Fixture {
    root: PathBuf,
    adapter: ClaudeSubscription,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        crate::memory::providers::managed::remove_fixture_tree(&self.root);
    }
}
fn model(name: &str) -> Model {
    Model {
        provider: PROVIDER.into(),
        model: name.into(),
        model_revision: REVISION.into(),
        catalog_revision: CATALOG.into(),
        capability: Capability::StructuredGeneration,
        parameters: BTreeMap::new(),
        placement: Placement::Cloud,
        endpoint: ENDPOINT.into(),
        region: "provider-global".into(),
        credential: None,
        space: None,
    }
}
fn reference() -> Reference {
    Reference {
        scope: Scope {
            tenant_id: Uuid::new_v4(),
            actor_id: Uuid::new_v4(),
            installation_id: Uuid::new_v4(),
            authority_id: Uuid::new_v4(),
            authority_epoch: 1,
            binding_id: Uuid::new_v4(),
            binding_revision: 1,
            repository_id: None,
            scope_type: "global_user".into(),
            upstream_owner_id: "fixture".into(),
            upstream_project_id: "fixture".into(),
            actor_kind: ActorKind::Owner,
            grant_revision: 1,
            capabilities: vec!["memory.manage_models".into()],
            sensitivities: vec!["normal".into()],
            read_only: false,
        },
        fence: Fence {
            policy_epochs: vec![1],
            permission_revision: 1,
            deletion_watermark: 0,
            mode: memory_protocol::memory::Mode::Learn,
            paused: false,
        },
        purpose: Purpose::Setup,
        workspace_id: None,
        observation_id: None,
        egress_revision: 0,
        sources: vec![],
    }
}
fn fixture(output: Value, extra: &str) -> Fixture {
    mode_fixture(Mode::Distill, output, extra)
}
fn mode_fixture(mode: Mode, output: Value, extra: &str) -> Fixture {
    fixture_with_effort(mode, output, extra, mode.recall_time())
}
fn fixture_with_effort(mode: Mode, output: Value, extra: &str, low_effort: bool) -> Fixture {
    let root = std::env::temp_dir().join(format!("memory-cli-test-{}", Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let executable = root.join("fake-claude");
    let body = format!(
        r#"#!/usr/bin/python3
import json, os, sys, time
if sys.argv[1:] == ['--version']:
    print('2.1.289 (Claude Code)')
    sys.exit(0)
args=sys.argv[1:]
def arg(name): return args[args.index(name)+1]
assert '--safe-mode' in args and '--no-session-persistence' in args
assert '--bare' not in args and '--remote' not in args and '--cloud' not in args
assert '--fallback-model' not in args
assert arg('--setting-sources') == '' and arg('--tools') == ''
assert json.loads(arg('--settings')) == {{'disableAllHooks':True}}
assert json.loads(arg('--mcp-config')) == {{'mcpServers':{{}}}}
assert '--strict-mcp-config' in args
assert arg('--permission-mode') == 'dontAsk' and arg('--permission-prompts') == 'none'
assert arg('--max-turns') == '{turns}' and '--max-budget-usd' not in args
if {low_effort}:
    assert args.count('--effort') == 1 and arg('--effort') == 'low'
else:
    assert '--effort' not in args
if {chooser}:
    assert '--json-schema' not in args
else:
    assert json.loads(arg('--json-schema'))['type'] == 'object'
assert os.environ['CLAUDE_CODE_OAUTH_TOKEN'] == 'sk-ant-oat01-synthetic-fixture-only'
assert os.environ['CLAUDE_CODE_MAX_OUTPUT_TOKENS'] == '{tokens}'
assert os.environ['CLAUDE_CODE_MAX_RETRIES'] == '0'
assert os.environ['CLAUDE_CODE_NONSTREAMING_TIMEOUT_RETRIES'] == '0'
assert os.environ['CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK'] == '1'
assert os.environ['CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK'] == '1'
assert os.environ['MAX_STRUCTURED_OUTPUT_RETRIES'] == '{retries}'
assert all(k not in os.environ for k in ['ANTHROPIC_API_KEY','ANTHROPIC_BASE_URL','DATABASE_URL','CLAUDECODE','OPENROUTER_API_KEY'])
assert os.getcwd() == os.environ['HOME']
assert os.environ['TMPDIR'] == os.getcwd() and os.environ['CLAUDE_CODE_TMPDIR'] == os.getcwd()
assert os.environ['CLAUDE_CONFIG_DIR'].startswith(os.getcwd()+'/')
evidence=json.load(sys.stdin)
assert isinstance(evidence,dict)
{extra}
print({quoted})
"#,
        turns = match mode {
            Mode::BoundedRecall => 2,
            Mode::TaskStartChoice => 1,
            _ => 5,
        },
        low_effort = if low_effort { "True" } else { "False" },
        chooser = if mode == Mode::TaskStartChoice {
            "True"
        } else {
            "False"
        },
        tokens = if mode.recall_time() {
            1024
        } else if mode == Mode::Distill {
            8192
        } else {
            4096
        },
        retries = if mode.recall_time() { 0 } else { 3 },
        quoted = serde_json::to_string(&output.to_string()).unwrap()
    );
    fs::write(&executable, body).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    executable_ready(&executable);
    let adapter = ClaudeSubscription::new(executable, root.clone()).unwrap();
    Fixture { root, adapter }
}
/// A test thread forking at the moment this file was written can hold it
/// open for writing until its child execs, so exec fails with "text file
/// busy" (ETXTBSY) under parallel tests. Wait until it can be executed.
fn executable_ready(path: &std::path::Path) {
    for _ in 0..1000 {
        match std::process::Command::new(path).arg("--version").output() {
            Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) => {
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(e) => panic!("fake CLI did not start: {e}"),
            Ok(_) => return,
        }
    }
    panic!("fake CLI stayed busy");
}
fn reply(mode: Mode, m: &Model) -> Value {
    let output = if mode == Mode::PromotionAudit {
        json!({"results":{"candidate_1":{"approved":false,"score":0,"reason":"Not established"}}})
    } else {
        fake_output(&synthetic(mode))
    };
    json!({"type":"result","subtype":"success","is_error":false,"modelUsage":{m.model.clone():{}},
        "structured_output":output,"total_cost_usd":0.01})
}
#[tokio::test]
async fn selected_roles_use_subscription_isolation_and_strict_results() {
    let reference = reference();
    let p = Permit {
        reference: &reference,
        effect_id: Uuid::new_v4(),
        internal: true,
    };
    let token = Material(b"sk-ant-oat01-synthetic-fixture-only".to_vec());
    // Any offered model may serve either role (EX-32); only the live test of
    // every mode in the role decides.
    for (mode, name) in Mode::ALL
        .into_iter()
        .flat_map(|mode| [(mode, HAIKU), (mode, SONNET)])
    {
        let m = model(name);
        let f = mode_fixture(mode, reply(mode, &m), "");
        let output = f
            .adapter
            .call(&p, &m, Some(&token), &synthetic(mode))
            .await
            .unwrap();
        assert_eq!(output.observed_model, m.model);
        assert_eq!(output.cost, Cost::Estimated { microusd: 10_000 });
        response(&synthetic(mode), &output.value).unwrap();
        assert_eq!(fs::read_dir(&f.root).unwrap().count(), 1); // executable only; private home removed
    }
}
#[tokio::test]
async fn haiku_55_distill_uses_low_effort_with_the_existing_token_limit() {
    let reference = reference();
    let permit = Permit {
        reference: &reference,
        effect_id: Uuid::new_v4(),
        internal: true,
    };
    let token = Material(b"sk-ant-oat01-synthetic-fixture-only".to_vec());
    let model = model("claude-haiku-5-5");
    for (mode, low_effort) in [(Mode::Distill, true), (Mode::Quality, false)] {
        let fixture = fixture_with_effort(mode, reply(mode, &model), "", low_effort);
        let response = fixture
            .adapter
            .call(&permit, &model, Some(&token), &synthetic(mode))
            .await
            .unwrap();
        assert_eq!(response.observed_model, model.model);
    }
}
#[tokio::test]
async fn bounded_recall_uses_low_effort_two_turns_and_no_schema_retries() {
    // EX-158 measured two sequential researcher calls inside the deadline at low effort.
    let reference = reference();
    let p = Permit {
        reference: &reference,
        effect_id: Uuid::new_v4(),
        internal: true,
    };
    let token = Material(b"sk-ant-oat01-synthetic-fixture-only".to_vec());
    let m = model(SONNET);
    let f = mode_fixture(Mode::BoundedRecall, reply(Mode::BoundedRecall, &m), "");
    let input = synthetic(Mode::BoundedRecall);
    let output = f.adapter.call(&p, &m, Some(&token), &input).await.unwrap();
    response(&input, &output.value).unwrap();
}
#[tokio::test]
async fn chooser_subscription_completes_in_one_low_effort_turn() {
    let reference = reference();
    let permit = Permit {
        reference: &reference,
        effect_id: Uuid::new_v4(),
        internal: true,
    };
    let model = model("claude-haiku-5-5");
    let token = Material(b"sk-ant-oat01-synthetic-fixture-only".to_vec());
    let input = synthetic(Mode::TaskStartChoice);
    let result = json!({"type":"result","subtype":"success","is_error":false,
        "modelUsage":{model.model.clone():{}}, "result":r#"{"use":["n1"]}"#});
    let f = mode_fixture(
        Mode::TaskStartChoice,
        result,
        "assert evidence['records'][0]['id'] == 'n1'",
    );
    let reply = f
        .adapter
        .call(&permit, &model, Some(&token), &input)
        .await
        .unwrap();
    assert_eq!(reply.value["output"], json!({"use":["setup"]}));
    response(&input, &reply.value).unwrap();
}

#[tokio::test]
async fn missing_api_key_unoffered_model_and_version_do_not_dispatch() {
    let m = model(HAIKU);
    let f = fixture(
        reply(Mode::Distill, &m),
        "raise AssertionError('must not dispatch')",
    );
    let reference = reference();
    let p = Permit {
        reference: &reference,
        effect_id: Uuid::new_v4(),
        internal: true,
    };
    for c in [None, Some(Material(b"sk-ant-api03-synthetic".to_vec()))] {
        assert!(matches!(
            f.adapter
                .call(&p, &m, c.as_ref(), &synthetic(Mode::Distill))
                .await,
            Err(Failure::Credentials)
        ));
    }
    let token = Material(b"sk-ant-oat01-synthetic-fixture-only".to_vec());
    assert!(matches!(
        f.adapter
            .call(
                &p,
                &model("claude-not-offered"),
                Some(&token),
                &synthetic(Mode::Distill)
            )
            .await,
        Err(Failure::Unavailable)
    ));
    let script = fs::read_to_string(&f.adapter.executable)
        .unwrap()
        .replace("2.1.289 (Claude Code)", "invalid (Claude Code)");
    fs::write(&f.adapter.executable, script).unwrap();
    assert!(matches!(
        f.adapter
            .call(&p, &m, Some(&token), &synthetic(Mode::Distill))
            .await,
        Err(Failure::Unavailable)
    ));
    // No price and no dollar budget is involved: every offered model sends,
    // and there is no cost to estimate.
    assert!(f.adapter.sends(&m, &synthetic(Mode::Distill)));
    assert!(f
        .adapter
        .sends(&model("claude-opus-5-5"), &synthetic(Mode::Distill)));
    assert_eq!(f.adapter.estimate(&m, &synthetic(Mode::Distill)), None);
    assert!(f.adapter.flat_rate(&m));
    assert_eq!(f.adapter.catalog().len(), MODELS.len());
}
#[test]
fn rejected_model_partial_cloud_receipt_bad_schema_and_errors_never_complete() {
    let m = model(HAIKU);
    let input = synthetic(Mode::Distill);
    let valid = reply(Mode::Distill, &m);
    for (key, v) in [
        ("type", json!("enqueue")),
        ("subtype", json!("error_max_turns")),
        ("is_error", json!(true)),
        ("modelUsage", json!({SONNET:{}})),
        ("structured_output", json!({"facts":[],"unknown":true})),
    ] {
        let mut bad = valid.clone();
        bad[key] = v;
        assert!(
            ClaudeSubscription::decode(&m, &input, &serde_json::to_vec(&bad).unwrap()).is_err()
        );
    }
    assert!(
        ClaudeSubscription::decode(&m, &input, br#"{"ok":true,"session_id":"synthetic"}"#).is_err()
    );
}
#[tokio::test]
async fn timeout_and_cancellation_kill_only_the_owned_process_and_remove_home() {
    for cancel in [false, true] {
        let m = model(HAIKU);
        let mut f = fixture(reply(Mode::Distill, &m), "time.sleep(30)");
        f.adapter.timeout = Duration::from_millis(100);
        let r = request(&synthetic(Mode::Distill)).unwrap();
        let operation = process::run(
            &f.adapter,
            &m,
            &r,
            "sk-ant-oat01-synthetic-fixture-only",
            b"{}",
        );
        if cancel {
            assert!(tokio::time::timeout(Duration::from_millis(50), operation)
                .await
                .is_err());
        } else {
            assert!(matches!(operation.await, Err(Failure::Unknown)));
        }
        assert_eq!(fs::read_dir(&f.root).unwrap().count(), 1);
    }
}
#[tokio::test]
async fn oversize_output_and_nonzero_exit_are_uncertain_without_retry() {
    for (extra, unparseable) in [
        ("print('x'*70000); sys.exit(0)", false),
        ("sys.exit(1)", true),
    ] {
        let m = model(HAIKU);
        let f = fixture(reply(Mode::Distill, &m), extra);
        let reference = reference();
        let p = Permit {
            reference: &reference,
            effect_id: Uuid::new_v4(),
            internal: true,
        };
        let token = Material(b"sk-ant-oat01-synthetic-fixture-only".to_vec());
        let result = f
            .adapter
            .call(&p, &m, Some(&token), &synthetic(Mode::Distill))
            .await;
        if unparseable {
            assert!(matches!(result, Err(Failure::Reported(r)) if r == report::unparseable()));
        } else {
            assert!(matches!(result, Err(Failure::Unknown)));
        }
    }
}
fn failed(fields: Value) -> Value {
    let mut v = json!({"type":"result","is_error":true,"num_turns":2,"total_cost_usd":0,
        "modelUsage":{},"session_id":"synthetic","result":"Synthetic secret-adjacent result text.",
        "errors":["Synthetic error text that must never be recorded."]});
    for (k, x) in fields.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}
#[test]
fn cli_error_results_map_to_specific_content_free_failures() {
    let cases = [
        (
            json!({"subtype":"error_max_structured_output_retries","terminal_reason":"structured_output_retry_exhausted"}),
            Class::InvalidOutput,
        ),
        (
            json!({"subtype":"error_max_turns","terminal_reason":"max_turns"}),
            Class::InvalidOutput,
        ),
        (
            json!({"subtype":"error_max_budget_usd","terminal_reason":"budget_exhausted"}),
            Class::Quota,
        ),
        (
            json!({"subtype":"success","terminal_reason":"api_error","api_error_status":401}),
            Class::Credentials,
        ),
        (
            json!({"subtype":"success","terminal_reason":"api_error","api_error":"org_disabled_credential"}),
            Class::Credentials,
        ),
        (
            json!({"subtype":"success","terminal_reason":"api_error","api_error_status":429}),
            Class::Quota,
        ),
        (
            json!({"subtype":"success","terminal_reason":"api_error","api_error_status":529}),
            Class::Unavailable,
        ),
        (
            json!({"subtype":"success","terminal_reason":"api_error","api_error":"max_output_tokens"}),
            Class::InvalidOutput,
        ),
        (
            json!({"subtype":"success","terminal_reason":"prompt_too_long"}),
            Class::Rejected,
        ),
        (
            json!({"subtype":"error_during_execution","terminal_reason":"turn_setup_failed"}),
            Class::Unavailable,
        ),
        (
            json!({"subtype":"error_during_execution","terminal_reason":"model_error"}),
            Class::Unknown,
        ),
        (
            json!({"subtype":"error_from_a_future_cli","terminal_reason":"something_new","api_error":"new_kind"}),
            Class::Unknown,
        ),
    ];
    for (fields, class) in cases {
        let bytes = serde_json::to_vec(&failed(fields.clone())).unwrap();
        let r = report::result(&bytes);
        assert_eq!(r.class, class, "{fields}");
        let recorded = serde_json::to_string(&r).unwrap();
        assert!(!recorded.contains("Synthetic"), "{recorded}");
        assert!(recorded.len() < 512);
    }
    let r = report::result(&serde_json::to_vec(&failed(json!({"subtype":"error_from_a_future_cli","terminal_reason":"something_new","api_error":"new_kind","api_error_status":503}))).unwrap());
    assert_eq!(
        (r.subtype, r.terminal_reason, r.api_error, r.api_status),
        ("other", Some("other"), Some("other"), Some(503))
    );
    assert_eq!(report::result(b"not json").subtype, "unparseable");
    assert_eq!(
        report::result(br#"{"type":"enqueue"}"#).subtype,
        "not_result"
    );
}
#[test]
fn refused_successful_results_report_the_local_check() {
    let m = model(HAIKU);
    let input = synthetic(Mode::Distill);
    let mut substituted = reply(Mode::Distill, &m);
    substituted["modelUsage"] = json!({HAIKU:{}, SONNET:{}});
    let r = ClaudeSubscription::decode(&m, &input, &serde_json::to_vec(&substituted).unwrap())
        .err()
        .unwrap();
    assert_eq!(
        (r.class, r.check, r.subtype),
        (Class::Unknown, Some("model_usage"), "success")
    );
    let mut malformed = reply(Mode::Distill, &m);
    malformed["structured_output"] = json!({"facts":"not a list"});
    let r = ClaudeSubscription::decode(&m, &input, &serde_json::to_vec(&malformed).unwrap())
        .err()
        .unwrap();
    assert_eq!((r.class, r.check), (Class::InvalidOutput, Some("schema")));
}
#[tokio::test]
async fn nonzero_exit_reports_the_cli_result_without_its_text() {
    let m = model(SONNET);
    let result = failed(
        json!({"subtype":"error_max_structured_output_retries","terminal_reason":"structured_output_retry_exhausted"}),
    );
    let f = mode_fixture(
        Mode::Quality,
        result.clone(),
        &format!(
            "print({}); sys.exit(1)",
            serde_json::to_string(&result.to_string()).unwrap()
        ),
    );
    let reference = reference();
    let p = Permit {
        reference: &reference,
        effect_id: Uuid::new_v4(),
        internal: true,
    };
    let token = Material(b"sk-ant-oat01-synthetic-fixture-only".to_vec());
    let Err(Failure::Reported(r)) = f
        .adapter
        .call(&p, &m, Some(&token), &synthetic(Mode::Quality))
        .await
    else {
        panic!("expected a reported failure");
    };
    assert_eq!(
        serde_json::to_value(r).unwrap(),
        json!({"class":"invalid_output","subtype":"error_max_structured_output_retries",
            "terminal_reason":"structured_output_retry_exhausted","api_error":null,
            "api_status":null,"check":null})
    );
}

#[tokio::test]
async fn mem159_untyped_api_error_survives_the_real_cli_adapter_without_text() {
    for exit in [0, 1] {
        let m = model(SONNET);
        let value = failed(json!({"subtype":"success","terminal_reason":"api_error",
            "result":"API Error: 400 synthetic-private-body"}));
        let f = mode_fixture(
            Mode::Quality,
            value.clone(),
            &format!(
                "print({}); sys.exit({exit})",
                serde_json::to_string(&value.to_string()).unwrap()
            ),
        );
        let reference = reference();
        let p = Permit {
            reference: &reference,
            effect_id: Uuid::new_v4(),
            internal: true,
        };
        let token = Material(b"sk-ant-oat01-synthetic-fixture-only".to_vec());
        let Err(Failure::Reported(report)) = f
            .adapter
            .call(&p, &m, Some(&token), &synthetic(Mode::Quality))
            .await
        else {
            panic!("expected the CLI API failure");
        };
        assert_eq!(
            (report.class, report.check),
            (Class::Unknown, Some("cli_http_400"))
        );
        assert!(!serde_json::to_string(&report)
            .unwrap()
            .contains("synthetic-private-body"));
        // The adapter's temporary home (including any raw CLI output) is gone.
        assert_eq!(fs::read_dir(&f.root).unwrap().count(), 1);
    }
}

#[tokio::test]
async fn managed_claude_qualifies_structured_output_before_using_a_candidate() {
    let (pool, _db) = crate::db::scratch::ScratchDatabase::migrated("managedclaude").await;
    for accepted in [true, false] {
        let reference = reference();
        let user: Uuid = sqlx::query_scalar(
            "INSERT INTO users(display_name) VALUES('managed adapter fixture') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)")
            .bind(reference.scope.authority_id).bind(reference.scope.installation_id).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'managed-adapter-fixture')")
            .bind(reference.scope.tenant_id).bind(user).bind(reference.scope.authority_id).execute(&pool).await.unwrap();
        let m = model(HAIKU);
        let mut output = reply(Mode::Distill, &m);
        if !accepted {
            output["structured_output"] = json!({"unexpected":true});
        }
        let mut f = fixture(output, "with open(os.path.join(os.path.dirname(os.getcwd()), 'calls'), 'a') as f: f.write('run\\n')");
        let script = fs::read_to_string(&f.adapter.executable).unwrap().replace("args=sys.argv[1:]", "if '--help' in sys.argv:\n    print('--json-schema --output-format --tools --strict-mcp-config --safe-mode --no-session-persistence')\n    sys.exit(0)\nargs=sys.argv[1:]");
        let manager = crate::memory::providers::managed::Manager::fixture(
            f.root.join("managed"),
            pool.clone(),
            "2.1.289",
            script.into_bytes(),
        );
        f.adapter = ClaudeSubscription::managed(manager.clone(), f.root.clone()).unwrap();
        let permit = Permit {
            reference: &reference,
            effect_id: Uuid::new_v4(),
            internal: true,
        };
        let token = Material(b"sk-ant-oat01-synthetic-fixture-only".to_vec());
        // Research cannot qualify a managed candidate as a hidden extra call.
        // An ordinary setup request below still performs that qualification.
        assert!(matches!(
            f.adapter
                .call(&permit, &m, Some(&token), &synthetic(Mode::BoundedRecall))
                .await,
            Err(Failure::Unavailable)
        ));
        assert!(!manager.scratch().join("calls").exists());
        let result = f
            .adapter
            .call(&permit, &m, Some(&token), &synthetic(Mode::Distill))
            .await;
        assert_eq!(result.is_ok(), accepted);
        let status = manager
            .status(
                reference.scope.tenant_id,
                crate::memory::providers::managed::Tool::Claude,
            )
            .await
            .unwrap();
        assert_eq!(status.in_use.is_some(), accepted);
        assert_eq!(status.refused, !accepted);
        let calls = fs::read_to_string(manager.scratch().join("calls")).unwrap();
        assert_eq!(calls.lines().count(), if accepted { 2 } else { 1 });
    }
}

#[test]
fn promotion_audit_schema_failures_are_specific_and_content_free() {
    let m = model(HAIKU);
    let input = synthetic(Mode::PromotionAudit);
    let good = reply(Mode::PromotionAudit, &m);
    assert!(ClaudeSubscription::decode(&m, &input, &serde_json::to_vec(&good).unwrap()).is_ok());
    let valid = fake_output(&input)["results"][0].clone();
    let mut wrong_id = valid.clone();
    wrong_id["id"] = json!("private-synthetic-id");
    let mut secret = valid.clone();
    secret["reason"] = json!("Authorization: Bearer synthetic_long_credential_example");
    let cases = [
        (json!({"results":null}), "audit_output_shape"),
        (json!({"results":[]}), "audit_candidate_ids"),
        (json!({"results":[wrong_id]}), "audit_candidate_ids"),
        (
            json!({"results":[valid.clone(),valid]}),
            "audit_duplicate_ids",
        ),
        (json!({"results":[secret]}), "audit_secret_signal"),
    ];
    for (output, check) in cases {
        // Canonical validation remains strict after transport slot mapping.
        assert!(response(&input, &json!({"output":output})).is_err());
        let r = report::check(
            b"{}",
            Class::InvalidOutput,
            validate::audit_failure(&input, &output),
        );
        assert_eq!((r.class, r.check), (Class::InvalidOutput, Some(check)));
        let recorded = serde_json::to_string(&r).unwrap();
        assert!(!recorded.contains("private-synthetic"));
        assert!(!recorded.contains("Bearer"));
        assert!(!recorded.contains("results"));
    }
}
