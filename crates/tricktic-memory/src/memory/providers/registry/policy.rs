use super::*;
use sqlx::{Postgres, Transaction};
/// Endpoints or regions one policy can list.
const ENTRIES: usize = 32;
/// The most requests an hour, and calls in flight at once, a policy can allow.
const REQUESTS_PER_HOUR: u32 = 100_000;
const AT_ONCE: u16 = crate::db::PROVIDER_CALL_CEILING;
pub(super) fn validate(p: &Policy) -> Result<()> {
    let l = &p.limits;
    if p.diagnostic_body_capture
        || p.endpoints.len() > ENTRIES
        || p.regions.len() > ENTRIES
        || p.sensitivities.len() > 8
        || l.requests_per_hour > REQUESTS_PER_HOUR
        || l.concurrency > AT_ONCE
        || !(1..=3).contains(&l.max_attempts)
        || !(50..=crate::memory::providers::generation::MAX_TIMEOUT_MS).contains(&l.timeout_ms)
    {
        return Err(Error::Invalid);
    }
    for e in &p.endpoints {
        adapters::endpoint(e, Placement::SelfHosted)?;
    }
    if p.regions.iter().any(|s| s.is_empty() || s.len() > 100)
        || p.sensitivities.iter().any(|s| {
            !matches!(
                s.as_str(),
                "normal" | "internal" | "sensitive" | "restricted"
            )
        })
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
/// The policies of these scopes under share locks, in the order asked for:
/// scope, revision, policy. A scope without a policy admits nothing.
///
/// EX-301: whoever locks more than one policy row locks the account's first
/// and the others by `scope_id`. Any second order can deadlock with this one.
pub(super) async fn shared(
    tx: &mut Transaction<'static, Postgres>,
    tenant: Uuid,
    scopes: &[Uuid],
) -> Result<Vec<(Uuid, i64, Value)>> {
    let rows: Vec<(Uuid, i64, Value)> = sqlx::query_as("SELECT scope_id,revision,policy FROM memory_provider_policies WHERE tenant_id=$1 AND scope_id=ANY($2) ORDER BY scope_id<>$1,scope_id FOR SHARE")
        .bind(tenant).bind(scopes).fetch_all(&mut **tx).await?;
    scopes
        .iter()
        .map(|id| rows.iter().find(|row| row.0 == *id).cloned())
        .collect::<Option<_>>()
        .ok_or(Error::Denied)
}
pub(super) fn allows(p: &Policy, m: &Model, sensitivities: &[String]) -> bool {
    (!matches!(m.placement, Placement::Cloud) || p.cloud_allowed)
        && p.endpoints.contains(&m.endpoint)
        && p.regions.contains(&m.region)
        && sensitivities.iter().all(|s| p.sensitivities.contains(s))
        && !p.diagnostic_body_capture
}
/// The policy an account without one starts with when its owner first tests a
/// model or connects a key in the settings site (ADR 0002). No limit is set
/// below the most a policy accepts: nothing here is meant to hold back an
/// owner who runs many agents at once. The service has no money limit
/// (ADR 0005): that one is set on the key at the provider.
pub(super) fn starting() -> Policy {
    Policy {
        cloud_allowed: true,
        endpoints: vec![],
        regions: vec![],
        // Restricted content stays local.
        sensitivities: ["normal", "internal", "sensitive"]
            .map(String::from)
            .to_vec(),
        diagnostic_body_capture: false,
        limits: Limits {
            requests_per_hour: REQUESTS_PER_HOUR,
            concurrency: AT_ONCE,
            // Not enforced. The highest value keeps a release from before
            // ADR 0005 from refusing calls if the service is rolled back.
            spend_microusd_per_hour: i64::MAX as u64,
            max_attempts: 2,
            timeout_ms: 180_000,
        },
    }
}
/// Why a policy cannot take a model's endpoint and region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shut {
    Cloud,
    Full,
}
/// Lists the model's endpoint and region in a policy; no limit and no other
/// entry changes. `Ok(false)` when both were already listed.
fn open(p: &mut Policy, m: &Model) -> std::result::Result<bool, Shut> {
    let changed = list(p, m)?;
    // A policy that was not valid before is left for the budget route.
    Ok(changed && validate(p).is_ok())
}
fn list(p: &mut Policy, m: &Model) -> std::result::Result<bool, Shut> {
    if matches!(m.placement, Placement::Cloud) && !p.cloud_allowed {
        return Err(Shut::Cloud);
    }
    let mut changed = false;
    for (list, entry) in [(&mut p.endpoints, &m.endpoint), (&mut p.regions, &m.region)] {
        if !list.contains(entry) {
            if list.len() >= ENTRIES {
                return Err(Shut::Full);
            }
            list.push(entry.clone());
            changed = true;
        }
    }
    Ok(changed)
}
/// Why a model would still be refused after its owner chose it in the
/// settings site, in one sentence; `None` when testing it admits it
/// (ADR 0002). `project` is the calling project's policy; a project without
/// one copies the account's.
pub(super) fn refusal(
    tenant: Option<&Policy>,
    project: Option<&Policy>,
    m: &Model,
) -> Option<&'static str> {
    const FULL: &str = "The model rules already list as many provider addresses as they can hold.";
    // An address new to the account is opened in every project with it; one
    // the account already lists and a project lacks was closed there.
    let mut new = true;
    if let Some(tenant) = tenant {
        match open(&mut tenant.clone(), m) {
            Err(Shut::Cloud) => {
                return Some("Cloud models are turned off in this account's model rules.")
            }
            Err(Shut::Full) => return Some(FULL),
            Ok(changed) => new = changed,
        }
        if tenant.diagnostic_body_capture {
            return Some("This account's model rules are not valid.");
        }
    }
    let project = project?;
    match open(&mut project.clone(), m) {
        Err(Shut::Cloud) => Some("Cloud models are turned off in this memory's model rules."),
        Err(Shut::Full) => Some(FULL),
        Ok(true) if !new => Some(
            "This memory's model rules closed the address this model is called at. Reopen it in the memory budget.",
        ),
        Ok(_) if project.diagnostic_body_capture => {
            Some("This memory's model rules are not valid.")
        }
        Ok(_) => None,
    }
}
impl Providers {
    pub(super) async fn save_policy(
        &self,
        a: &mut Access,
        tenant: bool,
        expected: i64,
        p: Policy,
    ) -> Result<Value> {
        validate(&p)?;
        if tenant && a.scope.scope_type != "global_user" {
            return Err(Error::Denied);
        }
        let id = if tenant {
            a.scope.tenant_id
        } else {
            a.scope.binding_id
        };
        let revision=if expected==0 {
            sqlx::query_scalar::<_,i64>("INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) VALUES($1,$2,$3) ON CONFLICT DO NOTHING RETURNING revision").bind(a.scope.tenant_id).bind(id).bind(serde_json::to_value(p)?).fetch_optional(&mut *a.tx).await?
        } else {
            sqlx::query_scalar("UPDATE memory_provider_policies SET policy=$3,revision=revision+1 WHERE tenant_id=$1 AND scope_id=$2 AND revision=$4 RETURNING revision").bind(a.scope.tenant_id).bind(id).bind(serde_json::to_value(p)?).bind(expected).fetch_optional(&mut *a.tx).await?
        }.ok_or(Error::Conflict)?;
        Ok(json!({"revision":revision,"scope":if tenant{"tenant"}else{"project"}}))
    }

