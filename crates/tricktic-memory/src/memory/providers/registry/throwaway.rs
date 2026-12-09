//! Configuration-only transfer into a newly provisioned disposable install.
//! The source transaction cannot write. Plaintext keys never leave custody.
use super::super::credentials::{CLAUDE_SUBSCRIPTION, CODEX_SUBSCRIPTION};
use super::*;
use std::collections::{BTreeMap, BTreeSet};

type StoredKey = (Uuid, String, i64, Vec<u8>, Option<time::OffsetDateTime>);

/// A login that is not one: it opens nothing at Anthropic. Only a stand-in
/// CLI, which ignores it, can answer for it.
const INVENTED_LOGIN: &[u8] = b"sk-ant-oat01-invented-login-opens-nothing";

pub struct Snapshot {
    /// No install was read: the login is invented.
    invented: bool,
    tenant: Uuid,
    credentials: Vec<StoredKey>,
    assignments: BTreeMap<String, Value>,
    defaults: BTreeMap<String, Value>,
}

/// Only these three model-configuration tables are read. Caller supplies the
/// account and binding IDs; no identities, memories or other settings are read.
///
/// `claude_login` is the owner's authorization for one bounded run (EX-172):
/// only then is the sealed Claude subscription login read as well. It is a
/// long-lived setup token that every call receives in a new private home, so
/// using it in another install neither renews it nor signs the source out.
/// The Codex login renews itself in place and is never read.
pub async fn read(
    source: &PgPool,
    tenant: Uuid,
    binding: Uuid,
    claude_login: bool,
) -> Result<Snapshot> {
    let mut tx = source.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let credentials = sqlx::query_as("SELECT id,provider,revision,sealed,verified_at FROM memory_provider_account_credentials WHERE tenant_id=$1 AND NOT revoked AND provider<>'codex-subscription' AND ($2 OR provider<>'claude-subscription') ORDER BY provider")
        .bind(tenant).bind(claude_login).fetch_all(&mut *tx).await?;
    let assignments: Vec<(String, Value)> = sqlx::query_as("SELECT surface,active FROM memory_provider_assignments WHERE binding_id=$1 ORDER BY surface")
        .bind(binding).fetch_all(&mut *tx).await?;
    let defaults: Vec<(String, Value)> = sqlx::query_as("SELECT surface,assignment FROM memory_account_model_defaults WHERE account_id=$1 ORDER BY surface")
        .bind(tenant).fetch_all(&mut *tx).await?;
    tx.rollback().await?;
    if assignments.is_empty() && defaults.is_empty() {
        return Err(Error::NotFound);
    }
    Ok(Snapshot {
        invented: false,
        tenant,
        credentials,
        assignments: assignments.into_iter().collect(),
        defaults: defaults.into_iter().collect(),
    })
}

fn role(surface: Surface) -> &'static str {
    match surface {
        Surface::Embedding => "Search",
        Surface::Rerank => "Ranking",
        Surface::Distill => "Writer",
        Surface::QueryExpansion => "Query expansion",
        _ => "Judge",
    }
}

impl Providers {
    fn transferable(
        &self,
        surface: Surface,
        value: &Value,
        keys: &BTreeSet<String>,
        notices: &mut BTreeSet<String>,
    ) -> Result<Assignment> {
        let Ok(mut assignment) = serde_json::from_value::<Assignment>(value.clone()) else {
            notices.insert(format!(
                "{} left unassigned: this build cannot read the applied model configuration.",
                role(surface)
            ));
            return Ok(Assignment::Unconfigured);
        };
        if let Assignment::Model { selection } = &mut assignment {
            selection.credential = None;
            // The Claude login is among the keys only in an authorized run.
            let provider = selection.provider.as_str();
            let reason = if provider == CODEX_SUBSCRIPTION
                || (provider == CLAUDE_SUBSCRIPTION && !keys.contains(CLAUDE_SUBSCRIPTION))
            {
                Some("its subscription sign-in belongs to the source install and is not copied")
            } else if self.validate_assignment(surface, &assignment).is_err() {
                Some("this build cannot run the applied model")
            } else if let Assignment::Model { selection } = &assignment {
                self.account_provider(selection)
                    .filter(|p| !keys.contains(*p))
                    .map(|_| "its API key is missing")
            } else {
                None
            };
            if let Some(reason) = reason {
                notices.insert(format!("{} left unassigned: {reason}.", role(surface)));
                return Ok(Assignment::Unconfigured);
            }
        }
        Ok(assignment)
    }

    /// A disposable install that read no other install (EX-172): Writer and
    /// Judge are the named Claude subscription models, and the login is
    /// invented. It serves a recorded run's replay and tests, where a stand-in
    /// CLI answers; the real CLI would refuse the login. Search and Ranking
    /// stay unassigned.
    pub async fn import_invented(
        &self,
        writer: &str,
        judge: &str,
        tenant: Uuid,
        binding: Uuid,
        request_cap: u32,
    ) -> Result<Vec<String>> {
        use memory_protocol::memory::providers::roles::Role;
        let source = Uuid::new_v4();
        let id = Uuid::new_v4();
        let sealed =
            self.custody
                .seal_account(source, CLAUDE_SUBSCRIPTION, id, 1, INVENTED_LOGIN)?;
        let mut assignments = BTreeMap::new();
        for (role, model) in [(Role::Writer, writer), (Role::Judge, judge)] {
            let selection = Box::new(
                crate::memory::providers::generation::subscription_model(model)
                    .ok_or(Error::Invalid)?,
            );
            for surface in role.surfaces() {
                assignments.insert(
                    surface.key().to_owned(),
                    serde_json::to_value(Assignment::Model {
                        selection: selection.clone(),
                    })?,
                );
            }
        }
        let snapshot = Snapshot {
            invented: true,
            tenant: source,
            credentials: vec![(id, CLAUDE_SUBSCRIPTION.into(), 1, sealed, None)],
            assignments,
            defaults: BTreeMap::new(),
        };
        let custody = self.custody.clone();
        self.import_throwaway(snapshot, &custody, tenant, binding, request_cap)
            .await
    }

