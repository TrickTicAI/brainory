//! EX-33: Codex subscription through a fake executable and a disposable
//! database. No test starts the real CLI, a real login or a provider call.
use super::*;
use crate::memory::providers::{
    credentials::CODEX_SUBSCRIPTION,
    generation::{self, CodexSubscription, CODEX_PROVIDER},
};
use adapters::{Adapter, Class, Failure};
use memory_protocol::memory::{
    jobs::{Purpose, Reference},
    providers::{generation::Mode as Generation, roles::Role},
    settings as api,
};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

const LOGIN: &str = "/settings/codex-login";
const DISTILL: &str = "/settings/model-surfaces/memory.distill";
const MODEL: &str = "gpt-6-sol";
/// Stands in for the pinned CLI. It refuses any run that is not isolated the
/// way the adapter promises, and takes its behavior from the control folder.
const FAKE: &str = r#"#!/usr/bin/python3
import glob, json, os, sys, time
R = __ROOT__
args = sys.argv[1:]
if '/managed/probe-' in os.environ.get('HOME', ''):
    assert 'OPENAI_API_KEY' not in os.environ and 'CLAUDE_CODE_OAUTH_TOKEN' not in os.environ
    if '--version' in args: print('codex-cli 0.160.0')
    elif '--help' in args: print('--output-schema --json --ephemeral --sandbox --ignore-user-config --ignore-rules')
    elif 'features' in args:
        for i, arg in enumerate(args):
            if arg == '--disable': print(args[i+1] + ' stable false')
        print('unified_exec stable true')
    else: sys.exit(1)
    sys.exit(0)
assert args[:2] == ['-c', 'cli_auth_credentials_store="file"'], args
assert args[2:4] == ['-c', 'check_for_update_on_startup=false'], args
args = args[4:]
home = os.environ['CODEX_HOME']
assert os.environ['HOME'] == home and os.environ['TMPDIR'] == home
assert (home.startswith(R + '/scratch/codex-') or home.startswith(R + '/managed/runs/codex-')) and os.stat(home).st_mode & 0o077 == 0
assert os.getcwd() == home + '/work' and os.listdir('.') == []
assert set(os.environ) <= {'HOME', 'CODEX_HOME', 'TMPDIR', 'PATH', 'LANG', 'NO_COLOR', 'LC_CTYPE'}, sorted(os.environ)
auth = home + '/auth.json'
def control(name, default):
    try: return open(R + '/control/' + name).read().strip()
    except FileNotFoundError: return default
def log(line):
    with open(R + '/control/log', 'a') as f: f.write(line + '\n')
def login(refresh):
    return json.dumps({'OPENAI_API_KEY': None, 'auth_mode': 'chatgpt', 'tokens': {'id_token': 'synthetic-id',
        'access_token': 'synthetic-access', 'refresh_token': refresh, 'account_id': 'synthetic'},
        'last_refresh': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())})
if args == ['--version']:
    print('codex-cli ' + control('version', '0.160.0'))
    sys.exit(0)
if args == ['login', '--device-auth']:
    assert not os.path.exists(auth)
    mode = control('login', 'approve')
    log('login ' + mode)
    if mode == 'silent': time.sleep(60)
    sys.stderr.write('\x1b[1mFollow these steps to sign in with ChatGPT:\x1b[0m\n\n1. Open this link in your browser\n'
        '   \x1b[94mhttps://auth.openai.com/codex/device\x1b[0m\n\n2. Enter this one-time code (expires in 15 minutes)\n'
        '   \x1b[94mABCD-12345\x1b[0m\n')
    sys.stderr.flush()
    if mode == 'decline': sys.exit(1)
    while not os.path.exists(R + '/control/approved'): time.sleep(0.02)
    with open(auth, 'w') as f: f.write(login(control('refresh', 'refresh-1')))
    sys.exit(0)
held = json.load(open(auth))['tokens']['refresh_token']
if args == ['debug', 'models']:
    log('models ' + held)
    if control('models-wait', ''):
        while not os.path.exists(R + '/control/models-go'): time.sleep(0.02)
    if control('models-fail', ''): sys.exit(1)
    if control('models', ''):
        print(json.dumps({'models': json.loads(control('models', '[]'))}))
        sys.exit(0)
    print(json.dumps({'models': [
        {'slug': 'gpt-6-sol', 'display_name': 'GPT-6 Sol', 'visibility': 'list'},
        {'slug': 'gpt-5.5', 'display_name': 'GPT-5.5', 'visibility': 'list'},
        {'slug': 'codex-auto-review', 'display_name': 'Review', 'visibility': 'hide'},
        {'slug': 'gpt-6.1-terra', 'display_name': 'GPT-6.1 Terra', 'visibility': 'list'}]}))
    sys.exit(0)
assert args[0] == 'exec', args
def arg(name): return args[args.index(name) + 1]
def every(name): return [args[i + 1] for i, a in enumerate(args) if a == name]
for flag in ['--ignore-user-config', '--ignore-rules', '--ephemeral', '--skip-git-repo-check', '--json']:
    assert flag in args, flag
assert arg('--sandbox') == 'read-only' and arg('--cd') == os.getcwd() and arg('--color') == 'never'
assert {'web_search="disabled"', 'mcp_servers={}', 'project_doc_max_bytes=0'} <= set(every('-c'))
assert {'shell_tool', 'apps', 'plugins', 'hooks', 'multi_agent', 'browser_use',
    'computer_use', 'image_generation'} <= set(every('--disable'))
rules = [c for c in every('-c') if c.startswith('developer_instructions=')]
assert len(rules) == 1 and 'internal memory processing service' in json.loads(rules[0].split('=', 1)[1])
assert arg('--model') == control('model', 'gpt-6-sol')
schema = json.load(open(arg('--output-schema')))
assert schema['type'] == 'object' and schema['additionalProperties'] is False
evidence = json.load(sys.stdin)
assert isinstance(evidence, dict)
mode = control('exec', 'ok')
marker = R + '/control/running-%d' % os.getpid()
open(marker, 'w').close()
log('exec %s running=%d' % (held, len(glob.glob(R + '/control/running-*'))))
def emit(event):
    print(json.dumps(event))
    sys.stdout.flush()