    /// The owner choosing a model in the settings site admits it (ADR 0002).
    /// An endpoint or region the account does not list yet is added to the
    /// tenant policy and to every project's policy in this one change, with a
    /// line in the settings history under `kind` and `subject`. An account
    /// without a policy starts with `starting()`, and a project without one
    /// copies the account's as a new project does. Limits and other entries
    /// are never changed. A policy that turns cloud models off stays as it
    /// is, and so does a project that lacks an address the account already
    /// lists: it was closed there.
    pub(super) async fn admit(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        scope: &Scope,
        (kind, subject): (&str, &str),
        m: &Model,
    ) -> Result<()> {
        let tenant = scope.tenant_id;
        const POLICY: &str =
            "SELECT policy FROM memory_provider_policies WHERE tenant_id=$1 AND scope_id=$1";
        // Bindings of the account this composition serves, global memory first.
        const PROJECTS: &str = "SELECT b.id,p.policy FROM memory_facade_bindings b JOIN memory_item_store_state s ON s.binding_id=b.id LEFT JOIN memory_provider_policies p ON p.scope_id=b.id WHERE b.account_id=$1 AND b.revoked_at IS NULL AND s.fixture_only=$2 ORDER BY b.scope_type<>'global_user',b.id";
        // The usual case changes nothing and takes no lock, so it never waits
        // for a call in flight.
        let listed: Option<Value> = sqlx::query_scalar(POLICY)
            .bind(tenant)
            .fetch_optional(&mut **tx)
            .await?;
        let projects: Vec<(Uuid, Option<Value>)> = sqlx::query_as(PROJECTS)
            .bind(tenant)
            .bind(self.context.fixture())
            .fetch_all(&mut **tx)
            .await?;
        if let Some(listed) = listed {
            let mut listed: Policy = serde_json::from_value(listed)?;
            if open(&mut listed, m) != Ok(true) && projects.iter().all(|(_, p)| p.is_some()) {
                return Ok(());
            }
        }
        // One admission per account at a time. Policy rows are locked tenant
        // first, as every call's own admission reads them.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,24043))")
            .bind(tenant.to_string())
            .execute(&mut **tx)
            .await?;
        let current: Option<Value> = sqlx::query_scalar(&format!("{POLICY} FOR UPDATE"))
            .bind(tenant)
            .fetch_optional(&mut **tx)
            .await?;
        const SAVE: &str = "UPDATE memory_provider_policies SET policy=$3,revision=revision+1 WHERE tenant_id=$1 AND scope_id=$2";
        let (account, new) = match current {
            None => {
                let mut p = starting();
                if open(&mut p, m) != Ok(true) {
                    return Err(Error::Invalid);
                }
                sqlx::query("INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) VALUES($1,$1,$2)")
                    .bind(tenant).bind(serde_json::to_value(p)?).execute(&mut **tx).await?;
                ("created", true)
            }
            Some(value) => {
                let mut p: Policy = serde_json::from_value(value)?;
                match open(&mut p, m) {
                    Ok(true) => {
                        sqlx::query(SAVE)
                            .bind(tenant)
                            .bind(tenant)
                            .bind(serde_json::to_value(p)?)
                            .execute(&mut **tx)
                            .await?;
                        ("changed", true)
                    }
                    _ => ("unchanged", false),
                }
            }
        };
        let (mut created, mut changed) = (0, 0);
        for (binding, _) in projects.iter().filter(|(_, p)| p.is_none()) {
            created += defaults::adopt_policy(tx, tenant, *binding).await?;
        }
        if new {
            let rows: Vec<(Uuid, Value)> = sqlx::query_as("SELECT scope_id,policy FROM memory_provider_policies WHERE tenant_id=$1 AND scope_id=ANY($2) ORDER BY scope_id FOR UPDATE")
                .bind(tenant).bind(projects.iter().map(|(id, _)| *id).collect::<Vec<_>>()).fetch_all(&mut **tx).await?;
            for (binding, value) in rows {
                let mut p: Policy = serde_json::from_value(value)?;
                if open(&mut p, m) == Ok(true) {
                    sqlx::query(SAVE)
                        .bind(tenant)
                        .bind(binding)
                        .bind(serde_json::to_value(p)?)
                        .execute(&mut **tx)
                        .await?;
                    changed += 1;
                }
            }
        }
        // A project that only copied what the account already lists is the
        // same step a new project takes; it admits nothing new.
        if !new {
            return Ok(());
        }
        let detail = json!({"model":m.model,"provider":m.provider,"endpoint":m.endpoint,
            "region":m.region,"account":self.account_provider(m),"account_policy":account,
            "projects_created":created,"projects_changed":changed});
        settings::record_in(tx, scope, kind, subject, "admitted", detail).await
    }
}

