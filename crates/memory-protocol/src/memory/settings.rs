//! Account-level settings contract (EX-31): accounts, four model roles,
//! status, usage and change history for every project of one account. Key
//! material is accepted by `ConnectAccount` only and appears in no reply.
use super::providers::{roles::Role, Placement};
use crate::Uuid;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CONTRACT: &str = "tricktic.memory.settings.v1";
/// Paths below are relative to this prefix.
pub const PREFIX: &str = "/api/memory/v1/settings/account";
/// The choice that switches a role's model off.
pub const OFF: &str = "off";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ModelRef {
    /// Opaque choice ID, as listed by the role's choices.
    pub choice: String,
    pub provider: String,
    pub model: String,
    /// The provider's own name for the model, when its list gives one.
    pub name: Option<String>,
}
/// The provider's list price in micro-USD per million tokens.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub input_microusd_per_million_tokens: u64,
    pub output_microusd_per_million_tokens: u64,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RoleState {
    Working,
    Failing,
    Off,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DraftState {
    Untested,
    Passed,
    Failed,
    /// Passed, but more than fifteen minutes ago; test again before applying.
    Expired,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub choice: String,
    pub model: Option<ModelRef>,
    pub state: DraftState,
    pub tested_at: Option<String>,
    pub expires_at: Option<String>,
    pub reason: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Following {
    pub total: i64,
    pub following: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RoleStatus {
    pub role: Role,
    pub title: String,
    pub summary: String,
    /// The engine jobs this role's model runs.
    pub jobs: Vec<String>,
    /// Pass as the expected revision of draft, test and apply.
    pub revision: i64,
    pub model: Option<ModelRef>,
    /// The role's jobs use different models; applying a choice sets one.
    pub mixed: bool,
    pub account: Option<String>,
    /// The model in use is billed by a flat subscription, not per call.
    pub flat_rate: bool,
    pub state: RoleState,
    /// One plain sentence, present when the role is failing.
    pub reason: Option<String>,
    pub last_success: Option<String>,
    pub calls_today: i64,
    pub failed_today: i64,
    pub metered_microusd_today: i64,
    pub draft: Option<Draft>,
    pub projects: Following,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub id: String,
    pub provider: String,
    pub model: String,
    /// The provider's own name for the model, when its list gives one.
    pub name: Option<String>,
    /// The provider's list price, when it reports one. Absent for a flat
    /// subscription and for a model the provider lists without a price.
    pub price: Option<Price>,
    pub account: Option<String>,
    pub account_connected: bool,
    /// False only when the model would still be refused after the owner tests
    /// it: testing a choice admits its endpoint and region (ADR 0002).
    pub policy_allowed: bool,
    /// Why, in one sentence, when `policy_allowed` is false.
    #[serde(default)]
    pub policy_reason: Option<String>,
    pub placement: Placement,
    pub flat_rate: bool,
    pub current: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleDetail {
    pub contract: String,
    pub role: RoleStatus,
    pub choices: Vec<Choice>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetDraft {
    /// A choice ID, or `off`.
    pub choice: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub job: String,
    pub verified: bool,
    pub state: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleTest {
    pub contract: String,
    pub verified: bool,
    pub message: String,
    pub checks: Vec<Check>,
    pub role: RoleStatus,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleChange {
    pub contract: String,
    pub message: String,
    pub role: RoleStatus,
    /// Present when the change started a re-index.
    pub index: Option<Index>,
}

/// How the owner connects an account.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Connection {
    /// A pasted API key.
    ApiKey,
    /// A pasted subscription setup token.
    SetupToken,
    /// A link and a one-time code the owner approves in their own browser.
    DeviceLogin,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BackgroundPause {
    pub until: String,
    pub reset_known: bool,
    pub waiting: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Account {
    pub provider: String,
    pub title: String,
    pub connection: Connection,
    pub connected: bool,
    /// The provider ended a device login; a new sign-in replaces it.
    pub sign_in_again: bool,
    /// The stored key passed a live test.
    pub verified: bool,
    /// Pass as the expected revision of connect, test and remove (0 when
    /// the account has never been connected).
    pub revision: i64,
    pub verified_at: Option<String>,
    pub replaced_at: Option<String>,
    pub used_by: Vec<Role>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_pause: Option<BackgroundPause>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Accounts {
    pub contract: String,
    pub accounts: Vec<Account>,
}
/// Write-only. The key is sealed on arrival and never returned.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectAccount {
    pub key: String,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Tested {
    Passed,
    Failed,
    /// No model uses the account yet; the first role test checks the key.
    Skipped,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountChange {
    pub contract: String,
    /// False when a failed test left the stored key untouched.
    pub changed: bool,
    pub tested: Tested,
    pub message: String,
    pub next_action: Option<String>,
    pub account: Account,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LoginState {
    /// No sign-in is in progress.
    None,
    Pending,
    Approved,
    /// The code ran out before it was approved.
    Expired,
    Failed,
}
/// One device sign-in. The link and code are present only while pending.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Login {
    pub state: LoginState,
    pub id: Option<Uuid>,
    pub verification_url: Option<String>,
    pub user_code: Option<String>,
    pub expires_at: Option<String>,
    /// The provider shows the owner a code to paste back here (Claude),
    /// rather than asking them to enter one shown here (Codex). Present only
    /// when true, so replies to older clients are unchanged.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_code: bool,
    pub message: String,
}
/// Write-only: the code a sign-in by link and code asks the owner to paste.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginCode {
    pub code: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountLogin {
    pub contract: String,
    pub account: Account,
    pub login: Login,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IndexState {
    /// No account-wide re-index has been started.
    Idle,
    Running,
    Ready,
    Failed,
    Cancelled,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct IndexProjects {
    pub total: i64,
    pub ready: i64,
    pub indexing: i64,
    pub waiting: i64,
    pub blocked: i64,
    pub failed: i64,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct IndexMemories {
    pub total: i64,
    pub indexed: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct IndexProblem {
    pub project: String,
    pub state: String,
    pub reason: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Index {
    pub state: IndexState,
    /// Pass as the expected revision of cancel and start.
    pub revision: i64,
    pub model: Option<ModelRef>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub projects: IndexProjects,
    pub memories: IndexMemories,
    /// Up to fifty projects that are blocked or failed.
    pub problems: Vec<IndexProblem>,
    pub message: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexView {
    pub contract: String,
    pub index: Index,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Switch {
    On,
    Off,
    /// Some projects differ; setting the switch brings every project in line.
    Mixed,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkerProjects {
    pub total: i64,
    pub models_on: i64,
    pub cloud_on: i64,
}
/// Whether background jobs may call models at all, and cloud models.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Worker {
    /// Pass as the expected revision of a change.
    pub revision: i64,
    pub models: Switch,
    pub cloud: Switch,
    pub projects: WorkerProjects,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerView {
    pub contract: String,
    pub worker: Worker,
    pub message: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetWorker {
    pub models: bool,
    pub cloud: bool,
    /// Limit the change to these projects (binding IDs); omitted for all.
    #[serde(default)]
    pub only: Option<Vec<Uuid>>,
}

/// First-run checklist: connect an account, pick models, test.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    pub account_connected: bool,
    pub models_chosen: bool,
    pub working: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overview {
    pub contract: String,
    pub roles: Vec<RoleStatus>,
    pub accounts: Vec<Account>,
    pub worker: Worker,
    pub index: Index,
    pub setup: Setup,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct UsageRow {
    /// UTC calendar day, `YYYY-MM-DD`.
    pub day: String,
    /// A role key, or `other` for jobs outside the four roles.
    pub role: String,
    pub calls: i64,
    pub failed: i64,
    /// Unsent local admissions refused by each configured limit.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub concurrency_refusals: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub hourly_refusals: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub spend_refusals: i64,
    /// Provider-reported or estimated cost of metered calls.
    pub metered_microusd: i64,
    /// Calls billed by a flat subscription; they add no metered cost.
    pub flat_rate_calls: i64,
    /// Metered calls whose cost the provider did not report.
    pub unknown_cost_calls: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    pub contract: String,
    pub days: i64,
    pub time_zone: String,
    pub rows: Vec<UsageRow>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Actor {
    pub id: Uuid,
    pub kind: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HistoryEntry {
    pub id: i64,
    /// `account`, `model`, `index` or `worker`.
    pub kind: String,
    /// The account provider, role key, or `all`.
    pub subject: String,
    pub action: String,
    /// Non-secret details such as the model before and after.
    pub detail: Value,
    pub actor: Actor,
    pub changed_at: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    pub contract: String,
    pub items: Vec<HistoryEntry>,
    pub partial: bool,
    pub limit: i64,
    pub next_cursor: Option<i64>,
}
/// The error body of every refused request.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Refusal {
    pub code: String,
    pub message: String,
    pub request_id: Uuid,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

/// Service-owned CLI maintenance; additive to the v1 account contract.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum CliPolicy {
    #[default]
    FollowLatest,
    Stay {
        version: String,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CliStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<CliStorage>,
    pub managed: bool,
    pub policy: CliPolicy,
    pub revision: i64,
    pub in_use: Option<String>,
    pub last_check: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_outcome: Option<String>,
    pub candidate: Option<String>,
    pub reason: Option<String>,
    pub refused: bool,
}

/// Last cleanup observation; byte counts are logical file lengths, not allocated blocks.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CliStorage {
    pub retained_packages: u64,
    pub retained_bytes: u64,
    pub removed_packages: u64,
    pub removed_bytes: u64,
    pub deferred: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! fixture {
        ($name:literal) => {
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../docs/specs/fixtures/memory-settings/",
                $name
            ))
        };
    }
    fn parse<T: serde::de::DeserializeOwned + Serialize>(text: &str) -> Value {
        // A fixture must be exactly a reply of its type: unknown or missing
        // fields fail here, and nothing is dropped on the way back out.
        let typed: T = serde_json::from_str(text).unwrap();
        let value: Value = serde_json::from_str(text).unwrap();
        assert_eq!(serde_json::to_value(&typed).unwrap(), value);
        value
    }

    #[test]
    fn published_fixtures_are_replies_of_this_contract() {
        let mut all = vec![
            parse::<Overview>(fixture!("overview.json")),
            parse::<Overview>(fixture!("overview-first-run.json")),
            parse::<Accounts>(fixture!("accounts.json")),
            parse::<AccountChange>(fixture!("account-connected.json")),
            parse::<AccountChange>(fixture!("account-test-failed.json")),
            parse::<AccountLogin>(fixture!("account-login-pending.json")),
            parse::<AccountLogin>(fixture!("account-login-approved.json")),
            parse::<RoleDetail>(fixture!("role-writer.json")),
            parse::<RoleDetail>(fixture!("role-search.json")),
            parse::<RoleTest>(fixture!("role-test-passed.json")),
            parse::<RoleTest>(fixture!("role-test-failed.json")),
            parse::<RoleChange>(fixture!("role-applied.json")),
            parse::<RoleChange>(fixture!("role-search-applied.json")),
            parse::<IndexView>(fixture!("index-running.json")),
            parse::<IndexView>(fixture!("index-cancelled.json")),
            parse::<WorkerView>(fixture!("worker.json")),
            parse::<Usage>(fixture!("usage.json")),
            parse::<History>(fixture!("history.json")),
        ];
        for refusal in [
            fixture!("error-test-required.json"),
            fixture!("error-revision-conflict.json"),
            fixture!("error-not-owner.json"),
        ] {
            all.push(parse::<Refusal>(refusal));
        }
        for value in &all {
            if value.get("code").is_none() {
                assert_eq!(value["contract"], CONTRACT);
            }
            // Fixtures are invented and hold no key material.
            let text = value.to_string();
            assert!(!text.contains("sk-") && !text.contains("\"key\""));
        }
        let requests: Value = serde_json::from_str(fixture!("requests.json")).unwrap();
        let connect: ConnectAccount =
            serde_json::from_value(requests["connect_account"]["body"].clone()).unwrap();
        assert!(connect.key.starts_with("example-"));
        serde_json::from_value::<SetDraft>(requests["set_draft"]["body"].clone()).unwrap();
        serde_json::from_value::<SetWorker>(requests["set_worker"]["body"].clone()).unwrap();
    }
    #[test]
    fn refused_cli_example_round_trips_and_policy_rejects_unknown_fields() {
        let text = include_str!("../../../../docs/specs/fixtures/memory-settings/cli-refused.json");
        let value: Value = serde_json::from_str(text).unwrap();
        let status: CliStatus = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(status).unwrap(), value);
        assert!(serde_json::from_value::<CliPolicy>(
            serde_json::json!({"mode":"stay","version":"1.0","executable":"/tmp/untrusted"})
        )
        .is_err());
    }
}