    /// Target must contain a fresh owner's global binding, with no provider
    /// configuration. The launcher creates its database; never use an existing DB.
    pub async fn import_throwaway(
        &self,
        snapshot: Snapshot,
        source_custody: &Custody,
        tenant: Uuid,
        binding: Uuid,
        request_cap: u32,
    ) -> Result<Vec<String>> {
        if !(1..=100).contains(&request_cap) {
            return Err(Error::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        let occupied: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_provider_account_credentials) OR EXISTS(SELECT 1 FROM memory_provider_assignments) OR EXISTS(SELECT 1 FROM memory_account_model_defaults) OR EXISTS(SELECT 1 FROM memory_item_versions)")
            .fetch_one(&mut *tx).await?;
        if occupied {
            return Err(Error::Conflict);
        }
        let mut keys = BTreeSet::new();
        for (id, provider, revision, sealed, verified_at) in snapshot.credentials {
            let material =
                source_custody.open_account(snapshot.tenant, &provider, id, revision, &sealed)?;
            let new_id = Uuid::new_v4();
            let sealed = self
                .custody
                .seal_account(tenant, &provider, new_id, 1, &material.0)?;
            sqlx::query("INSERT INTO memory_provider_account_credentials(id,tenant_id,provider,sealed,verified_at) VALUES($1,$2,$3,$4,$5)")
                .bind(new_id).bind(tenant).bind(&provider).bind(sealed).bind(verified_at).execute(&mut *tx).await?;
            keys.insert(provider);
        }
        let mut notices = BTreeSet::new();
        let claude = keys.contains(CLAUDE_SUBSCRIPTION);
        if claude {
            notices.insert(
                if snapshot.invented {
                    "Writer and Judge use an invented login: only a stand-in CLI answers."
                } else {
                    "Claude subscription login copied for this install only; it is removed with it."
                }
                .to_owned(),
            );
        }
        let mut endpoints = BTreeSet::new();
        let mut regions = BTreeSet::new();
        // Learned reranking is an artifact, not one of the four owner roles.
        for surface in Surface::ALL
            .into_iter()
            .filter(|s| *s != Surface::LearnedRerank)
        {
            let key = surface.key();
            let fallback = serde_json::to_value(default_assignment(surface))?;
            let active = self.transferable(
                surface,
                snapshot
                    .assignments
                    .get(key)
                    .or(snapshot.defaults.get(key))
                    .unwrap_or(&fallback),
                &keys,
                &mut notices,
            )?;
            let default = snapshot
                .defaults
                .get(key)
                .or(snapshot.assignments.get(key))
                .map(|v| self.transferable(surface, v, &keys, &mut notices))
                .transpose()?;
            for a in std::iter::once(&active).chain(default.iter()) {
                if let Assignment::Model { selection } = a {
                    endpoints.insert(selection.endpoint.clone());
                    regions.insert(selection.region.clone());
                }
            }
            if let Some(default) = &default {
                sqlx::query("INSERT INTO memory_account_model_defaults(account_id,surface,revision,assignment,source_binding_id) VALUES($1,$2,1,$3,$4)")
                    .bind(tenant).bind(key).bind(serde_json::to_value(default)?).bind(binding).execute(&mut *tx).await?;
            }
            sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active,active_revision,active_health,default_revision) VALUES($1,$2,$3,1,'ready',$4)")
                .bind(binding).bind(key).bind(serde_json::to_value(active)?).bind(default.as_ref().map(|_| 1i64)).execute(&mut *tx).await?;
        }
        let policy = Policy {
            cloud_allowed: true,
            endpoints: endpoints.into_iter().collect(),
            regions: regions.into_iter().collect(),
            sensitivities: vec!["normal".into(), "internal".into()],
            diagnostic_body_capture: false,
            limits: Limits {
                requests_per_hour: request_cap,
                // One call is kept for recall; the rest serve the worker. The
                // Claude CLI answers slower than an API model, and a call
                // that times out fails its capture for good.
                concurrency: if claude { 3 } else { 2 },
                spend_microusd_per_hour: 0,
                max_attempts: 1,
                timeout_ms: if claude {
                    crate::memory::providers::generation::MAX_TIMEOUT_MS
                } else {
                    60_000
                },
            },
        };
        policy::validate(&policy)?;
        for scope in [tenant, binding] {
            sqlx::query(
                "INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) VALUES($1,$2,$3)",
            )
            .bind(tenant)
            .bind(scope)
            .bind(serde_json::to_value(&policy)?)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,true,true)")
            .bind(binding).execute(&mut *tx).await?;
        defaults::follow(&mut tx, tenant, binding).await?;
        tx.commit().await?;
        Ok(notices.into_iter().collect())
    }
}
