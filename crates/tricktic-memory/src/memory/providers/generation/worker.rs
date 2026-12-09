//! A worker serves many grants. Resolve each model under the admitted job,
//! using the project assignment current at dispatch.
use super::*;
use crate::memory::{
    jobs::registry::Failure,
    ports::{Model as ModelPort, Permit},
};

struct WorkerGeneration {
    providers: Providers,
    surface: Surface,
}
impl Providers {
    /// Does not create assignments, credentials, policies or provider probes.
    /// Each job resolves its own assignment and scoped custody.
    pub fn worker_generation(&self, surface: Surface) -> Result<Arc<dyn ModelPort>> {
        if !matches!(
            surface,
            Surface::Distill
                | Surface::DistillQualityJudge
                | Surface::UsefulnessJudge
                | Surface::PromotionAuditJudge
        ) {
            return Err(Error::Invalid);
        }
        Ok(Arc::new(WorkerGeneration {
            providers: self.clone(),
            surface,
        }))
    }
}
#[async_trait::async_trait]
impl ModelPort for WorkerGeneration {
    fn cloud(&self) -> bool {
        // The provider admission gate checks the resolved placement before egress.
        false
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
        if !p.internal || surface != self.surface.key() || r.mode.surface() != self.surface {
            return Err(Failure::Permanent);
        }
        let bound = self
            .providers
            .bind_generation(&p.reference.scope, &p.reference.fence, r.mode)
            .await
            .map_err(|e| match e {
                Error::Conflict | Error::Denied | Error::Cancelled => Failure::Cancelled,
                Error::NotFound => Failure::Credentials,
                Error::Unavailable => Failure::Unavailable,
                _ => Failure::Permanent,
            })?;
        bound.call(p, surface, input).await
    }
}
