use super::*;
use crate::memory::{
    jobs::registry::Failure,
    ports::{Model as ModelPort, Permit},
};
use memory_protocol::{
    memory::{Fence, Scope},
    Uuid,
};
pub struct BoundGeneration {
    providers: Providers,
    tenant: Uuid,
    binding: Uuid,
    mode: Mode,
    revision: i64,
    cloud: bool,
}
impl Providers {
    /// Bind the exact primary revision. Admission may select an explicitly tested backup.
    pub async fn bind_generation(
        &self,
        scope: &Scope,
        fence: &Fence,
        mode: Mode,
    ) -> Result<Arc<dyn ModelPort>> {
        self.listings(true).await;
        let mut a = self
            .store
            .access(
                scope,
                fence,
                if mode.recall_time() {
                    "recall"
                } else {
                    "remember"
                },
                false,
            )
            .await?;
        let (revision,value):(i64,Value)=sqlx::query_as("SELECT active_revision,active FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2")
            .bind(scope.binding_id).bind(mode.surface().key()).fetch_optional(&mut *a.tx).await?.ok_or(Error::Unavailable)?;
        let assignment = serde_json::from_value(value)?;
        self.validate_assignment(mode.surface(), &assignment)?;
        let memory_protocol::memory::providers::Assignment::Model { selection: m } = assignment
        else {
            return Err(Error::Unavailable);
        };
        if !self
            .adapters
            .get(&m.provider)
            .is_some_and(|p| p.generation_modes(&m).contains(&mode))
        {
            return Err(Error::Unavailable);
        }
        a.commit().await?;
        Ok(Arc::new(BoundGeneration {
            providers: self.clone(),
            tenant: scope.tenant_id,
            binding: scope.binding_id,
            mode,
            revision,
            cloud: m.placement == Placement::Cloud,
        }))
    }
}
#[async_trait::async_trait]
impl ModelPort for BoundGeneration {
    fn cloud(&self) -> bool {
        self.cloud
    }
    fn timeout(&self) -> Duration {
        Duration::from_millis(u64::from(MAX_TIMEOUT_MS) + 1000)
    }
    async fn call(
        &self,
        p: &Permit<'_>,
        surface: &str,
        input: &Value,
    ) -> std::result::Result<Value, Failure> {
        let r = request(input).map_err(|_| Failure::Permanent)?;
        if r.mode != self.mode
            || surface != self.mode.surface().key()
            || p.reference.scope.tenant_id != self.tenant
            || p.reference.scope.binding_id != self.binding
        {
            return Err(Failure::Permanent);
        }
        match self
            .providers
            .invoke(
                p,
                self.mode.surface(),
                self.revision,
                false,
                !self.mode.recall_time(),
                input,
            )
            .await
        {
            Ok(value) => Ok(
                json!({"output":value["output"],"origin":"model","judged":true,"failure":null,"model":value["model"],"producer":value["producer"],"routing":value["routing"]}),
            ),
            Err(e)
                if matches!(
                    e,
                    Error::Unavailable
                        | Error::Response
                        | Error::Timeout
                        | Error::Unknown
                        | Error::Refused
                ) && r.fallback == Fallback::Heuristic =>
            {
                self.providers
                    .generation_current(p)
                    .await
                    .map_err(|_| Failure::Permanent)?;
                fallback::output(
                    &r,
                    match e {
                        Error::Response => "invalid_output",
                        Error::Timeout => "timeout",
                        Error::Unknown => "uncertain",
                        Error::Refused => "refused",
                        _ => "unavailable",
                    },
                )
                .map_err(|_| Failure::Permanent)
            }
            Err(Error::Timeout) if r.mode == Mode::TaskStartChoice => Err(Failure::Timeout),
            Err(Error::Timeout | Error::Unknown) => Err(Failure::Uncertain),
            Err(Error::Response) => Err(Failure::InvalidOutput),
            Err(Error::Refused) => Err(Failure::Refused),
            Err(Error::Cancelled | Error::Conflict | Error::Denied) => Err(Failure::Cancelled),
            Err(Error::BackgroundUnavailable) => Err(Failure::ProviderOutage),
            Err(Error::Unavailable) => Err(Failure::Unavailable),
            Err(Error::Busy) => Err(Failure::Busy),
            Err(Error::Quota) => Err(Failure::Quota),
            Err(Error::NotFound) => Err(Failure::Credentials),
            Err(Error::JudgeIsWriter) => Err(Failure::JudgeIsWriter),
            Err(_) => Err(Failure::Permanent),
        }
    }
}