impl Providers {
    /// Explicit owner operation; merging never updates existing policies.
    pub(super) async fn upgrade_limits(&self, a: &mut Access) -> Result<Value> {
        if a.scope.scope_type != "global_user" {
            return Err(Error::Denied);
        }
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,24024))")
            .bind(a.scope.tenant_id.to_string())
            .execute(&mut *a.tx)
            .await?;
        let policies: Vec<(Uuid, Value)> = sqlx::query_as("SELECT scope_id,policy FROM memory_provider_policies WHERE tenant_id=$1 ORDER BY scope_id<>$1,scope_id FOR UPDATE")
            .bind(a.scope.tenant_id).fetch_all(&mut *a.tx).await?;
        let total = policies.len();
        let mut changed = 0;
        for (id, value) in policies {
            let mut p: Policy = serde_json::from_value(value)?;
            if p.limits.concurrency >= AT_ONCE && p.limits.requests_per_hour >= REQUESTS_PER_HOUR {
                continue;
            }
            p.limits.concurrency = p.limits.concurrency.max(AT_ONCE);
            p.limits.requests_per_hour = p.limits.requests_per_hour.max(REQUESTS_PER_HOUR);
            validate(&p)?;
            sqlx::query("UPDATE memory_provider_policies SET policy=$2,revision=revision+1 WHERE scope_id=$1")
                .bind(id).bind(serde_json::to_value(p)?).execute(&mut *a.tx).await?;
            changed += 1;
        }
        let detail = json!({"policies":total,"changed":changed,"concurrency":AT_ONCE,"requests_per_hour":REQUESTS_PER_HOUR});
        if changed > 0 {
            settings::record(a, "limits", "account", "raised", detail.clone()).await?;
        }
        let mut reply = detail;
        reply["contract"] = json!(memory_protocol::memory::settings::CONTRACT);
        Ok(reply)
    }
}
