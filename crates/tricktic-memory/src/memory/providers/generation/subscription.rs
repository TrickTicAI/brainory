//! Owner-selected Claude subscription transport with Memory-managed CLI versions.
use super::*;
use crate::memory::{ports::Permit, providers::credentials::Material};
use adapters::{Adapter, Class, Failure, Report};
use std::path::PathBuf;
mod audit;
mod chooser;
mod login;
mod process;
mod report;
pub use login::{ClaudeLogin, Refusal as LoginRefusal};
#[cfg(test)]
mod tests;

pub const PROVIDER: &str = "claude-subscription";
pub const CATALOG: &str = "tricktic.claude-subscription.2026-10-05.v1";
pub const REVISION: &str = "claude-cli.2.1.289.contract.v1";
pub const HAIKU: &str = "claude-haiku-4-5-20251001";
pub const SONNET: &str = "claude-sonnet-5-5";
/// Models offered for this account type. The CLI has no account model
/// list, so the choices ship with the release (ADR 0001); each one still has
/// to pass the live test of every mode in its role.
pub const MODELS: [&str; 4] = [HAIKU, "claude-haiku-5-5", SONNET, "claude-opus-5-5"];
// Egress policy identity. The CLI performs the Anthropic request; this is not a
// local HTTP gateway and does not imply provider weight or retention attestation.
pub const ENDPOINT: &str = "https://api.anthropic.com/v1/messages";
/// The assignment of one offered model, as the settings would apply it.
pub fn offered(model: &str) -> Option<Model> {
    MODELS.contains(&model).then(|| Model {
        provider: PROVIDER.into(),
        model: model.into(),
        model_revision: REVISION.into(),
        catalog_revision: CATALOG.into(),
        parameters: Default::default(),
        capability: Capability::StructuredGeneration,
        placement: Placement::Cloud,
        endpoint: ENDPOINT.into(),
        region: "provider-global".into(),
        credential: None,
        space: None,
    })
}
/// Two turns per answer plus three structured-output retries.
const MAX_TURNS: u64 = 5;

