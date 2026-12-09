//! Accounts: the one sealed key per provider (EX-17) in account terms.
//! Key material is accepted on connect only and is in no reply.
use super::super::super::credentials::{
    valid_provider, Material, ANTHROPIC, CLAUDE_SUBSCRIPTION, CODEX_SUBSCRIPTION, GEMINI, GROK,
    OPENAI,
};
use super::*;

pub(super) fn title(provider: &str) -> String {
    match provider {
        "openrouter" => "OpenRouter".into(),
        OPENAI => "OpenAI".into(),
        GEMINI => "Gemini".into(),
        GROK => "Grok".into(),
        ANTHROPIC => "Anthropic".into(),
        CLAUDE_SUBSCRIPTION => "Claude subscription".into(),
        CODEX_SUBSCRIPTION => "Codex subscription".into(),
        other => other.into(),
    }
}
fn connection(provider: &str) -> api::Connection {
    match provider {
        CODEX_SUBSCRIPTION => api::Connection::DeviceLogin,
        CLAUDE_SUBSCRIPTION => api::Connection::SetupToken,
        _ => api::Connection::ApiKey,
    }
}

impl Providers {
    /// Every account a model of this release can use, plus any stored key.
    pub(super) async fn accounts(&self, a: &mut Access) -> Result<Vec<api::Account>> {
        type Stored = (
            String,
            i64,
            bool,
            Option<time::OffsetDateTime>,
            time::OffsetDateTime,
            bool,
        );
        // An account type this install does not offer is not shown, even
        // when a key for it was stored before.
        let stored: Vec<Stored> = sqlx::query_as("SELECT provider,revision,revoked,verified_at,replaced_at,login_lost_at IS NOT NULL FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider<>ALL($2)")
            .bind(a.scope.tenant_id).bind(self.withheld_providers()).fetch_all(&mut *a.tx).await?;
        let mut used: BTreeMap<&'static str, Vec<Role>> = BTreeMap::new();
        for role in Role::ALL {
            for m in self.role_current(a, role).await?.iter().flatten() {
                if let Some(provider) = self.account_provider(m) {
                    let roles = used.entry(provider).or_default();
                    if !roles.contains(&role) {
                        roles.push(role);
                    }
                }
            }
        }
        // How many roles each account has a model for.
        let mut covers: BTreeMap<String, usize> = BTreeMap::new();
        for role in Role::ALL {
            let accounts: BTreeSet<&'static str> = self
                .role_models(role)
                .iter()
                .filter_map(|m| self.account_provider(m))
                .collect();
            for provider in accounts {
                *covers.entry(provider.to_owned()).or_default() += 1;
            }
        }
        // An account with no model to show yet (its key's own list decides)
        // and one with a stored key are listed too.
        for provider in self.known_accounts() {
            covers.entry(provider.to_owned()).or_default();
        }
        for row in &stored {
            covers.entry(row.0.clone()).or_default();
        }
        // The account that covers the most roles comes first, then by name.
        let mut names: Vec<(String, usize)> = covers.into_iter().collect();
        names.sort_by(|x, y| (y.1, title(&x.0)).cmp(&(x.1, title(&y.0))));
        let pauses: Vec<(String,i64,time::OffsetDateTime,bool)> = sqlx::query_as("SELECT provider,credential_revision,paused_until,reset_known FROM memory_background_accounts WHERE tenant_id=$1 AND paused_until IS NOT NULL")
            .bind(a.scope.tenant_id).fetch_all(&mut *a.tx).await?;
        // Count durable waiting units once, by their current assignment. No
        // content or project identity leaves the account settings response.
        let work: Vec<(Value,i64)> = sqlx::query_as("WITH waiting AS (SELECT binding_id,memory_background_surface(kind,checkpoint,id) surface FROM memory_jobs WHERE state IN ('queued','running') AND reference->>'purpose'='learning' UNION ALL SELECT binding_id,CASE kind WHEN 'memory.agent_write_judge' THEN 'memory.distill_quality_judge' ELSE 'memory.distill' END FROM memory_learning_queue WHERE state='pending' AND expires_at>clock_timestamp() UNION ALL SELECT binding_id,'memory.usefulness_judge' FROM memory_feedback_judge_queue WHERE state='pending') SELECT m.active,count(*) FROM waiting w JOIN memory_provider_assignments m ON m.binding_id=w.binding_id AND m.surface=w.surface JOIN memory_facade_bindings b ON b.id=w.binding_id WHERE b.account_id=$1 AND m.active->>'state'='model' GROUP BY m.active")
            .bind(a.scope.tenant_id).fetch_all(&mut *a.tx).await?;
        let mut waiting: BTreeMap<String, i64> = BTreeMap::new();
        for (value, n) in work {
            if let Assignment::Model { selection } = serde_json::from_value(value)? {
                if let Some(provider) = self.account_provider(&selection) {
                    *waiting.entry(provider.into()).or_default() += n;
                }
            }
        }
        Ok(names
            .into_iter()
            .map(|(provider, _)| {
                let row = stored.iter().find(|s| s.0 == provider);
                let connected = row.is_some_and(|s| !s.2);
                api::Account {
                    background_pause: pauses
                        .iter()
                        .find(|p| p.0 == provider && p.1 == row.map_or(0, |s| s.1))
                        .filter(|_| connected)
                        .map(|p| api::BackgroundPause {
                            until: formatted(p.2),
                            reset_known: p.3,
                            waiting: waiting.get(&provider).copied().unwrap_or(0),
                        }),
                    title: title(&provider),
                    connection: connection(&provider),
                    sign_in_again: connected && row.is_some_and(|s| s.5),
                    connected,
                    verified: connected && row.is_some_and(|s| s.3.is_some()),
                    revision: row.map_or(0, |s| s.1),
                    verified_at: row.and_then(|s| s.3).filter(|_| connected).map(formatted),
                    replaced_at: row.map(|s| formatted(s.4)),
                    used_by: used.get(provider.as_str()).cloned().unwrap_or_default(),
                    provider,
                }
            })
            .collect())
    }
    async fn account(&self, a: &mut Access, provider: &str) -> Result<api::Account> {
        self.accounts(a)
            .await?
            .into_iter()
            .find(|x| x.provider == provider)
            .ok_or(Error::NotFound)
    }

