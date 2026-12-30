//! One sealed model credential per account and provider (EX-17). Every
//! project's model surfaces resolve it at admission, so replacing it is one
//! tested operation that reaches every project on its next call. Assignments
//! made before EX-17 still name a per-project copy; that non-secret reference
//! is kept for history and ignored.
use super::super::credentials::{
    valid_provider, Material, CLAUDE_SUBSCRIPTION, CODEX_SUBSCRIPTION,
};
use super::*;
use crate::memory::ports::Permit;
use memory_protocol::memory::{
    jobs::{Purpose, Reference},
    providers::generation::Mode,
    ActorKind,
};
use sqlx::{Postgres, Transaction};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn expansion_probe() -> Value {
    json!({"prompt":"Synthetic memory query-expansion connection check.","schema_revision":"memory.query_expansion.v1"})
}
/// The account owner manages account keys from any of the account's projects.
pub(super) fn owner(a: &Access) -> Result<()> {
    if a.scope.actor_kind == ActorKind::Owner {
        Ok(())
    } else {
        Err(Error::Denied)
    }
}
/// The setup state a failed connection test reports.
pub(super) fn health(e: &Error) -> &'static str {
    match e {
        Error::Quota | Error::Busy => "quota",
        Error::Timeout => "timeout",
        Error::Denied => "policy",
        Error::NotFound => "credentials",
        _ => "unavailable",
    }
}
impl Providers {
    /// Account types this build does not present: Claude subscription is a
    /// personal-install option, absent wherever its adapter is not installed.
    pub(super) fn withheld_providers(&self) -> Vec<&'static str> {
        if self.adapters.contains_key(CLAUDE_SUBSCRIPTION) {
            vec![]
        } else {
            vec![CLAUDE_SUBSCRIPTION]
        }
    }
    /// The account provider whose key this model's calls use, if any.
    pub(in crate::memory::providers) fn account_provider(&self, m: &Model) -> Option<&'static str> {
        self.adapters.get(&m.provider).and_then(|a| a.credential(m))
    }
    /// Opens the current account key for one admission, under a share lock.
    pub(super) async fn account_material(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        tenant: Uuid,
        provider: &str,
    ) -> Result<Material> {
        let (id, revision, sealed): (Uuid, i64, Vec<u8>) = sqlx::query_as("SELECT id,revision,sealed FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider=$2 AND NOT revoked FOR SHARE")
            .bind(tenant).bind(provider).fetch_optional(&mut **tx).await?.ok_or(Error::NotFound)?;
        self.custody
            .open_account(tenant, provider, id, revision, &sealed)
    }
    /// The key a live model list is read with, or `None` when the account
    /// is not connected. A login its provider renews is read from custody by
    /// the list itself, so its row is only checked here, never held.
    pub(super) async fn listing_key(
        &self,
        a: &mut Access,
        book: &crate::memory::providers::catalog::Book,
        source: &str,
    ) -> Result<Option<Material>> {
        let Some(provider) = book.credential(source) else {
            return Ok(None);
        };
        if book.reads_custody(source) {
            let held: Option<Uuid> = sqlx::query_scalar("SELECT id FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider=$2 AND NOT revoked")
                .bind(a.scope.tenant_id).bind(provider).fetch_optional(&mut *a.tx).await?;
            return Ok(held.map(|_| Material(Vec::new())));
        }
        match self
            .account_material(&mut a.tx, a.scope.tenant_id, provider)
            .await
        {
            Ok(key) => Ok(Some(key)),
            Err(Error::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }
    /// Whether the model still has a usable account key. A replacement keeps
    /// in-flight calls on the key they were admitted with; only revocation
    /// cancels them.
    pub(in crate::memory::providers) async fn account_live(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        tenant: Uuid,
        m: &Model,
    ) -> Result<bool> {
        Ok(self.account_key(tx, tenant, m).await?.is_some())
    }
    /// Which stored key the model's calls use: its row and revision, never the
    /// key. `None` means there is no usable key; a model without one is nil.
    pub(in crate::memory::providers) async fn account_key(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        tenant: Uuid,
        m: &Model,
    ) -> Result<Option<(Uuid, i64)>> {
        let Some(provider) = self.account_provider(m) else {
            return Ok(Some((Uuid::nil(), 0)));
        };
        // A renewing login is rewritten in place during calls; its row is
        // checked but not held, so a long call never blocks the renewal.
        let renews = self
            .adapters
            .get(&m.provider)
            .is_some_and(|a| a.renews_credential(m));
        Ok(sqlx::query_as(if renews {
            "SELECT id,revision FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider=$2 AND NOT revoked"
        } else {
            "SELECT id,revision FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider=$2 AND NOT revoked FOR SHARE"
        })
        .bind(tenant)
        .bind(provider)
        .fetch_optional(&mut **tx)
        .await?)
    }
    pub(super) async fn account_credentials(&self, a: &mut Access) -> Result<Value> {
        // A build that does not offer Claude subscription does not show it.
        let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('provider',provider,'id',id,'revision',revision,'revoked',revoked,'verified_at',verified_at,'replaced_at',replaced_at) FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider<>ALL($2) ORDER BY provider")
            .bind(a.scope.tenant_id).bind(self.withheld_providers()).fetch_all(&mut *a.tx).await?;
        let copies: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM memory_provider_credentials WHERE tenant_id=$1 AND NOT revoked",
        )
        .bind(a.scope.tenant_id)
        .fetch_one(&mut *a.tx)
        .await?;
        Ok(
            json!({"credentials":rows,"project_copies":copies,"message":"Each provider key is held once for the account and used by every project."}),
        )
    }
    /// Replaces (or first stores) the account key for `provider`. One live test
    /// runs through a model of this project that uses the provider; a failed
    /// test changes nothing. Every project uses the new key on its next call.
    pub(super) async fn replace_account_credential(
        &self,
        a: &mut Access,
        provider: &str,
        expected: i64,
        material: Material,
        effect: Uuid,
    ) -> Result<Value> {
        owner(a)?;
        // A Codex login is made by device login, never pasted, and an account
        // type this build does not offer accepts no key.
        if !valid_provider(provider)
            || provider == CODEX_SUBSCRIPTION
            || self.withheld_providers().contains(&provider)
        {
            return Err(Error::NotFound);
        }
        let tenant = a.scope.tenant_id;
        let current: Option<(Uuid, i64)> = sqlx::query_as(
            "SELECT id,revision FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider=$2",
        )
        .bind(tenant)
        .bind(provider)
        .fetch_optional(&mut *a.tx)
        .await?;
        let (id, revision) = match current {
            None if expected == 0 => (Uuid::new_v4(), 1),
            Some((id, r)) if r == expected => (id, r + 1),
            _ => return Err(Error::Conflict),
        };
        let sealed = self
            .custody
            .seal_account(tenant, provider, id, revision, &material.0)?;
        // A vendor's free key check runs first, so a dead key is refused
        // before any paid model call and from any project of the account.
        let checked = match self.check_key(a, provider, &material).await? {
            Some(Err(e)) => {
                return Ok(
                    json!({"replaced":false,"verified":false,"state":health(&e),"provider":provider,"key_check":"failed","message":e.to_string(),"next_action":"The stored key is unchanged. Check the new key, then replace it again."}),
                );
            }
            Some(Ok(())) => true,
            None => false,
        };
        let probed = if let Some((s, active, m)) = self.account_probe(a, provider).await? {
            if let Err(e) = self.probe(a, s, active, &m, &material, effect).await {
                return Ok(
                    json!({"replaced":false,"verified":false,"state":health(&e),"provider":provider,"surface":s,"usage_receipt":effect,"message":e.to_string(),"next_action":"The stored key is unchanged. Check the new key, then replace it again."}),
                );
            }
            true
        } else if !checked && self.providers_in_use(a).await?.contains(provider) {
            return Err(Error::Untestable);
        } else {
            false
        };
        let tested = checked || probed;
        // The test ran outside this transaction; the revision check makes a
        // concurrent replacement fail rather than be overwritten.
        let stored = if expected == 0 {
            sqlx::query("INSERT INTO memory_provider_account_credentials(id,tenant_id,provider,revision,sealed,verified_at) VALUES($1,$2,$3,1,$4,CASE WHEN $5 THEN clock_timestamp() END) ON CONFLICT DO NOTHING")
                .bind(id).bind(tenant).bind(provider).bind(sealed).bind(tested).execute(&mut *a.tx).await?
        } else {
            sqlx::query("UPDATE memory_provider_account_credentials SET sealed=$4,revoked=false,revision=revision+1,verified_at=CASE WHEN $5 THEN clock_timestamp() END,replaced_at=clock_timestamp() WHERE id=$1 AND tenant_id=$2 AND revision=$3")
                .bind(id).bind(tenant).bind(expected).bind(sealed).bind(tested).execute(&mut *a.tx).await?
        };
        if stored.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        let action = if expected == 0 {
            "connected"
        } else {
            "replaced"
        };
        let detail = json!({"revision":revision,"tested":tested});
        super::settings::record(a, "account", provider, action, detail).await?;
        Ok(
            json!({"replaced":true,"verified":tested,"provider_test":if tested {"passed"} else {"skipped"},"key_check":if checked {"passed"} else {"skipped"},"usage_receipt":if probed {Some(effect)} else {None},"credential":{"provider":provider,"id":id,"revision":revision},"message":if probed {"Key replaced after a passing live test. Every project uses it on its next call."} else if checked {"Key saved after the provider accepted it. Every project uses it on its next call."} else {"Key saved. No model uses this provider yet; its first connection test checks the key."}}),
        )
    }
    pub(super) async fn revoke_account_credential(
        &self,
        a: &mut Access,
        provider: &str,
        expected: i64,
    ) -> Result<Value> {
        owner(a)?;
        let updated=sqlx::query("UPDATE memory_provider_account_credentials SET sealed=NULL,revoked=true,revision=revision+1,verified_at=NULL WHERE tenant_id=$1 AND provider=$2 AND revision=$3 AND NOT revoked")
            .bind(a.scope.tenant_id).bind(provider).bind(expected).execute(&mut *a.tx).await?;
        if updated.rows_affected() != 1 {
            return Err(Error::NotFound);
        }
        let detail = json!({"revision":expected+1});
        super::settings::record(a, "account", provider, "removed", detail).await?;
        Ok(json!({"provider":provider,"revoked":true,"revision":expected+1}))
    }
    /// The provider's free key check, when an installed adapter offers one
    /// and both the account and project policy allow reaching that vendor.
    /// It sends the candidate key and nothing else, so it reserves no spend
    /// and writes no usage receipt. `None` means no check ran.
    async fn check_key(
        &self,
        a: &mut Access,
        provider: &str,
        material: &Material,
    ) -> Result<Option<Result<()>>> {
        let Some((adapter, model)) = self
            .adapters
            .values()
            .find_map(|adapter| Some((adapter, adapter.key_check(provider)?)))
        else {
            return Ok(None);
        };
        for id in [a.scope.tenant_id, a.scope.binding_id] {
            let policy: Option<Value> = sqlx::query_scalar(
                "SELECT policy FROM memory_provider_policies WHERE tenant_id=$1 AND scope_id=$2",
            )
            .bind(a.scope.tenant_id)
            .bind(id)
            .fetch_optional(&mut *a.tx)
            .await?;
            let allowed = match policy {
                Some(policy) => policy::allows(&serde_json::from_value(policy)?, &model, &[]),
                None => false,
            };
            if !allowed {
                return Ok(None);
            }
        }
        Ok(Some(match adapter.check_key(&model, material).await {
            Ok(()) => Ok(()),
            Err(adapters::Failure::Credentials) => Err(Error::NotFound),
            Err(adapters::Failure::Quota) => Err(Error::Quota),
            Err(adapters::Failure::Unknown) => Err(Error::Unknown),
            Err(adapters::Failure::Reported(report)) => Err(match report.class {
                adapters::Class::Credentials => Error::NotFound,
                adapters::Class::Quota => Error::Quota,
                adapters::Class::Timeout => Error::Timeout,
                adapters::Class::Unknown => Error::Unknown,
                _ => Error::Unavailable,
            }),
            Err(_) => Err(Error::Unavailable),
        }))
    }
    /// The first active model of this project that uses `provider`, for the
    /// replacement's live test.
    pub(super) async fn account_probe(
        &self,
        a: &mut Access,
        provider: &str,
    ) -> Result<Option<(Surface, i64, Model)>> {
        for s in Surface::ALL {
            // A learned reranker needs its own serving artifact; skip it.
            if s == Surface::LearnedRerank {
                continue;
            }
            let row:Option<(i64,Value)>=sqlx::query_as("SELECT active_revision,active FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2")
                .bind(a.scope.binding_id).bind(s.key()).fetch_optional(&mut *a.tx).await?;
            if let Some((revision, active)) = row {
                if let Assignment::Model { selection } = serde_json::from_value(active)? {
                    if self.account_provider(&selection) == Some(provider) {
                        return Ok(Some((s, revision, *selection)));
                    }
                }
            }
        }
        Ok(None)
    }
    /// Providers used by an active model of any project in this account. A
    /// key one of them uses is never replaced untested; drafts are not live.
    pub(super) async fn providers_in_use(&self, a: &mut Access) -> Result<BTreeSet<&'static str>> {
        let rows:Vec<Value>=sqlx::query_scalar("SELECT a.active FROM memory_provider_assignments a JOIN memory_facade_bindings b ON b.id=a.binding_id WHERE b.account_id=$1 AND a.active->>'state'='model'")
            .bind(a.scope.tenant_id).fetch_all(&mut *a.tx).await?;
        Ok(rows
            .into_iter()
            .filter_map(|value| match serde_json::from_value(value) {
                Ok(Assignment::Model { selection }) => self.account_provider(&selection),
                _ => None,
            })
            .collect())
    }
    /// One bounded setup call with a supplied key through the active model.
    pub(super) async fn probe(
        &self,
        a: &Access,
        s: Surface,
        revision: i64,
        m: &Model,
        material: &Material,
        effect: Uuid,
    ) -> Result<()> {
        let adapter = self.adapters.get(&m.provider).ok_or(Error::Unavailable)?;
        let input = if s == Surface::QueryExpansion {
            expansion_probe()
        } else if capability(s) == Capability::StructuredGeneration {
            let modes = adapter.generation_modes(m);
            let mode = Mode::ALL
                .into_iter()
                .find(|mode| mode.surface() == s && modes.contains(mode))
                .ok_or(Error::Unavailable)?;
            crate::memory::providers::generation::synthetic(mode)
        } else {
            adapter.synthetic_probe(m)
        };
        let reference = Reference {
            scope: a.scope.clone(),
            fence: a.fence.clone(),
            egress_revision: 0,
            workspace_id: None,
            observation_id: None,
            purpose: Purpose::Setup,
            sources: vec![],
        };
        self.invoke_with(
            &Permit {
                reference: &reference,
                effect_id: effect,
                internal: true,
            },
            s,
            revision,
            false,
            false,
            &input,
            Some(material),
            None,
        )
        .await
        .map(|_| ())
    }
    /// EX-17 migration for one account: for each provider, the per-project
    /// copy with the newest successful model call becomes the account key
    /// (unless the account already holds one), then every per-project copy,
    /// used or not, is revoked and erased. Reports counts only.
    pub(super) async fn adopt_account_credentials(&self, a: &mut Access) -> Result<Value> {
        owner(a)?;
        let tenant = a.scope.tenant_id;
        let copies: Vec<(Uuid, Uuid, String, i64, Vec<u8>)> = sqlx::query_as("SELECT id,binding_id,surface,revision,sealed FROM memory_provider_credentials WHERE tenant_id=$1 AND NOT revoked ORDER BY id FOR UPDATE")
            .bind(tenant).fetch_all(&mut *a.tx).await?;
        // Usage records name the copy each call used; keep the newest success.
        let evidence: Vec<(Value, time::OffsetDateTime)> = sqlx::query_as("SELECT DISTINCT ON (assignment->'credential') assignment,created_at FROM memory_provider_usage WHERE tenant_id=$1 AND state='succeeded' AND jsonb_typeof(assignment->'credential')='object' ORDER BY assignment->'credential',created_at DESC")
            .bind(tenant).fetch_all(&mut *a.tx).await?;
        let mut candidates: BTreeMap<&'static str, Vec<(time::OffsetDateTime, usize)>> =
            BTreeMap::new();
        for (assignment, at) in evidence {
            let Ok(m) = serde_json::from_value::<Model>(assignment) else {
                continue;
            };
            let (Some(provider), Some(c)) = (self.account_provider(&m), &m.credential) else {
                continue;
            };
            if let Some(index) = copies
                .iter()
                .position(|copy| copy.0 == c.id && copy.3 == c.revision)
            {
                candidates.entry(provider).or_default().push((at, index));
            }
        }
        let held: Vec<String> = sqlx::query_scalar(
            "SELECT provider FROM memory_provider_account_credentials WHERE tenant_id=$1 FOR UPDATE",
        )
        .bind(tenant)
        .fetch_all(&mut *a.tx)
        .await?;
        let mut adopted = Vec::new();
        for (provider, mut found) in candidates {
            if held.iter().any(|p| p == provider) {
                continue;
            }
            found.sort_by_key(|c| std::cmp::Reverse(c.0));
            for (at, index) in found {
                let (copy, binding, surface, revision, sealed) = &copies[index];
                let Some(surface) = Surface::ALL.into_iter().find(|s| s.key() == surface) else {
                    continue;
                };
                let mut scope = a.scope.clone();
                scope.binding_id = *binding;
                let Ok(material) = self.custody.open(&scope, surface, *copy, *revision, sealed)
                else {
                    continue;
                };
                let id = Uuid::new_v4();
                let sealed = self
                    .custody
                    .seal_account(tenant, provider, id, 1, &material.0)?;
                sqlx::query("INSERT INTO memory_provider_account_credentials(id,tenant_id,provider,sealed) VALUES($1,$2,$3,$4)")
                    .bind(id).bind(tenant).bind(provider).bind(sealed).execute(&mut *a.tx).await?;
                adopted
                    .push(json!({"provider":provider,"revision":1,"last_success":at.to_string()}));
                break;
            }
        }
        let missing: Vec<&str> = self
            .providers_in_use(a)
            .await?
            .into_iter()
            .filter(|p| {
                !held.iter().any(|h| h == p) && !adopted.iter().any(|v| v["provider"] == *p)
            })
            .collect();
        let erased = sqlx::query("UPDATE memory_provider_credentials SET sealed=NULL,revoked=true,revision=revision+1 WHERE tenant_id=$1 AND NOT revoked")
            .bind(tenant).execute(&mut *a.tx).await?.rows_affected();
        Ok(
            json!({"adopted":adopted,"kept":held,"missing":missing,"project_copies_erased":erased,"message":"Every project now uses the account key for each provider. Per-project copies are revoked and erased."}),
        )
    }
}
