//! Connection descriptions contain references, never credentials or process commands.
use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeHost {
    pub id: Uuid,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RuntimeCaller {
    Server {
        host_id: Uuid,
    },
    Connector {
        connector_id: ConnectorId,
        host_id: Uuid,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PrivateRuntimeDestination {
    RunsApi {
        endpoint: String,
    },
    /// A private stdio runtime still requires a bridge on its own host.
    LocalAcp {
        daemon_id: Uuid,
        launch_profile_id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeRouteKind {
    LocalAcp,
    RemoteRunsApi,
    PrivateOutbound,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RuntimeRoute {
    LocalAcp {
        daemon_id: Uuid,
        launch_profile_id: String,
    },
    RemoteRunsApi {
        caller: RuntimeCaller,
        endpoint: String,
    },
    PrivateOutbound {
        connector_id: ConnectorId,
        caller_host_id: Uuid,
        destination: PrivateRuntimeDestination,
    },
}
impl RuntimeRoute {
    pub fn kind(&self) -> RuntimeRouteKind {
        match self {
            Self::LocalAcp { .. } => RuntimeRouteKind::LocalAcp,
            Self::RemoteRunsApi { .. } => RuntimeRouteKind::RemoteRunsApi,
            Self::PrivateOutbound { .. } => RuntimeRouteKind::PrivateOutbound,
        }
    }
}

macro_rules! credential_ref {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct $name {
            pub id: Uuid,
            pub revision: i64,
        }
    };
}
credential_ref!(RuntimeCredentialRef);
credential_ref!(ModelCredentialRef);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeAuthentication {
    /// Authentication to the runtime service; never a model-provider key.
    pub runtime: Option<RuntimeCredentialRef>,
    /// Native model auth can be externally managed and therefore absent here.
    pub model: Option<ModelCredentialRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InstallationOwnership {
    /// Saved target has no installed native resources. Allocation requires a
    /// durable InstallOwned setup claim before any caller performs effects.
    Uninstalled,
    External,
    /// Server-issued receipt identifies the isolated resources ADE created.
    AdeOwned {
        installation_receipt_id: Uuid,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeConnectionSpec {
    pub binding: RuntimeBinding,
    pub runtime_host: RuntimeHost,
    pub route: RuntimeRoute,
    pub ownership: InstallationOwnership,
    pub auth: RuntimeAuthentication,
}
impl RuntimeConnectionSpec {
    /// Structural checks only. The server must verify ownership, enrolled caller
    /// identity, endpoint/DNS policy and current secret purpose at the actual caller.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.binding.runtime_generation < 1
            || self.binding.connector_generation < 1
            || self.binding.connection_revision < 1
            || !valid_text(&self.runtime_host.label, 200)
        {
            return Err("invalid runtime identity or revision");
        }
        if self.auth.runtime.as_ref().is_some_and(|r| r.revision < 1)
            || self.auth.model.as_ref().is_some_and(|r| r.revision < 1)
            || matches!((&self.auth.runtime, &self.auth.model), (Some(r), Some(m)) if r.id == m.id)
        {
            return Err("invalid or shared credential purpose reference");
        }
        match &self.route {
            RuntimeRoute::LocalAcp {
                launch_profile_id, ..
            } => {
                validate_profile(launch_profile_id)?;
            }
            RuntimeRoute::RemoteRunsApi { caller, endpoint } => {
                self.validate_endpoint_reference(endpoint)?;
                if let RuntimeCaller::Connector { connector_id, .. } = caller {
                    self.validate_connector(*connector_id)?;
                }
            }
            RuntimeRoute::PrivateOutbound {
                connector_id,
                caller_host_id,
                destination,
            } => {
                self.validate_connector(*connector_id)?;
                match destination {
                    PrivateRuntimeDestination::RunsApi { endpoint } => {
                        self.validate_endpoint_reference(endpoint)?;
                    }
                    PrivateRuntimeDestination::LocalAcp {
                        launch_profile_id, ..
                    } => {
                        validate_profile(launch_profile_id)?;
                        if *caller_host_id != self.runtime_host.id {
                            return Err("stdio requires a colocated runtime bridge");
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn validate_connector(&self, connector_id: ConnectorId) -> Result<(), &'static str> {
        if connector_id != self.binding.connector_id {
            return Err("route connector differs from runtime binding");
        }
        Ok(())
    }

    fn validate_endpoint_reference(&self, endpoint: &str) -> Result<(), &'static str> {
        // This is deliberately not URL authorization. The protected server route
        // registry performs parsing, normalization and destination policy checks.
        if !valid_text(endpoint, 2048) || self.auth.runtime.is_none() {
            return Err("remote service requires endpoint and runtime authentication");
        }
        Ok(())
    }
}

pub(super) fn valid_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
fn validate_profile(profile: &str) -> Result<(), &'static str> {
    if !valid_text(profile, 128)
        || !profile
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err("invalid ACP launch profile reference");
    }
    Ok(())
}

/// Safe categorical diagnostics. Upstream bodies/headers must not enter these DTOs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeDiagnostic {
    CallerOffline,
    RouteBlocked,
    TlsInvalid,
    AuthExpired,
    ModelAuthRequired,
    CapabilityMissing,
    VersionUnqualified,
    NativeStateDrift,
    ActiveRunUncertain,
}