    /// Connects or replaces the account's key. A key that models already use
    /// passes one live test first; a failed test leaves the stored key as is.
    pub(super) async fn connect_account(
        &self,
        a: &mut Access,
        provider: &str,
        expected: i64,
        key: String,
        effect: Uuid,
    ) -> Result<api::AccountChange> {
        if !valid_provider(provider) || !self.known_accounts().contains(provider) {
            return Err(Error::NotFound);
        }
        let material = Material(key.into_bytes());
        if material.0.is_empty()
            || material.0.len() > 8192
            || !material.0.iter().all(u8::is_ascii_graphic)
        {
            return Err(Error::Invalid);
        }
        // The vendor's free key check runs only where the spend policies
        // list its address; connecting the account here admits it.
        let check = self
            .adapters
            .values()
            .find_map(|adapter| adapter.key_check(provider));
        if let Some(model) = &check {
            self.admit_now(a, ("account", provider), &[model]).await?;
        }
        let first = !self.connected_accounts(a).await?.contains(provider);
        let result = self
            .replace_account_credential(a, provider, expected, material, effect)
            .await?;
        let changed = result["replaced"] == true;
        // The provider accepted the key on its own free check; no model ran.
        let accepted =
            changed && result["key_check"] == "passed" && result["usage_receipt"].is_null();
        let tested = if !changed {
            api::Tested::Failed
        } else if result["verified"] == true {
            api::Tested::Passed
        } else {
            api::Tested::Skipped
        };
        Ok(api::AccountChange {
            contract: CONTRACT.into(),
            changed,
            tested,
            message: match tested {
                api::Tested::Passed if accepted => {
                    "Connected. The provider accepted this key, and every project uses it on its next call."
                }
                api::Tested::Passed => {
                    "Connected after a passing live test. Every project uses this key on its next call."
                }
                api::Tested::Skipped => {
                    "Saved. No model uses this account yet, so the key is checked by the first model test."
                }
                api::Tested::Failed if first => "The provider did not accept this key, so it was not saved.",
                api::Tested::Failed => {
                    "The new key failed its live test. The key in use is unchanged."
                }
            }
            .into(),
            next_action: match tested {
                api::Tested::Passed if accepted && first => {
                    Some("Pick a model that uses this account and test it.".into())
                }
                api::Tested::Passed => None,
                api::Tested::Skipped => Some("Pick a model that uses this account and test it.".into()),
                api::Tested::Failed => Some("Check the key and connect again.".into()),
            },
            account: self.account(a, provider).await?,
        })
    }

