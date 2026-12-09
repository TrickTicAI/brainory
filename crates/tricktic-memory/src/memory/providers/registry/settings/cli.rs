//! Owner-only version policy; the desired policy and History commit together.
use super::*;
use crate::memory::providers::managed::{Manager, Tool};
impl Providers {
    pub(super) async fn cli_policy(
        &self,
        a: &mut Access,
        provider: &str,
        method: &str,
        revision: i64,
        body: &Value,
    ) -> Result<Value> {
        let tool = Tool::from_provider(provider).ok_or(Error::NotFound)?;
        let (_, codex, claude) = self.managed.as_ref().ok_or(Error::NotFound)?;
        if !self.adapters.contains_key(provider) {
            return Err(Error::NotFound);
        }
        let default = if tool == Tool::Codex { *codex } else { *claude };
        let mut state = Manager::state(&mut a.tx, a.scope.tenant_id, tool, method == "PUT")
            .await
            .map_err(|_| Error::Unavailable)?;
        if method == "PUT" {
            if state.revision != revision {
                return Err(Error::Conflict);
            }
            let policy: api::CliPolicy = serde_json::from_value(body.clone())?;
            if let api::CliPolicy::Stay { version } = &policy {
                if !crate::memory::providers::managed::valid_version(version) {
                    return Err(Error::Invalid);
                }
            }
            state.policy = policy;
            state.revision += 1;
            state.checked = None;
            state.pending = None;
            state.candidate = None;
            state.refused = false;
            state.reason = Some("The selected policy will be checked before the next call. Work already running keeps its version.".into());
            Manager::save(&mut a.tx, a.scope.tenant_id, tool, &state)
                .await
                .map_err(|_| Error::Unavailable)?;
            record(
                a,
                "account",
                provider,
                "cli_policy_changed",
                json!({"policy":state.policy,"revision":state.revision}),
            )
            .await?;
        }
        let managed = default || state.revision > 0;
        let mut status = if managed {
            state.status()
        } else {
            crate::memory::providers::managed::State::default().status()
        };
        status.managed = managed;
        reply(status)
    }
}
