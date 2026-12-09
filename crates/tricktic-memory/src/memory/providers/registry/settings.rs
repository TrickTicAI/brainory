//! EX-31 account-level settings: accounts, the four model roles, status,
//! usage and change history for every project of the account at once. Built
//! on the sealed account keys (EX-17), the per-surface draft/test/apply and
//! the account defaults every project follows (EX-18). Owner only; the
//! per-project management routes are unchanged.
use super::account::owner;
use super::*;
use crate::memory::providers::{catalog, embeddings};
use crate::memory::retrieval::models;
use crate::memory::store::items::formatted;
use memory_protocol::memory::{
    providers::roles::Role, settings as api, settings::CONTRACT, ActorKind, Dispatch,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

mod accounts;
mod backup;
mod cli;
mod index;
mod roles;
mod status;
mod worker;

/// The vector size recall cutoffs are calibrated for (EX-09). Search choices
/// use it; another size would be an uncalibrated space.
const SEARCH_DIMENSIONS: u64 = 1024;

fn reply<T: serde::Serialize>(value: T) -> Result<Value> {
    Ok(serde_json::to_value(value)?)
}
fn empty(body: &Value) -> bool {
    body.is_null() || body == &json!({})
}
/// One `name=<integer>` query, or none.
fn number(query: Option<&str>, name: &str) -> Result<Option<i64>> {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return Ok(None);
    };
    query
        .strip_prefix(name)
        .and_then(|rest| rest.strip_prefix('='))
        .filter(|v| !v.is_empty() && v.len() <= 18 && v.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|v| v.parse().ok())
        .map(Some)
        .ok_or(Error::Invalid)
}
fn bare(m: &Model) -> Model {
    let mut m = m.clone();
    // A key reference applied before EX-17 is not a different model.
    m.credential = None;
    m
}
/// Stable opaque ID of one selectable model: the same model, endpoint and
/// region always yield the same ID.
fn choice_id(m: &Model) -> String {
    let digest = Sha256::digest(serde_json::to_vec(&bare(m)).unwrap_or_default());
    format!("{}.{}", m.provider, hex::encode(&digest[..6]))
}
/// Change history: who changed an account or a model, and when. `detail`
/// carries model names and counts, never key material.
pub(super) async fn record(
    a: &mut Access,
    kind: &str,
    subject: &str,
    action: &str,
    detail: Value,
) -> Result<()> {
    record_in(&mut a.tx, &a.scope, kind, subject, action, detail).await
}
/// The same line, written in the transaction that makes the change.
pub(super) async fn record_in(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    scope: &Scope,
    kind: &str,
    subject: &str,
    action: &str,
    detail: Value,
) -> Result<()> {
    let actor = if scope.actor_kind == ActorKind::Owner {
        "owner"
    } else {
        "agent"
    };
    sqlx::query("INSERT INTO memory_account_settings_history(account_id,actor_id,actor_kind,binding_id,kind,subject,action,detail) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
        .bind(scope.tenant_id).bind(scope.actor_id).bind(actor).bind(scope.binding_id).bind(kind).bind(subject).bind(action).bind(detail).execute(&mut **tx).await?;
    Ok(())
}
/// A default promoted through the per-project route is a model change too.
pub(super) async fn record_default(a: &mut Access, s: Surface, promoted: &Value) -> Result<()> {
    let Some(role) = Role::of(s) else {
        return Ok(());
    };
    let model = promoted["assignment"]["selection"]["model"].clone();
    let detail = json!({"job":s.key(),"model":model,"default_revision":promoted["revision"]});
    record(a, "model", role.key(), "applied", detail).await
}

impl Providers {
    /// The provider's own entry for a model (EX-32): the live list for a
    /// Writer or Judge model, the release's listed name for Search and Ranking.
    fn listed(&self, m: &Model) -> Option<catalog::Listed> {
        let book = self.catalog.as_ref()?;
        if let Some(source) = self.adapters.get(&m.provider)?.listing() {
            return book.listed(source, &m.model);
        }
        let surface = match m.capability {
            Capability::Embedding => Surface::Embedding,
            Capability::Rerank => Surface::Rerank,
            Capability::StructuredGeneration => return None,
        };
        let (source, model) = models::shipped(surface, &m.provider)?.listed_as?;
        book.listed(source, model)
    }
    fn model_ref(&self, m: &Model) -> api::ModelRef {
        api::ModelRef {
            choice: choice_id(m),
            provider: m.provider.clone(),
            model: m.model.clone(),
            name: self.listed(m).map(|l| l.name),
        }
    }
    fn flat_rate(&self, m: &Model) -> bool {
        self.adapters
            .get(&m.provider)
            .is_some_and(|adapter| adapter.flat_rate(m))
    }
    pub(super) async fn account_settings(
        &self,
        a: &mut Access,
        r: &Dispatch,
        path: &str,
        revision: i64,
        effect: Uuid,
    ) -> Result<Value> {
        owner(a)?;
        let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let query = r.query.as_deref().filter(|q| !q.is_empty());
        let plain = query.is_none();
        let role = |key: &str| Role::from_key(key).ok_or(Error::NotFound);
        match (r.method.as_str(), segments.as_slice()) {
            ("GET", ["overview"]) if plain => reply(self.overview(a).await?),
            ("GET", ["accounts"]) if plain => reply(api::Accounts {
                contract: CONTRACT.into(),
                accounts: self.accounts(a).await?,
            }),
            (method @ ("GET" | "PUT"), ["accounts", provider, "cli"]) if plain => {
                self.cli_policy(a, provider, method, revision, &r.body)
                    .await
            }
            ("PUT", ["accounts", provider]) if plain => {
                let body: api::ConnectAccount = serde_json::from_value(r.body.clone())?;
                reply(
                    self.connect_account(a, provider, revision, body.key, effect)
                        .await?,
                )
            }
            ("POST", ["accounts", provider, "test"]) if plain && empty(&r.body) => {
                reply(self.test_account(a, provider, revision, effect).await?)
            }
            ("DELETE", ["accounts", provider]) if plain && empty(&r.body) => {
                reply(self.remove_account(a, provider, revision).await?)
            }
            // A sign-in changes nothing stored until the provider approves
            // it, so its revision header is not compared.
            (method @ ("GET" | "POST" | "DELETE"), ["accounts", provider, "login"])
                if plain && empty(&r.body) =>
            {
                reply(self.account_login(a, method, provider).await?)
            }
            // The code a sign-in by link and code asks for (Claude). The token
            // it yields replaces the stored one, so the revision is compared.
            ("PUT", ["accounts", provider, "login"]) if plain => {
                let body: api::LoginCode = serde_json::from_value(r.body.clone())?;
                reply(
                    self.account_login_code(a, provider, revision, &body.code, effect)
                        .await?,
                )
            }
            ("GET", ["roles", key, "fallback"]) if plain => self.backup_view(a, role(key)?).await,
            ("PUT", ["roles", key, "fallback"]) if plain => {
                let body = serde_json::from_value(r.body.clone())?;
                self.set_backup(a, role(key)?, revision, body).await
            }
            ("GET", ["roles", key]) if plain => reply(self.role_detail(a, role(key)?).await?),
            ("PUT", ["roles", key, "draft"]) if plain => {
                let body: api::SetDraft = serde_json::from_value(r.body.clone())?;
                reply(
                    self.draft_role(a, role(key)?, revision, &body.choice)
                        .await?,
                )
            }
            ("POST", ["roles", key, "test"]) if plain && empty(&r.body) => {
                reply(self.test_role(a, role(key)?, revision, effect).await?)
            }
            ("POST", ["roles", key, "apply"]) if plain && empty(&r.body) => {
                reply(self.apply_role(a, role(key)?, revision).await?)
            }
            ("GET", ["index"]) if plain => reply(api::IndexView {
                contract: CONTRACT.into(),
                index: self.index_view(a).await?,
            }),
            ("POST", ["index", action @ ("cancel" | "start")]) if plain && empty(&r.body) => {
                if *action == "cancel" {
                    self.cancel_index(a, revision).await?;
                } else {
                    self.start_index(a, Some(revision)).await?;
                }
                reply(api::IndexView {
                    contract: CONTRACT.into(),
                    index: self.index_view(a).await?,
                })
            }
            ("POST", ["limits", "upgrade"]) if plain && empty(&r.body) => {
                self.upgrade_limits(a).await
            }
            ("GET", ["usage"]) => {
                let days = number(query, "days")?.unwrap_or(14);
                if !(1..=90).contains(&days) {
                    return Err(Error::Invalid);
                }
                reply(self.usage(a, days).await?)
            }
            ("GET", ["history"]) => reply(self.history(a, number(query, "after")?).await?),
            ("GET", ["worker"]) if plain => reply(self.worker_view(a).await?),
            ("PUT", ["worker"]) if plain => {
                let body: api::SetWorker = serde_json::from_value(r.body.clone())?;
                self.set_worker(a, revision, body).await?;
                reply(self.worker_view(a).await?)
            }
            _ => Err(Error::NotFound),
        }
    }

    /// Every model this release offers for a role: an installed adapter's
    /// reviewed catalog entry that covers all of the role's jobs.
    fn role_models(&self, role: Role) -> Vec<Model> {
        let mut found = Vec::new();
        for (id, adapter) in self.adapters.iter() {
            for entry in adapter.catalog() {
                if entry.capability != role.capability() {
                    continue;
                }
                for endpoint in &entry.endpoints {
                    let mut m = Model {
                        provider: id.clone(),
                        model: entry.model.clone(),
                        model_revision: entry.revision.clone(),
                        catalog_revision: entry.catalog_revision.clone(),
                        parameters: BTreeMap::new(),
                        capability: entry.capability,
                        placement: endpoint.placement,
                        endpoint: endpoint.url.clone(),
                        region: endpoint.region.clone(),
                        credential: None,
                        space: None,
                    };
                    if role == Role::Search {
                        m.parameters
                            .insert("dimensions".into(), json!(SEARCH_DIMENSIONS));
                        let Ok(space) = embeddings::space::identity(&m) else {
                            continue;
                        };
                        m.space = Some(space);
                    }
                    let modes = adapter.generation_modes(&m);
                    let assignment = Assignment::Model {
                        selection: Box::new(m.clone()),
                    };
                    if role.modes().iter().all(|mode| modes.contains(mode))
                        && role
                            .surfaces()
                            .iter()
                            .all(|s| self.validate_assignment(*s, &assignment).is_ok())
                    {
                        found.push(m);
                    }
                }
            }
        }
        found
    }
    /// Account providers a model of this release can use, and the accounts
    /// whose own live list is where an installed adapter's models come from:
    /// those have no model to show until their key is connected.
    fn known_accounts(&self) -> BTreeSet<&'static str> {
        let listed = self
            .adapters
            .values()
            .filter_map(|adapter| self.catalog.as_ref()?.credential(adapter.listing()?));
        Role::ALL
            .into_iter()
            .flat_map(|role| self.role_models(role))
            .filter_map(|m| self.account_provider(&m))
            .chain(listed)
            .collect()
    }
    async fn connected_accounts(&self, a: &mut Access) -> Result<BTreeSet<String>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT provider FROM memory_provider_account_credentials WHERE tenant_id=$1 AND NOT revoked",
        )
        .bind(a.scope.tenant_id)
        .fetch_all(&mut *a.tx)
        .await?;
        Ok(rows.into_iter().collect())
    }
    /// The tenant spend policy and the calling project's, where each exists.
    async fn policies(&self, a: &mut Access) -> Result<[Option<Policy>; 2]> {
        let mut policies = [None, None];
        for (id, policy) in [a.scope.tenant_id, a.scope.binding_id]
            .into_iter()
            .zip(&mut policies)
        {
            let p: Option<Value> = sqlx::query_scalar(
                "SELECT policy FROM memory_provider_policies WHERE tenant_id=$1 AND scope_id=$2",
            )
            .bind(a.scope.tenant_id)
            .bind(id)
            .fetch_optional(&mut *a.tx)
            .await?;
            *policy = p.map(serde_json::from_value).transpose()?;
        }
        Ok(policies)
    }
    /// The owner testing a model, or connecting a key, admits it (ADR 0002).
    /// Committed on its own before any provider call: each call's admission
    /// reads the policies in its own transaction.
    async fn admit_now(&self, a: &Access, subject: (&str, &str), models: &[&Model]) -> Result<()> {
        if models.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        for m in models {
            self.admit(&mut tx, &a.scope, subject, m).await?;
        }
        tx.commit().await?;
        Ok(())
    }
    /// What the account uses for one surface: its default, else what the
    /// calling project uses.
    async fn account_assignment(&self, a: &mut Access, s: Surface) -> Result<Assignment> {
        let default: Option<Value> = sqlx::query_scalar(
            "SELECT assignment FROM memory_account_model_defaults WHERE account_id=$1 AND surface=$2",
        )
        .bind(a.scope.tenant_id)
        .bind(s.key())
        .fetch_optional(&mut *a.tx)
        .await?;
        let value = match default {
            Some(value) => Some(value),
            None => sqlx::query_scalar(
                "SELECT active FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2",
            )
            .bind(a.scope.binding_id)
            .bind(s.key())
            .fetch_optional(&mut *a.tx)
            .await?,
        };
        Ok(match value {
            Some(value) => serde_json::from_value(value)?,
            None => default_assignment(s),
        })
    }
    /// The role's current models, one per job, without key references.
    async fn role_current(&self, a: &mut Access, role: Role) -> Result<Vec<Option<Model>>> {
        let mut models = Vec::new();
        for s in role.surfaces() {
            models.push(match self.account_assignment(a, *s).await? {
                Assignment::Model { selection } => Some(bare(&selection)),
                _ => None,
            });
        }
        Ok(models)
    }
}