    /// Tests the stored key with one bounded call through a model in use.
    pub(super) async fn test_account(
        &self,
        a: &mut Access,
        provider: &str,
        expected: i64,
        effect: Uuid,
    ) -> Result<api::AccountChange> {
        let tenant = a.scope.tenant_id;
        let revision: i64 = sqlx::query_scalar("SELECT revision FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider=$2 AND NOT revoked")
            .bind(tenant).bind(provider).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        if revision != expected {
            return Err(Error::Conflict);
        }
        let Some((s, active, m)) = self.account_probe(a, provider).await? else {
            return Err(Error::Untestable);
        };
        let material = self.account_material(&mut a.tx, tenant, provider).await?;
        let passed = self
            .probe(a, s, active, &m, &material, effect)
            .await
            .is_ok();
        // Only the verified mark moves; the key and its revision do not.
        sqlx::query("UPDATE memory_provider_account_credentials SET verified_at=CASE WHEN $4 THEN clock_timestamp() END WHERE tenant_id=$1 AND provider=$2 AND revision=$3 AND NOT revoked")
            .bind(tenant).bind(provider).bind(revision).bind(passed).execute(&mut *a.tx).await?;
        Ok(api::AccountChange {
            contract: CONTRACT.into(),
            changed: false,
            tested: if passed {
                api::Tested::Passed
            } else {
                api::Tested::Failed
            },
            message: match (passed, connection(provider) == api::Connection::DeviceLogin) {
                (true, false) => "The stored key works.",
                (true, true) => "The stored sign-in works.",
                (false, false) => "The stored key failed its live test.",
                (false, true) => "The stored sign-in failed its live test.",
            }
            .into(),
            next_action: (!passed).then(|| {
                if connection(provider) == api::Connection::DeviceLogin {
                    "Sign in again.".into()
                } else {
                    "Replace the key for this account.".into()
                }
            }),
            account: self.account(a, provider).await?,
        })
    }

    /// The device sign-in of an account that is connected by one: `GET`
    /// reads it, `POST` starts one or returns the one waiting, `DELETE`
    /// cancels it. The link and code are in the reply only while it waits.
    pub(super) async fn account_login(
        &self,
        a: &mut Access,
        method: &str,
        provider: &str,
    ) -> Result<api::AccountLogin> {
        let login = match provider {
            CODEX_SUBSCRIPTION if self.codex.is_some() => self.codex_login(a, method).await?,
            CLAUDE_SUBSCRIPTION
                if self.claude_login.is_some() && self.known_accounts().contains(provider) =>
            {
                self.claude_login(a, method).await?
            }
            _ => return Err(Error::NotFound),
        };
        let text = |name: &str| login[name].as_str().map(str::to_owned);
        Ok(api::AccountLogin {
            contract: CONTRACT.into(),
            login: api::Login {
                state: match login["state"].as_str() {
                    Some("pending") => api::LoginState::Pending,
                    Some("approved") => api::LoginState::Approved,
                    Some("expired") => api::LoginState::Expired,
                    Some("failed") => api::LoginState::Failed,
                    _ => api::LoginState::None,
                },
                id: login["id"].as_str().and_then(|id| id.parse().ok()),
                verification_url: text("verification_url"),
                user_code: text("user_code"),
                expires_at: text("expires_at"),
                needs_code: login["needs_code"] == true,
                message: text("message").unwrap_or_else(|| "No sign-in is in progress.".into()),
            },
            // Read after the sign-in: an approval is stored by then.
            account: self.account(a, provider).await?,
        })
    }

    /// The code Claude showed the owner. The CLI turns it into a setup
    /// token, connected exactly as a pasted one, test included.
    pub(super) async fn account_login_code(
        &self,
        a: &mut Access,
        provider: &str,
        expected: i64,
        code: &str,
        effect: Uuid,
    ) -> Result<api::AccountChange> {
        if provider != CLAUDE_SUBSCRIPTION || !self.known_accounts().contains(provider) {
            return Err(Error::NotFound);
        }
        let (id, token) = match self.claude_login_code(a, code).await? {
            Ok(done) => done,
            Err(crate::memory::providers::generation::LoginRefusal::NotWaiting) => {
                return Err(Error::Conflict)
            }
            Err(crate::memory::providers::generation::LoginRefusal::Refused) => {
                return Ok(api::AccountChange {
                    contract: CONTRACT.into(),
                    changed: false,
                    tested: api::Tested::Failed,
                    message: "Claude did not accept that code.".into(),
                    next_action: Some("Start the sign-in again and paste the newest code.".into()),
                    account: self.account(a, provider).await?,
                })
            }
        };
        let change = self
            .connect_account(a, provider, expected, token, effect)
            .await;
        self.claude_login_saved(a, id, change.as_ref().is_ok_and(|c| c.changed));
        change
    }

    pub(super) async fn remove_account(
        &self,
        a: &mut Access,
        provider: &str,
        expected: i64,
    ) -> Result<api::AccountChange> {
        self.revoke_account_credential(a, provider, expected)
            .await?;
        Ok(api::AccountChange {
            contract: CONTRACT.into(),
            changed: true,
            tested: api::Tested::Skipped,
            message: if connection(provider) == api::Connection::DeviceLogin {
                "Removed. The stored sign-in is erased and every project stops using this account at once."
            } else {
                "Removed. The stored key is erased and every project stops using this account at once."
            }
            .into(),
            next_action: None,
            account: self.account(a, provider).await?,
        })
    }
}