def done(code):
    os.remove(marker)
    sys.exit(code)
properties = schema['properties']
# Only the researcher runs at low reasoning effort (EX-158).
assert ('model_reasoning_effort="low"' in every('-c')) == ('action' in properties), every('-c')
if 'action' in properties: answer = {'action': 'abstain', 'query': '', 'id': '', 'relation': '', 'ids': []}
elif 'facts' in properties: answer = {'facts': []}
elif 'items' in properties: answer = {'items': [{'id': i['id'], 'entities': []} for i in evidence['items']]}
elif 'verdict' in properties: answer = {'verdict': 'unknown', 'score': 0, 'reason': 'Insufficient evidence'}
else:
    row = properties['results']['items']['properties']
    answer = {'results': [dict({'id': c['id'], 'score': 0, 'reason': 'Not established'},
        **({'approved': False} if 'approved' in row else {}),
        **({'relationship': 'unsure', 'reason': 'unsure: missing evidence'} if 'relationship' in row else {}))
        for c in evidence['candidates']]}
answer = json.dumps(answer)
emit({'type': 'thread.started', 'thread_id': 'synthetic'})
emit({'type': 'turn.started'})
if mode.startswith('renew'):
    with open(auth, 'w') as f: f.write(login('refresh-2'))
    if mode == 'renew-slow': log('renewed')
if mode == 'revoked':
    emit({'type': 'error', 'message': 'Your refresh token was revoked. Please log out and sign in again.'})
    emit({'type': 'turn.failed', 'error': {'message': 'unexpected status 401 Unauthorized'}})
    done(1)
if mode == 'limit':
    emit({'type': 'turn.failed', 'error': {'message': "You've hit your usage limit. Try again later.", 'resets_at': 4102444800}})
    done(1)
if mode == 'limit-exit':
    emit({'type': 'rate_limits.updated', 'rate_limits': {'primary': {'resets_at': 4102444800}}})
    sys.stderr.write('usage limit')
    done(1)
if mode == 'malformed':
    print('this is not an event stream')
    done(0)
if mode == 'prose': answer = 'There are no durable facts here.'
if mode == 'tool':
    emit({'type': 'item.completed', 'item': {'id': 'item_0', 'type': 'command_execution', 'command': 'ls'}})
if mode in ('slow', 'renew-slow'): time.sleep(30)
if mode in ('hold', 'renew-hold'):
    while not os.path.exists(R + '/control/release'): time.sleep(0.02)
emit({'type': 'item.completed', 'item': {'id': 'item_1', 'type': 'reasoning', 'text': 'synthetic'}})
emit({'type': 'item.completed', 'item': {'id': 'item_2', 'type': 'agent_message', 'text': answer}})
emit({'type': 'turn.completed', 'usage': {'input_tokens': 1, 'cached_input_tokens': 0, 'output_tokens': 1}})
done(0)
"#;