#[derive(Clone)]
pub struct ClaudeSubscription {
    executable: PathBuf,
    managed: Option<crate::memory::providers::managed::Manager>,
    managed_default: bool,
    scratch: PathBuf,
    timeout: Duration,
}
impl ClaudeSubscription {
    /// Both paths are operator-owned composition, never client request fields.
    /// The credential supplied per invocation must be a scoped custody reference
    /// to the owner's subscription OAuth token, not an Anthropic API key.
    pub fn new(executable: PathBuf, scratch: PathBuf) -> Result<Self> {
        if !executable.is_absolute() || !scratch.is_absolute() {
            return Err(Error::Invalid);
        }
        Ok(Self {
            executable,
            managed: None,
            managed_default: false,
            scratch,
            timeout: Duration::from_millis(MAX_TIMEOUT_MS.into()),
        })
    }
    pub fn managed(
        manager: crate::memory::providers::managed::Manager,
        _scratch: PathBuf,
    ) -> Result<Self> {
        let scratch = manager.scratch();
        let mut adapter = Self::new(PathBuf::from("/managed-claude"), scratch)?;
        adapter.managed = Some(manager);
        adapter.managed_default = true;
        Ok(adapter)
    }
    pub fn with_management(mut self, manager: crate::memory::providers::managed::Manager) -> Self {
        self.scratch = manager.scratch();
        self.managed = Some(manager);
        self
    }
    fn accepts(&self, m: &Model) -> bool {
        m.provider == PROVIDER
            && MODELS.contains(&m.model.as_str())
            && m.model_revision == REVISION
            && m.catalog_revision == CATALOG
            && m.endpoint == ENDPOINT
            && m.region == "provider-global"
            && m.placement == Placement::Cloud
            && m.capability == Capability::StructuredGeneration
            && m.space.is_none()
            && m.parameters.is_empty()
    }
    /// Any offered model may serve either role; the live test decides.
    fn modes(_: &Model) -> Vec<Mode> {
        Mode::ALL
            .into_iter()
            .chain([Mode::BoundedRecall, Mode::TaskStartChoice, Mode::Guidance])
            .collect()
    }
    fn decode(
        m: &Model,
        input: &Value,
        bytes: &[u8],
    ) -> std::result::Result<adapters::Reply, Report> {
        if bytes.len() > MAX_OUTPUT_BYTES {
            return Err(report::unparseable());
        }
        let v: Value = serde_json::from_slice(bytes).map_err(|_| report::unparseable())?;
        // An enqueue receipt, a partial result, an API-key run or a substituted
        // model must never become a completed memory judgment.
        if v["type"] != "result" || v["subtype"] != "success" || v["is_error"] != false {
            return Err(report::result(bytes));
        }
        if v["modelUsage"]
            .as_object()
            .is_none_or(|u| u.len() != 1 || !u.contains_key(&m.model))
        {
            return Err(report::check(bytes, Class::Unknown, "model_usage"));
        }
        let value = if input["mode"] == json!(Mode::PromotionAudit) {
            // Reject duplicate object keys before serde_json can hide a second
            // verdict for the same slot. The canonical validator still runs.
            audit::unique_keys(bytes)
                .map_err(|_| report::check(bytes, Class::InvalidOutput, "audit_duplicate_ids"))?;
            let r = request(input)
                .map_err(|_| report::check(bytes, Class::InvalidOutput, "audit_request"))?;
            audit::output(&r, &v["structured_output"])
                .map_err(|check| report::check(bytes, Class::InvalidOutput, check))?
        } else if input["mode"] == json!(Mode::TaskStartChoice) {
            chooser::output(input, &v["result"])
                .map_err(|check| report::check(bytes, Class::InvalidOutput, check))?
        } else {
            v["structured_output"].clone()
        };
        let output = json!({"output":value});
        response(input, &output).map_err(|_| {
            report::check(
                bytes,
                Class::InvalidOutput,
                validate::audit_failure(input, &output["output"]),
            )
        })?;
        let cost = v["total_cost_usd"]
            .as_f64()
            .filter(|v| v.is_finite() && *v >= 0.0 && *v < (i64::MAX as f64) / 1e6)
            .map_or(Cost::Unknown, |v| Cost::Estimated {
                microusd: (v * 1e6).ceil() as u64,
            });
        Ok(adapters::Reply {
            value: output,
            observed_model: m.model.clone(),
            billed_tokens: None,
            observed_revision: REVISION.into(),
            // CLI cost is API-equivalent usage, not a subscription invoice.
            // Never claim subscription jobs are unlimited or observed free.
            cost,
        })
    }
}
#[async_trait::async_trait]
impl Adapter for ClaudeSubscription {
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        MODELS
            .into_iter()
            .map(|model| adapters::CatalogEntry {
                model: model.into(),
                revision: REVISION.into(),
                catalog_revision: CATALOG.into(),
                capability: Capability::StructuredGeneration,
                allowed_parameters: vec![],
                endpoints: vec![adapters::Endpoint {
                    url: ENDPOINT.into(),
                    region: "provider-global".into(),
                    placement: Placement::Cloud,
                }],
            })
            .collect()
    }
    fn generation_modes(&self, m: &Model) -> Vec<Mode> {
        if self.accepts(m) {
            Self::modes(m)
        } else {
            vec![]
        }
    }
    fn generation_retention(&self, m: &Model) -> Option<Retention> {
        self.accepts(m).then_some(Retention::ProviderPolicyUnknown)
    }
    fn synthetic_probe(&self, _: &Model) -> Value {
        synthetic(Mode::Distill)
    }
    /// The subscription is flat-rate. A call is bounded by its turns, its
    /// output length and its deadline, never by a dollar amount (ADR 0005).
    fn sends(&self, m: &Model, input: &Value) -> bool {
        self.accepts(m) && request(input).is_ok_and(|r| Self::modes(m).contains(&r.mode))
    }
    fn credential(&self, _: &Model) -> Option<&'static str> {
        Some(crate::memory::providers::credentials::CLAUDE_SUBSCRIPTION)
    }
    fn flat_rate(&self, m: &Model) -> bool {
        self.accepts(m)
    }
    async fn call(
        &self,
        p: &Permit<'_>,
        m: &Model,
        credential: Option<&Material>,
        input: &Value,
    ) -> std::result::Result<adapters::Reply, Failure> {
        if !p.internal || !self.sends(m, input) {
            return Err(Failure::Unavailable);
        }
        let c = credential.ok_or(Failure::Credentials)?;
        let token = std::str::from_utf8(&c.0).map_err(|_| Failure::Credentials)?;
        if !token.starts_with("sk-ant-oat01-")
            || token.len() > 4096
            || !token.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(Failure::Credentials);
        }
        let r = request(input).map_err(|_| Failure::Unavailable)?;
        let evidence = serde_json::to_vec(&r.evidence).map_err(|_| Failure::Unavailable)?;
        let mut selected = self.clone();
        let managed = if let Some(manager) = &self.managed {
            manager.ensure_storage().map_err(|_| Failure::Unavailable)?;
            self.managed_default
                || manager
                    .has_policy(
                        p.reference.scope.tenant_id,
                        crate::memory::providers::managed::Tool::Claude,
                    )
                    .await
                    .map_err(|_| Failure::Unavailable)?
        } else {
            false
        };
        let mut executable_lease = None;
        if let Some(manager) = self.managed.as_ref().filter(|_| managed) {
            let active_only = r.mode.recall_time()
                || (p.reference.purpose == memory_protocol::memory::jobs::Purpose::Learning
                    && manager
                        .capture_recovery_effect(p.effect_id)
                        .await
                        .map_err(|_| Failure::Unavailable)?);
            let executable = if active_only {
                // Qualification can send its own inference. Never hide that
                // extra dispatch inside the researcher's call/deadline budget.
                manager
                    .select_active(
                        p.reference.scope.tenant_id,
                        crate::memory::providers::managed::Tool::Claude,
                    )
                    .await
            } else {
                manager
                    .select(
                        p.reference.scope.tenant_id,
                        crate::memory::providers::managed::Tool::Claude,
                        true,
                        |path| async move {
                            let mut candidate = self.clone();
                            candidate.executable = path;
                            candidate.managed = None;
                            let input = synthetic(Mode::Distill);
                            let request = request(&input).map_err(|_| {
                                crate::memory::providers::managed::Error::AuthenticatedProbe
                            })?;
                            let evidence = serde_json::to_vec(&request.evidence).map_err(|_| {
                                crate::memory::providers::managed::Error::AuthenticatedProbe
                            })?;
                            let out = process::run(&candidate, m, &request, token, &evidence)
                                .await
                                .map_err(|_| {
                                    crate::memory::providers::managed::Error::AuthenticatedProbe
                                })?;
                            if !out.success {
                                return Err(
                                    crate::memory::providers::managed::Error::AuthenticatedProbe,
                                );
                            }
                            Self::decode(m, &input, &out.bytes)
                                .map(|_| ())
                                .map_err(|_| {
                                    crate::memory::providers::managed::Error::AuthenticatedProbe
                                })
                        },
                    )
                    .await
            }
            .map_err(|_| Failure::Unavailable)?;
            selected.executable = executable.to_path_buf();
            executable_lease = Some(executable);
        }
        let out = process::run(&selected, m, &r, token, &evidence).await?;
        drop(executable_lease);
        if !out.success {
            return Err(Failure::Reported(report::result(&out.bytes)));
        }
        Self::decode(m, input, &out.bytes).map_err(Failure::Reported)
    }
}
