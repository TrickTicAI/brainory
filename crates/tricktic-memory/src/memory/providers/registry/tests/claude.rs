//! EX-71: the Claude sign-in by link and code, through a stand-in CLI and a
//! disposable database. No test starts the real CLI or contacts Anthropic.
use super::*;
use crate::memory::providers::{
    credentials::CLAUDE_SUBSCRIPTION,
    generation::{ClaudeLogin, ClaudeSubscription, SUBSCRIPTION_PROVIDER},
};
use adapters::Adapter;
use memory_protocol::memory::settings as api;
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

const LOGIN: &str = "/accounts/claude-subscription/login";
/// The pinned CLI's `setup-token` as far as the service sees it: a terminal,
/// Claude's link, one pasted code, then a token or a refusal.
const FAKE: &str = r#"#!/usr/bin/python3
import os, sys
if sys.argv[1:] == ['--version']:
    print('2.1.289 (Claude Code)')
    sys.exit(0)
assert sys.argv[1:] == ['setup-token'] and os.isatty(0)
sys.stdout.write("Use the url below to sign in:\r\nhttps://claude.ai/oauth/authorize?code=true&state=synthetic\r\nPaste code here if prompted > ")
sys.stdout.flush()
code = sys.stdin.readline().strip()
if code.startswith('bad'):
    sys.exit(1)
sys.stdout.write("\r\nsk-ant-oat01-synthetic-service-test-0001\r\n")
"#;

struct Claude {
    f: Fixture,
    root: PathBuf,
}
impl Drop for Claude {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
impl Claude {
    async fn new() -> Self {
        let mut f = Fixture::new().await;
        let root = std::env::temp_dir().join(format!("memory-claude-test-{}", Uuid::new_v4()));
        for dir in [root.clone(), root.join("scratch")] {
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let executable = root.join("fake-claude");
        fs::write(&executable, FAKE).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let adapter = ClaudeSubscription::new(executable.clone(), root.join("scratch")).unwrap();
        let adapters: BTreeMap<String, Arc<dyn Adapter>> =
            BTreeMap::from([(SUBSCRIPTION_PROVIDER.into(), Arc::new(adapter) as _)]);
        f.service = Providers::new(
            f.pool.clone(),
            AuthoritySelection::OwnedFixture,
            Arc::new(Custody::fixture()),
            adapters,
        )
        .with_claude_login(ClaudeLogin::new(executable, root.join("scratch")).unwrap());
        Self { f, root }
    }
    async fn account(&self) -> api::Account {
        let accounts: api::Accounts = self.f.account_ok("GET", "/accounts", 0, Value::Null).await;
        accounts
            .accounts
            .into_iter()
            .find(|a| a.provider == CLAUDE_SUBSCRIPTION)
            .expect("the Claude account is listed")
    }
    async fn login(&self, method: &str) -> api::AccountLogin {
        self.f.account_ok(method, LOGIN, 0, Value::Null).await
    }
}

#[tokio::test]
async fn the_settings_site_signs_in_to_claude_with_a_link_and_a_pasted_code() {
    let c = Claude::new().await;
    let account = c.account().await;
    assert_eq!(account.connection, api::Connection::SetupToken);
    assert!(!account.connected && account.revision == 0);
    assert_eq!(c.login("GET").await.login.state, api::LoginState::None);

    let started = c.login("POST").await;
    assert_eq!(started.login.state, api::LoginState::Pending);
    assert!(started.login.needs_code && started.login.user_code.is_none());
    assert_eq!(
        started.login.verification_url.as_deref(),
        Some("https://claude.ai/oauth/authorize?code=true&state=synthetic")
    );
    // A code Claude did not accept connects nothing and ends the attempt.
    let refused: api::AccountChange =
        c.f.account_ok("PUT", LOGIN, 0, json!({"code":"bad-code"}))
            .await;
    assert!(!refused.changed && refused.tested == api::Tested::Failed);
    assert!(!refused.account.connected);
    assert_eq!(c.login("GET").await.login.state, api::LoginState::Failed);
    // Nothing is waiting for a code now.
    let late =
        c.f.account_call("PUT", LOGIN, 0, json!({"code":"late"}))
            .await;
    assert_eq!(late.status, 409);

    c.login("POST").await;
    // Another kind of actor cannot hand in a code.
    let mut agent =
        c.f.account_request("PUT", LOGIN, 0, json!({"code":"abc#s1"}));
    agent.scope.actor_kind = ActorKind::Agent;
    assert_ne!(c.f.service.dispatch(agent).await.status, 200);
    let connected: api::AccountChange =
        c.f.account_ok("PUT", LOGIN, 0, json!({"code":"abc#s1"}))
            .await;
    assert!(connected.changed, "{}", connected.message);
    assert!(connected.account.connected && connected.account.revision == 1);
    let done = c.login("GET").await;
    assert_eq!(done.login.state, api::LoginState::Approved);
    assert!(done.login.verification_url.is_none() && !done.login.needs_code);
    // The token is sealed, never replied, and its private home is gone.
    assert!(!serde_json::to_string(&connected)
        .unwrap()
        .contains("sk-ant"));
    let sealed: Vec<u8> = sqlx::query_scalar(
        "SELECT sealed FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider=$2",
    )
    .bind(c.f.scope.tenant_id)
    .bind(CLAUDE_SUBSCRIPTION)
    .fetch_one(&c.f.pool)
    .await
    .unwrap();
    assert!(!sealed.windows(12).any(|w| w == b"sk-ant-oat01"));
    for _ in 0..80 {
        if fs::read_dir(c.root.join("scratch")).unwrap().count() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(fs::read_dir(c.root.join("scratch")).unwrap().count(), 0);
}