struct Codex {
    f: Fixture,
    root: PathBuf,
    adapter: CodexSubscription,
}
impl Drop for Codex {
    fn drop(&mut self) {
        crate::memory::providers::managed::remove_fixture_tree(&self.root);
    }
}
impl Codex {
    async fn new() -> Self {
        Self::with(Duration::from_secs(60), Duration::from_secs(20)).await
    }
    async fn with(window: Duration, timeout: Duration) -> Self {
        let mut f = Fixture::new().await;
        let root = std::env::temp_dir().join(format!("memory-codex-test-{}", Uuid::new_v4()));
        for dir in [root.clone(), root.join("scratch"), root.join("control")] {
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let executable = root.join("fake-codex");
        let quoted = serde_json::to_string(root.to_str().unwrap()).unwrap();
        fs::write(&executable, FAKE.replace("__ROOT__", &quoted)).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let adapter = CodexSubscription::fixture(
            executable,
            root.join("scratch"),
            f.pool.clone(),
            window,
            timeout,
        );
        let book = crate::memory::providers::catalog::Book::new(BTreeMap::from([(
            generation::CODEX_SOURCE.into(),
            Arc::new(adapter.clone()) as Arc<dyn crate::memory::providers::catalog::Source>,
        )]));
        let adapter = adapter.with_catalog(book.clone());
        let adapters: BTreeMap<String, Arc<dyn Adapter>> =
            BTreeMap::from([(CODEX_PROVIDER.into(), Arc::new(adapter.clone()) as _)]);
        f.service = Providers::new(
            f.pool.clone(),
            AuthoritySelection::OwnedFixture,
            Arc::new(Custody::fixture()),
            adapters,
        )
        .with_catalog(book)
        .with_codex(adapter.clone());
        Self { f, root, adapter }
    }
    fn set(&self, name: &str, value: &str) {
        fs::write(self.root.join("control").join(name), value).unwrap();
    }
    fn log(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("control/log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
    /// Private homes left behind in the scratch directory.
    fn homes(&self) -> usize {
        fs::read_dir(self.root.join("scratch")).unwrap().count()
    }
    async fn until(&self, what: &str, mut ready: impl AsyncFnMut() -> bool) {
        for _ in 0..400 {
            if ready().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for {what}: {:?}", self.log());
    }
    /// A sealed login as device login would leave it, renewed `age` ago.
    async fn connect(&self, refresh: &str, age: time::Duration) {
        let at = (time::OffsetDateTime::now_utc() - age)
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        let document = json!({"OPENAI_API_KEY":null,"auth_mode":"chatgpt","last_refresh":at,
            "tokens":{"id_token":"synthetic-id","access_token":"synthetic-access","refresh_token":refresh}});
        self.adapter
            .logins()
            .connect(
                self.f.scope.tenant_id,
                document.to_string().as_bytes(),
                None,
            )
            .await
            .unwrap();
    }
    async fn stored(&self) -> (i64, String) {
        let held = self
            .adapter
            .logins()
            .held(self.f.scope.tenant_id)
            .await
            .unwrap()
            .unwrap();
        let document: Value = serde_json::from_slice(&held.document.0).unwrap();
        (
            held.revision,
            document["tokens"]["refresh_token"].as_str().unwrap().into(),
        )
    }
    /// One Writer or Judge call straight through the adapter.
    async fn generate(&self, mode: Generation) -> std::result::Result<Value, Failure> {
        self.generate_model(MODEL, mode).await
    }
    async fn generate_model(
        &self,
        model: &str,
        mode: Generation,
    ) -> std::result::Result<Value, Failure> {
        let reference = Reference {
            scope: self.f.scope.clone(),
            fence: self.f.fence.clone(),
            egress_revision: 0,
            workspace_id: None,
            observation_id: None,
            purpose: Purpose::Setup,
            sources: vec![],
        };
        let permit = Permit {
            reference: &reference,
            effect_id: Uuid::new_v4(),
            internal: true,
        };
        let key = super::super::super::credentials::Material(b"admitted".to_vec());
        let input = generation::synthetic(mode);
        let reply = self
            .adapter
            .call(
                &permit,
                &CodexSubscription::selection(model),
                Some(&key),
                &input,
            )
            .await?;
        assert_eq!(reply.observed_model, model);
        assert_eq!(reply.cost, Cost::Unknown);
        generation::response(&input, &reply.value).unwrap();
        Ok(reply.value)
    }
    async fn refused(&self, mode: Generation) -> adapters::Report {
        match self.generate(mode).await {
            Err(Failure::Reported(report)) => report,
            other => panic!("expected a reported failure, got {other:?}"),
        }
    }
    /// Budget policies that permit the Codex endpoint, then a Writer draft.
    async fn draft(&self, requests_per_hour: u32) -> i64 {
        let mut p = policy();
        p.endpoints = vec![CodexSubscription::selection(MODEL).endpoint];
        p.regions = vec!["provider-global".into()];
        p.limits.requests_per_hour = requests_per_hour;
        p.limits.max_attempts = 1;
        p.limits.timeout_ms = 30_000;
        // A stored dollar ceiling of zero: it is not enforced (ADR 0005).
        p.limits.spend_microusd_per_hour = 0;
        for scope in ["tenant", "project"] {
            self.f
                .ok(
                    "PUT",
                    "/settings/memory-budget",
                    0,
                    json!({"scope":scope,"policy":p}),
                )
                .await;
        }
        let assignment = Assignment::Model {
            selection: Box::new(CodexSubscription::selection(MODEL)),
        };
        self.f
            .ok(
                "PATCH",
                &format!("{DISTILL}/assignment"),
                0,
                json!({"action":"draft","assignment":assignment}),
            )
            .await["revision"]
            .as_i64()
            .unwrap()
    }
    async fn test(&self, revision: i64) -> Value {
        self.f
            .ok("POST", &format!("{DISTILL}/test"), revision, Value::Null)
            .await
    }
    async fn login(&self) -> Value {
        self.f.ok("GET", LOGIN, 0, Value::Null).await
    }
}

#[tokio::test]
async fn device_login_returns_a_link_and_code_and_seals_the_approved_login() {
    let c = Codex::new().await;
    assert_eq!(c.login().await["account"]["state"], "not_connected");
    assert_eq!(c.login().await["login"]["state"], "none");
    let started = c.f.ok("POST", LOGIN, 0, Value::Null).await;
    assert_eq!(started["login"]["state"], "pending");
    assert_eq!(
        started["login"]["verification_url"],
        "https://auth.openai.com/codex/device"
    );
    assert_eq!(started["login"]["user_code"], "ABCD-12345");
    assert!(started["login"]["expires_at"].is_string());
    // Starting again while one is waiting shows the same attempt.
    let again = c.f.ok("POST", LOGIN, 0, Value::Null).await;
    assert_eq!(again["login"]["id"], started["login"]["id"]);
    assert_eq!(c.login().await["login"]["state"], "pending");
    assert_eq!(c.login().await["account"]["state"], "not_connected");
    // The owner approves in their browser; the page finishes by itself.
    c.set("approved", "");
    c.until("approval", async || {
        c.login().await["login"]["state"] == "approved"
    })
    .await;
    let done = c.login().await;
    assert_eq!(done["account"]["state"], "connected");
    assert_eq!(done["account"]["revision"], 1);
    assert!(done["login"]["user_code"].is_null());
    assert_eq!(c.stored().await, (1, "refresh-1".into()));
    // The login ran in a private home that is gone; only ciphertext is kept.
    assert_eq!(c.homes(), 0);
    assert_eq!(c.log(), ["login approve"]);
    let sealed: Vec<u8> = sqlx::query_scalar(
        "SELECT sealed FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider=$2",
    )
    .bind(c.f.scope.tenant_id)
    .bind(CODEX_SUBSCRIPTION)
    .fetch_one(&c.f.pool)
    .await
    .unwrap();
    assert!(!sealed.windows(9).any(|w| w == b"refresh-1"));
    assert!(!done.to_string().contains("refresh-1") && !done.to_string().contains("synthetic-"));
    // It is the account's one Codex credential, listed with the other keys...
    let keys =
        c.f.ok("GET", "/settings/model-credentials", 0, Value::Null)
            .await;
    assert_eq!(keys["credentials"][0]["provider"], CODEX_SUBSCRIPTION);
    assert_eq!(keys["credentials"].as_array().unwrap().len(), 1);
    // ...never pasted as a key, and replaced by signing in again.
    let pasted =
        c.f.call(
            "PUT",
            "/settings/model-credentials/codex-subscription",
            1,
            json!({"material":"pasted-login"}),
        )
        .await;
    assert_eq!(pasted.status, 404);
    fs::remove_file(c.root.join("control/approved")).unwrap();
    c.set("refresh", "refresh-9");
    c.f.ok("POST", LOGIN, 0, Value::Null).await;
    c.set("approved", "");
    c.until("second approval", async || {
        c.stored().await == (2, "refresh-9".into())
    })
    .await;
    // Another kind of actor cannot start or see a login.
    let mut agent = c.f.request("POST", LOGIN, 0, Value::Null);
    agent.scope.actor_kind = ActorKind::Agent;
    assert_ne!(c.f.service.dispatch(agent).await.status, 200);
}

#[tokio::test]
async fn device_login_expires_fails_and_cancels_without_leaving_a_login() {
    let c = Codex::with(Duration::from_millis(1500), Duration::from_secs(20)).await;
    // Never approved: the code expires and the CLI is stopped.
    let started = c.f.ok("POST", LOGIN, 0, Value::Null).await;
    assert_eq!(started["login"]["state"], "pending");
    c.until("expiry", async || {
        c.login().await["login"]["state"] == "expired"
    })
    .await;
    assert!(c.login().await["login"]["user_code"].is_null());
    c.until("expired home removed", async || c.homes() == 0)
        .await;
    drop(c);
    let c = Codex::new().await;
    // The provider or owner declined.
    c.set("login", "decline");
    c.f.ok("POST", LOGIN, 0, Value::Null).await;
    c.until("failure", async || {
        c.login().await["login"]["state"] == "failed"
    })
    .await;
    assert_eq!(c.login().await["login"]["reason"], "not_completed");
    // A malformed CLI version is refused before a login is started.
    c.set("version", "invalid");
    assert_eq!(c.f.call("POST", LOGIN, 0, Value::Null).await.status, 503);
    assert_eq!(c.log(), ["login decline"]);
    c.set("version", "0.160.0");
    // Cancel stops a waiting login.
    c.set("login", "wait");
    let started = c.f.ok("POST", LOGIN, 0, Value::Null).await;
    assert_eq!(started["login"]["state"], "pending");
    assert_eq!(c.homes(), 1);
    let cancelled = c.f.ok("DELETE", LOGIN, 0, Value::Null).await;
    assert_eq!(cancelled["login"]["state"], "none");
    assert_eq!(c.login().await["login"]["state"], "none");
    c.until("cancelled home removed", async || c.homes() == 0)
        .await;
    // Approval arriving after the cancel connects nothing.
    c.set("approved", "");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(c.login().await["account"]["state"], "not_connected");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_provider_account_credentials")
        .fetch_one(&c.f.pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn writer_and_judge_calls_are_isolated_validated_and_flat_rate() {
    let c = Codex::new().await;
    // No login: the test fails as a credentials state before any CLI run.
    let revision = c.draft(5).await;
    assert_eq!(c.test(revision).await["state"], "credentials");
    assert!(c.log().is_empty());
    c.connect("refresh-1", time::Duration::ZERO).await;
    // The fake refuses any run that is not headless, tool-free and private.
    for mode in Generation::ALL {
        c.generate(mode).await.unwrap();
    }
    assert_eq!(c.homes(), 0);
    // Through admission: the Writer surface tests its three modes.
    let tested = c.test(revision).await;
    assert_eq!(tested["verified"], true, "{tested}");
    let usage: Vec<(String, i64, i32, Value)> = sqlx::query_as("SELECT state,reserved_microusd,requests_reserved,cost FROM memory_provider_usage WHERE tenant_id=$1 ORDER BY created_at")
        .bind(c.f.scope.tenant_id).fetch_all(&c.f.pool).await.unwrap();
    assert_eq!(usage.len(), 3);
    for (state, reserved, requests, cost) in &usage {
        // No money is reserved and no price is claimed; each call still
        // counts as a request.
        assert_eq!((state.as_str(), *reserved, *requests), ("succeeded", 0, 1));
        assert_eq!(cost["source"], "unknown");
    }
    // The request limit of five still applies to a flat-rate account.
    assert_eq!(c.test(revision).await["state"], "quota");
    // The catalog and login expose the account-discovered models.
    let catalogs =
        c.f.ok("GET", "/settings/model-catalogs", 0, Value::Null)
            .await;
    assert_eq!(catalogs["catalogs"][0]["provider"], CODEX_PROVIDER);
    let listed =
        c.f.ok("GET", "/settings/codex-models", 0, Value::Null)
            .await;
    let models = listed["models"].as_array().unwrap();
    assert_eq!(models.len(), 3, "{listed}");
    assert_eq!(models[0]["model"], MODEL);
    assert_eq!(models[0]["name"], "GPT-6 Sol");
    assert_eq!(
        models[0]["selection"],
        json!(CodexSubscription::selection(MODEL))
    );
    assert_eq!(models[1]["model"], "gpt-5.5");
    assert_eq!(models[2]["model"], "gpt-6.1-terra");
    assert_eq!(c.log().last().unwrap(), "models refresh-1");
}

#[tokio::test]
async fn malformed_output_tool_use_and_limits_fail_with_a_fixed_reason() {
    let c = Codex::new().await;
    c.connect("refresh-1", time::Duration::ZERO).await;
    let expect = |report: adapters::Report, class, subtype, check| {
        assert_eq!(
            (report.class, report.subtype, report.check),
            (class, subtype, check),
            "{report:?}"
        );
    };
    c.set("exec", "malformed");
    expect(
        c.refused(Generation::Distill).await,
        Class::Unknown,
        "unparseable",
        None,
    );
    // An answer outside the schema never becomes a memory judgment.
    c.set("exec", "prose");
    expect(
        c.refused(Generation::Quality).await,
        Class::InvalidOutput,
        "turn_completed",
        Some("schema"),
    );
    c.set("exec", "tool");
    expect(
        c.refused(Generation::Distill).await,
        Class::Unknown,
        "turn_completed",
        Some("tool_use"),
    );
    c.set("exec", "limit");
    let limit = c.refused(Generation::Distill).await;
    expect(limit, Class::Quota, "turn_failed", None);
    assert_eq!(limit.api_error, Some("usage_limit"));
    assert_eq!(limit.reset_at, Some(4102444800));
    c.set("exec", "limit-exit");
    let exited = c.refused(Generation::Distill).await;
    expect(exited, Class::Quota, "exit", None);
    assert_eq!(exited.reset_at, Some(4102444800));
    c.set("exec", "limit");
    // None of these is a lost login.
    assert_eq!(c.login().await["account"]["state"], "connected");
    // Through admission the reason is recorded on the usage receipt.
    let revision = c.draft(100).await;
    assert_eq!(c.test(revision).await["state"], "quota");
    let failure: Value = sqlx::query_scalar(
        "SELECT failure FROM memory_provider_usage WHERE tenant_id=$1 AND state='failed'",
    )
    .bind(c.f.scope.tenant_id)
    .fetch_one(&c.f.pool)
    .await
    .unwrap();
    assert_eq!(failure["class"], "quota");
    assert_eq!(failure["api_error"], "usage_limit");
    // A different CLI version is refused before any request.
    c.set("exec", "ok");
    c.set("version", "invalid");
    let before = c.log().len();
    assert!(matches!(
        c.generate(Generation::Distill).await,
        Err(Failure::Unavailable)
    ));
    assert_eq!(c.log().len(), before);
    assert_eq!(c.homes(), 0);
}

#[tokio::test]
async fn the_researcher_runs_one_low_effort_turn_and_other_modes_keep_the_default() {
    let c = Codex::new().await;
    c.connect("refresh-1", time::Duration::ZERO).await;
    let reply = c.generate(Generation::BoundedRecall).await.unwrap();
    assert_eq!(reply["output"]["action"], "abstain");
    c.generate(Generation::Distill).await.unwrap();
    assert_eq!(c.homes(), 0);
}

#[tokio::test]
async fn a_renewed_login_replaces_the_sealed_copy_even_when_the_call_is_dropped() {
    let c = Codex::new().await;
    c.connect("refresh-1", time::Duration::ZERO).await;
    c.set("exec", "renew");
    c.generate(Generation::Distill).await.unwrap();
    assert_eq!(c.stored().await, (2, "refresh-2".into()));
    let status = c.login().await;
    assert_eq!(status["account"]["state"], "connected");
    assert!(status["account"]["renewed_at"].is_string());
    // The next call starts from the renewed login and changes nothing.
    c.set("exec", "ok");
    c.generate(Generation::Usefulness).await.unwrap();
    assert_eq!(c.log().last().unwrap(), "exec refresh-2 running=1");
    assert_eq!(c.stored().await, (2, "refresh-2".into()));
    // A caller that gives up mid-call must not lose the renewal: the old
    // renewal token is already spent at the provider.
    c.connect("refresh-1", time::Duration::ZERO).await;
    c.set("exec", "renew-slow");
    tokio::select! {
        done = c.generate(Generation::Distill) => panic!("the call was not abandoned: {done:?}"),
        () = c.until("the CLI's renewal", async || c.log().iter().any(|l| l == "renewed")) => {}
    }
    c.until("renewal after a dropped call", async || {
        c.stored().await == (4, "refresh-2".into())
    })
    .await;
    c.until("stopped CLI home removed", async || c.homes() == 0)
        .await;
}

#[tokio::test]
async fn a_call_that_outlives_its_deadline_is_stopped_with_an_unknown_outcome() {
    let c = Codex::with(Duration::from_secs(60), Duration::from_millis(500)).await;
    c.connect("refresh-1", time::Duration::ZERO).await;
    // The fake cannot complete until explicitly released. Only deadline
    // cancellation can return Unknown, regardless of how busy the host is.
    c.set("exec", "hold");
    assert!(matches!(
        c.generate(Generation::Distill).await,
        Err(Failure::Unknown)
    ));
    assert_eq!(c.homes(), 0);
    assert_eq!(c.login().await["account"]["state"], "connected");
}

#[tokio::test]
async fn a_revoked_login_is_a_credentials_failure_until_the_owner_signs_in_again() {
    let c = Codex::new().await;
    c.connect("refresh-1", time::Duration::ZERO).await;
    let revision = c.draft(100).await;
    c.set("exec", "revoked");
    let tested = c.test(revision).await;
    assert_eq!(tested["state"], "credentials", "{tested}");
    let failure: Value = sqlx::query_scalar(
        "SELECT failure FROM memory_provider_usage WHERE tenant_id=$1 AND state='failed'",
    )
    .bind(c.f.scope.tenant_id)
    .fetch_one(&c.f.pool)
    .await
    .unwrap();
    assert_eq!(
        failure,
        json!({"class":"credentials","subtype":"turn_failed","terminal_reason":null,
            "api_error":"sign_in_required","api_status":401,"check":null})
    );
    let status = c.login().await;
    assert_eq!(status["account"]["state"], "sign_in_again");
    assert!(status["account"]["message"]
        .as_str()
        .unwrap()
        .contains("Sign in again"));
    // Later calls fail the same plain way without starting the CLI.
    let runs = c.log().len();
    let report = c.refused(Generation::Distill).await;
    assert_eq!(
        (report.class, report.subtype, report.check),
        (Class::Credentials, "login_lost", Some("sign_in_again"))
    );
    assert_eq!(c.log().len(), runs);
    // Signing in again restores the account.
    c.set("exec", "ok");
    c.f.ok("POST", LOGIN, 0, Value::Null).await;
    c.set("approved", "");
    c.until("new login", async || {
        c.login().await["account"]["state"] == "connected"
    })
    .await;
    c.generate(Generation::Distill).await.unwrap();
    // Disconnecting is the ordinary account-key revocation.
    c.f.ok(
        "DELETE",
        "/settings/model-credentials/codex-subscription",
        2,
        Value::Null,
    )
    .await;
    assert_eq!(c.login().await["account"]["state"], "not_connected");
    assert!(matches!(
        c.generate(Generation::Distill).await,
        Err(Failure::Credentials)
    ));
}

#[tokio::test]
async fn concurrent_calls_share_a_fresh_login_and_take_turns_to_renew_an_old_one() {
    let c = Codex::new().await;
    c.connect("refresh-1", time::Duration::ZERO).await;
    c.set("exec", "hold");
    let calls = || async {
        tokio::join!(
            c.generate(Generation::Distill),
            c.generate(Generation::Usefulness),
            c.generate(Generation::Quality)
        )
    };
    let together = async {
        // All three run at once, each in its own private home.
        c.until("three concurrent runs", async || {
            c.log().iter().any(|l| l.ends_with("running=3"))
        })
        .await;
        assert_eq!(c.homes(), 3);
        c.set("release", "");
    };
    let ((a, b, d), ()) = tokio::join!(calls(), together);
    assert!(a.is_ok() && b.is_ok() && d.is_ok());
    assert_eq!(c.stored().await, (1, "refresh-1".into()));
    // An old login is about to be renewed. Renewal spends a single-use token,
    // so exactly one run may do it; the others wait and use the new login.
    fs::remove_file(c.root.join("control/release")).unwrap();
    fs::remove_file(c.root.join("control/log")).unwrap();
    c.connect("refresh-1", time::Duration::days(9)).await;
    c.set("exec", "renew-hold");
    let alone = async {
        c.until("the renewing run", async || !c.log().is_empty())
            .await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(c.log(), ["exec refresh-1 running=1"]);
        assert_eq!(c.homes(), 1);
        c.set("exec", "hold");
        c.set("release", "");
    };
    let ((a, b, d), ()) = tokio::join!(calls(), alone);
    assert!(a.is_ok() && b.is_ok() && d.is_ok());
    let log = c.log();
    assert_eq!(log.len(), 3);
    assert_eq!(
        log.iter().filter(|l| l.contains("refresh-2")).count(),
        2,
        "{log:?}"
    );
    assert_eq!(c.stored().await, (3, "refresh-2".into()));
    assert_eq!(c.homes(), 0);
}

/// EX-37: the same sign-in in account terms, as the settings site calls it.
const ACCOUNT_LOGIN: &str = "/accounts/codex-subscription/login";

impl Codex {
    async fn account(&self) -> api::Account {
        let accounts: api::Accounts = self.f.account_ok("GET", "/accounts", 0, Value::Null).await;
        accounts
            .accounts
            .into_iter()
            .find(|a| a.provider == CODEX_SUBSCRIPTION)
            .expect("the Codex account is listed")
    }
    async fn account_login(&self, method: &str) -> api::AccountLogin {
        self.f
            .account_ok(method, ACCOUNT_LOGIN, 0, Value::Null)
            .await
    }
    async fn approved(&self) {
        self.until("approval", async || {
            self.account_login("GET").await.login.state == api::LoginState::Approved
        })
        .await;
    }
    /// Draft, test and apply the Writer through the account settings API.
    async fn writer_test(&self) -> api::RoleTest {
        let detail = self.f.role(Role::Writer).await;
        let choice = detail
            .choices
            .iter()
            .find(|c| c.model == MODEL)
            .expect("the Codex model is offered for Writer");
        let drafted: api::RoleChange = self
            .f
            .account_ok(
                "PUT",
                "/roles/writer/draft",
                detail.role.revision,
                json!({"choice":choice.id}),
            )
            .await;
        self.f
            .account_ok(
                "POST",
                "/roles/writer/test",
                drafted.role.revision,
                Value::Null,
            )
            .await
    }
}

#[tokio::test]
async fn the_settings_site_signs_in_to_codex_with_a_link_and_code_in_account_terms() {
    let c = Codex::new().await;
    let account = c.account().await;
    assert_eq!(account.title, "Codex subscription");
    assert_eq!(account.connection, api::Connection::DeviceLogin);
    assert!(!account.connected && !account.sign_in_again && account.revision == 0);
    // A sign-in is never pasted.
    let pasted =
        c.f.account_call(
            "PUT",
            "/accounts/codex-subscription",
            0,
            json!({"key":"pasted-login"}),
        )
        .await;
    assert_eq!(pasted.status, 404);
    assert_eq!(
        c.account_login("GET").await.login.state,
        api::LoginState::None
    );

    let started = c.account_login("POST").await;
    assert_eq!(started.login.state, api::LoginState::Pending);
    assert_eq!(
        started.login.verification_url.as_deref(),
        Some("https://auth.openai.com/codex/device")
    );
    assert_eq!(started.login.user_code.as_deref(), Some("ABCD-12345"));
    // A time the page can read: when the code stops working.
    let expires = time::OffsetDateTime::parse(
        started.login.expires_at.as_deref().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    assert!(expires > time::OffsetDateTime::now_utc());
    assert!(!started.account.connected);
    // Asking again while one waits returns the same sign-in.
    assert_eq!(c.account_login("POST").await.login.id, started.login.id);

    // Cancelling stops the CLI; nothing was stored.
    assert_eq!(
        c.account_login("DELETE").await.login.state,
        api::LoginState::None
    );
    c.until("the cancelled login's home to be removed", async || {
        c.homes() == 0
    })
    .await;
    assert!(!c.account().await.connected);

    // The owner approves in their own browser; the next read says so.
    let second = c.account_login("POST").await;
    assert_ne!(second.login.id, started.login.id);
    c.set("approved", "");
    c.approved().await;
    let done = c.account_login("GET").await;
    assert!(done.account.connected && done.account.verified && !done.account.sign_in_again);
    assert_eq!(done.account.revision, 1);
    // The link and code are gone once it is no longer waiting, and no reply
    // ever holds the login.
    assert!(done.login.verification_url.is_none() && done.login.user_code.is_none());
    let reply = c.f.account_call("GET", ACCOUNT_LOGIN, 0, Value::Null).await;
    assert!(!reply.body.to_string().contains("refresh"));

    // The sign-in is in the account's history with who started it.
    let history: api::History = c.f.account_ok("GET", "/history", 0, Value::Null).await;
    let entry = &history.items[0];
    assert_eq!(
        (
            entry.kind.as_str(),
            entry.subject.as_str(),
            entry.action.as_str()
        ),
        ("account", CODEX_SUBSCRIPTION, "signed_in")
    );
    assert_eq!(entry.actor.id, c.f.scope.actor_id);
    assert_eq!(history.items.len(), 1);

    // Removing the account erases the stored sign-in.
    let removed: api::AccountChange =
        c.f.account_ok("DELETE", "/accounts/codex-subscription", 1, Value::Null)
            .await;
    assert!(removed.changed && !removed.account.connected);
    assert!(removed.message.contains("sign-in"));
    assert!(c
        .adapter
        .logins()
        .held(c.f.scope.tenant_id)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn a_codex_sign_in_that_runs_out_is_reported_and_stores_nothing() {
    let c = Codex::with(Duration::from_secs(2), Duration::from_secs(20)).await;
    assert_eq!(
        c.account_login("POST").await.login.state,
        api::LoginState::Pending
    );
    c.until("the code to run out", async || {
        c.account_login("GET").await.login.state == api::LoginState::Expired
    })
    .await;
    let expired = c.account_login("GET").await;
    assert!(expired.login.user_code.is_none() && !expired.account.connected);
    // A new sign-in starts from the expired one.
    assert_eq!(
        c.account_login("POST").await.login.state,
        api::LoginState::Pending
    );
}

#[tokio::test]
async fn a_sign_in_codex_ended_is_reported_on_the_account_and_its_role_until_the_owner_signs_in_again(
) {
    let c = Codex::new().await;
    c.connect("refresh-1", time::Duration::ZERO).await;
    // Budget policies that permit Codex, then the Writer on a Codex model.
    c.draft(100).await;
    let tested = c.writer_test().await;
    assert!(tested.verified, "{}", tested.message);
    let applied: api::RoleChange =
        c.f.account_ok(
            "POST",
            "/roles/writer/apply",
            tested.role.revision,
            Value::Null,
        )
        .await;
    assert_eq!(applied.role.state, api::RoleState::Working);
    assert_eq!(applied.role.account.as_deref(), Some(CODEX_SUBSCRIPTION));
    assert!(applied.role.flat_rate);
    assert_eq!(c.account().await.used_by, vec![Role::Writer]);

    // The provider refuses the stored login, as after a sign-out everywhere.
    c.set("exec", "revoked");
    let failed = c.writer_test().await;
    assert!(!failed.verified);
    let account = c.account().await;
    assert!(account.connected && account.sign_in_again && !account.verified);
    let writer = c.f.role(Role::Writer).await.role;
    assert_eq!(writer.state, api::RoleState::Failing);
    assert_eq!(
        writer.reason.as_deref(),
        Some("Codex subscription no longer accepts this sign-in. Sign in again to keep using its models.")
    );
    let overview: api::Overview = c.f.account_ok("GET", "/overview", 0, Value::Null).await;
    assert!(overview
        .accounts
        .iter()
        .any(|a| a.provider == CODEX_SUBSCRIPTION && a.sign_in_again));

    // A new device sign-in replaces it. The refusal was of the old login, so
    // the role is no longer reported as failing.
    c.set("exec", "ok");
    c.set("approved", "");
    c.account_login("POST").await;
    c.approved().await;
    let account = c.account().await;
    assert!(account.connected && !account.sign_in_again && account.verified);
    let writer = c.f.role(Role::Writer).await.role;
    assert_eq!(writer.state, api::RoleState::Working, "{:?}", writer.reason);
}

#[tokio::test]
async fn managed_codex_qualifies_before_actual_work_and_accepts_every_memory_schema() {
    let mut c = Codex::new().await;
    let manager = crate::memory::providers::managed::Manager::fixture(
        c.root.join("managed"),
        c.f.pool.clone(),
        "0.160.0",
        fs::read(c.root.join("fake-codex")).unwrap(),
    );
    c.adapter = c.adapter.clone().with_managed_fixture(manager.clone());
    c.connect("refresh-1", time::Duration::ZERO).await;
    for mode in Generation::ALL {
        c.generate(mode).await.unwrap();
    }
    let status = manager
        .status(
            c.f.scope.tenant_id,
            crate::memory::providers::managed::Tool::Codex,
        )
        .await
        .unwrap();
    assert_eq!(status.in_use.as_deref(), Some("0.160.0"));
    assert_eq!(
        c.log().iter().filter(|s| s.starts_with("exec ")).count(),
        Generation::ALL.len() + 1
    );
}

#[tokio::test]
async fn managed_codex_refuses_tool_events_during_qualification_before_real_work() {
    let mut c = Codex::new().await;
    let manager = crate::memory::providers::managed::Manager::fixture(
        c.root.join("managed"),
        c.f.pool.clone(),
        "0.160.0",
        fs::read(c.root.join("fake-codex")).unwrap(),
    );
    c.adapter = c.adapter.clone().with_managed_fixture(manager.clone());
    c.connect("refresh-1", time::Duration::ZERO).await;
    c.set("exec", "tool");
    assert!(c.generate(Generation::Distill).await.is_err());
    let status = manager
        .status(
            c.f.scope.tenant_id,
            crate::memory::providers::managed::Tool::Codex,
        )
        .await
        .unwrap();
    assert!(status.refused && status.in_use.is_none());
    assert_eq!(c.log().iter().filter(|s| s.starts_with("exec ")).count(), 1);
}

/// EX-249: listing an account's models can take the provider many seconds.
/// The request asks before it opens its transaction, so a settings change on
/// the same account, here turning background work on as the first-run guide
/// does, goes through while the list is still coming. Before, the change
/// waited on the account's row until the listing ended, and a listing that
/// outlived the CLI's deadline left the page without its models.
#[tokio::test]
async fn a_slow_model_list_does_not_hold_up_a_settings_change_on_the_same_account() {
    let c = Codex::new().await;
    c.connect("refresh-1", time::Duration::ZERO).await;
    c.set("models-wait", "1");
    let listed = std::sync::atomic::AtomicBool::new(false);
    let listing = async {
        let detail = c.f.role(Role::Writer).await;
        listed.store(true, std::sync::atomic::Ordering::SeqCst);
        detail
    };
    let change = async {
        c.until("the provider is listing", async || {
            c.log().iter().any(|l| l.starts_with("models "))
        })
        .await;
        // A guard against a hang, not a timing claim.
        let view: api::WorkerView = tokio::time::timeout(
            Duration::from_secs(60),
            c.f.account_ok("PUT", "/worker", 0, json!({"models":true,"cloud":true})),
        )
        .await
        .expect("turning background work on waited for the model list");
        assert_eq!(view.worker.models, api::Switch::On);
        assert!(
            !listed.load(std::sync::atomic::Ordering::SeqCst),
            "the change went through only after the listing ended"
        );
        c.set("models-go", "");
    };
    let (detail, ()) = tokio::join!(listing, change);
    // The list still reaches the page that asked for it.
    assert!(detail.choices.iter().any(|m| m.model == MODEL));
    assert_eq!(
        c.log().iter().filter(|l| l.starts_with("models ")).count(),
        1
    );
}

#[tokio::test]
async fn discovered_codex_models_refresh_without_a_release_and_preserve_applied_assignments() {
    let mut c = Codex::new().await;
    c.connect("refresh-1", time::Duration::ZERO).await;
    let first = c.f.role(Role::Writer).await;
    assert!(first.choices.iter().any(|m| m.model == "gpt-6.1-terra"));
    assert!(!first.choices.iter().any(|m| m.model == "codex-auto-review"));
    assert!(first.role.model.is_none());
    // A provider's next release need not even have a known generation prefix.
    let future = "future-codex-model-2099.1";
    c.set(
        "models",
        &json!([
            {"slug":future,"display_name":"Future Codex model","visibility":"list"},
            {"slug":"hidden-new-model","visibility":"hide"},
            {"slug":"--config=unsafe","visibility":"list"},
            {"slug":"../model","visibility":"list"},
            {"slug":"model\nunsafe","visibility":"list"},
            {"slug":"","visibility":"list"},
            {"slug":"a".repeat(201),"visibility":"list"}
        ])
        .to_string(),
    );
    // The normal account cache remains bounded to five minutes. Force the
    // existing owner refresh endpoint rather than sleeping out that window.
    assert!(!c
        .f
        .role(Role::Writer)
        .await
        .choices
        .iter()
        .any(|m| m.model == future));
    c.f.ok("POST", "/settings/model-catalogs/refresh", 0, Value::Null)
        .await;
    let refreshed = c.f.role(Role::Writer).await;
    assert_eq!(
        refreshed
            .choices
            .iter()
            .map(|m| m.model.as_str())
            .collect::<Vec<_>>(),
        [future]
    );
    assert!(refreshed.role.model.is_none());
    let choice = refreshed.choices[0].id.clone();
    // A discovered model from another account must never leak into choices
    // or be selectable by guessing its choice ID.
    let mut other = Fixture::seed(c.f.pool.clone(), Fake::new(), None).await;
    other.service = c.f.service.clone();
    assert!(other.role(Role::Writer).await.choices.is_empty());
    let refused = other
        .account_call(
            "PUT",
            "/roles/writer/draft",
            other.role(Role::Writer).await.role.revision,
            json!({"choice":choice}),
        )
        .await;
    assert_eq!(refused.status, 404);
    let drafted = c.f.draft_role(Role::Writer, &choice).await;
    let premature =
        c.f.account_call(
            "POST",
            "/roles/writer/apply",
            drafted.role.revision,
            Value::Null,
        )
        .await;
    assert_ne!(premature.status, 200);
    c.set("model", future);
    let applied = c.f.choose(Role::Writer, &choice).await;
    assert_eq!(applied.role.model.as_ref().unwrap().model, future);
    assert!(applied.role.flat_rate);
    c.generate_model(future, Generation::Distill).await.unwrap();
    // A fresh process has no catalog, and the provider may be unreachable.
    // Persisted assignments still validate and retain their exact identity.
    let adapter = CodexSubscription::fixture(
        c.root.join("fake-codex"),
        c.root.join("scratch"),
        c.f.pool.clone(),
        Duration::from_secs(30),
        Duration::from_secs(30),
    );
    let book = crate::memory::providers::catalog::Book::new(BTreeMap::from([(
        generation::CODEX_SOURCE.into(),
        Arc::new(adapter.clone()) as Arc<dyn crate::memory::providers::catalog::Source>,
    )]));
    c.adapter = adapter.with_catalog(book.clone());
    assert!(c.adapter.catalog().is_empty());
    assert!(c.adapter.offers(&CodexSubscription::selection(future)));
    for bad in ["--flag", "../model", "model\nunsafe", ""] {
        assert!(!c.adapter.offers(&CodexSubscription::selection(bad)));
    }
    let mut tampered = CodexSubscription::selection(future);
    tampered.endpoint = "https://other.invalid".into();
    assert!(!c.adapter.offers(&tampered));
    c.f.service = Providers::new(
        c.f.pool.clone(),
        AuthoritySelection::OwnedFixture,
        Arc::new(Custody::fixture()),
        BTreeMap::from([(
            CODEX_PROVIDER.into(),
            Arc::new(c.adapter.clone()) as Arc<dyn Adapter>,
        )]),
    )
    .with_catalog(book)
    .with_codex(c.adapter.clone());
    c.set("models-fail", "yes");
    let restarted = c.f.role(Role::Writer).await;
    assert_eq!(restarted.role.model.as_ref().unwrap().model, future);
    assert_eq!(restarted.choices.len(), 1);
    assert!(restarted.choices[0].current);
    c.generate_model(future, Generation::Distill).await.unwrap();
}

#[tokio::test]
async fn a_discovered_codex_model_can_be_a_tested_backup_without_changing_the_primary() {
    let mut c = Codex::new().await;
    c.connect("refresh-1", time::Duration::ZERO).await;
    // A distinct fake primary; all provider calls remain synthetic.
    Arc::make_mut(&mut c.f.service.adapters).insert("fixture".into(), c.f.fake.clone());
    let primary_choice = c.f.cloud_choice(Role::Writer).await;
    let primary = c.f.choose(Role::Writer, &primary_choice).await;
    let detail = c.f.role(Role::Writer).await;
    let backup = detail
        .choices
        .iter()
        .find(|m| m.model == "gpt-6.1-terra")
        .unwrap();
    let drafted = c.f.draft_role(Role::Writer, &backup.id).await;
    let premature =
        c.f.account_call(
            "PUT",
            "/roles/writer/fallback",
            0,
            json!({"enabled":true,"choice":backup.id}),
        )
        .await;
    assert_ne!(premature.status, 200);
    c.set("model", "gpt-6.1-terra");
    let tested: api::RoleTest =
        c.f.account_ok(
            "POST",
            "/roles/writer/test",
            drafted.role.revision,
            Value::Null,
        )
        .await;
    assert!(tested.verified, "{}", tested.message);
    let enabled: Value =
        c.f.account_ok(
            "PUT",
            "/roles/writer/fallback",
            0,
            json!({"enabled":true,"choice":backup.id}),
        )
        .await;
    assert_eq!(
        enabled["configurations"][0]["backup"]["model"],
        "gpt-6.1-terra"
    );
    assert_eq!(enabled["configurations"][0]["enabled"], true);
    assert_eq!(
        c.f.role(Role::Writer).await.role.model.unwrap().choice,
        primary.role.model.unwrap().choice
    );
}
