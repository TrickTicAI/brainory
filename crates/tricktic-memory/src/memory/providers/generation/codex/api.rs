//! Owner routes for the Codex login and its model list. Replies never carry
//! the login itself.
use super::*;
use crate::memory::{providers::credentials::login::Signer, store::items::Access};
use memory_protocol::memory::ActorKind;

fn error(f: Failure) -> Error {
    match f {
        Failure::Credentials => Error::NotFound,
        Failure::Quota => Error::Quota,
        Failure::Reported(r) => match r.class {
            Class::Credentials => Error::NotFound,
            Class::Quota => Error::Quota,
            _ => Error::Unavailable,
        },
        _ => Error::Unavailable,
    }
}
impl Providers {
    pub fn with_codex(mut self, codex: CodexSubscription) -> Self {
        self.codex = Some(codex);
        self
    }
    /// The account's device sign-in: `GET` reads it, `POST` starts one or
    /// returns the one already waiting, `DELETE` cancels it. Owner only.
    pub(in crate::memory::providers) async fn codex_login(
        &self,
        a: &Access,
        method: &str,
    ) -> Result<Value> {
        if a.scope.actor_kind != ActorKind::Owner {
            return Err(Error::Denied);
        }
        let codex = self.codex.as_ref().ok_or(Error::Unavailable)?;
        let tenant = a.scope.tenant_id;
        match method {
            "GET" => Ok(codex.login_view(tenant)),
            "POST" => {
                let by = Signer {
                    actor_id: a.scope.actor_id,
                    owner: true,
                    binding_id: a.scope.binding_id,
                };
                codex.login_start(tenant, Some(by)).await.map_err(error)
            }
            "DELETE" => Ok(codex.login_cancel(tenant)),
            _ => Err(Error::NotFound),
        }
    }
    /// `path` is the part after `/settings/`.
    pub(in crate::memory::providers) async fn codex_operation(
        &self,
        a: &mut Access,
        method: &str,
        path: &str,
        body: &Value,
    ) -> Result<Value> {
        if a.scope.actor_kind != ActorKind::Owner {
            return Err(Error::Denied);
        }
        if !(body.is_null() || *body == json!({})) {
            return Err(Error::Invalid);
        }
        let codex = self.codex.as_ref().ok_or(Error::Unavailable)?;
        let tenant = a.scope.tenant_id;
        let login = match (method, path) {
            ("GET", "codex-models") => {
                let models = codex.models(tenant).await.map_err(error)?;
                return Ok(
                    json!({"provider":PROVIDER,"models":models,"message":"Models this Codex login offers. Any of them can be the Writer or the Judge after a passing test."}),
                );
            }
            (method, "codex-login") => self.codex_login(a, method).await?,
            _ => return Err(Error::NotFound),
        };
        let stored = codex.0.logins.status(tenant).await?;
        let (state, message) = if stored.is_null() || stored["revoked"] == true {
            (
                "not_connected",
                "No Codex subscription is connected to this account.",
            )
        } else if stored["lost"] == true {
            (
                "sign_in_again",
                "Codex no longer accepts this login. Sign in again to keep using Codex models.",
            )
        } else {
            (
                "connected",
                "Codex is connected. Every project uses this login.",
            )
        };
        Ok(json!({
            "provider":PROVIDER,
            "account":{"state":state,"message":message,"revision":stored["revision"],
                "connected_at":stored["connected_at"],"renewed_at":stored["renewed_at"],"lost_at":stored["lost_at"]},
            "login":login,
        }))
    }
}
