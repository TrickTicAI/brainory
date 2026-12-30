//! Bounded embedding transport shape; space lifecycle/reindex belongs to 25.
use super::*;
use memory_protocol::Uuid;
use sqlx::{Postgres, Transaction};
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    texts: Vec<String>,
    purpose: String,
    dimensions: usize,
}
pub(super) fn request(input: &Value) -> Result<()> {
    let r: Request = serde_json::from_value(input.clone())?;
    if r.texts.is_empty()
        || r.texts.len() > 32
        || r.texts.iter().any(|s| s.is_empty())
        || !(1..=4096).contains(&r.dimensions)
        || !matches!(r.purpose.as_str(), "query" | "document")
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

impl Providers {
    pub(in crate::memory) fn embedding_contracts(
        &self,
    ) -> Vec<memory_protocol::memory::providers::embeddings::AdapterContract> {
        self.adapters
            .keys()
            .filter_map(|id| crate::memory::providers::embeddings::contract(id).ok())
            .collect()
    }
    /// API and worker share the same exact resolver. Only explicitly approved
    /// spaces may retain a historical assignment after a settings change.
    pub(in crate::memory) async fn assignment_at(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        binding: Uuid,
        surface: Surface,
        revision: i64,
        draft: bool,
    ) -> Result<Assignment> {
        let row = sqlx::query("SELECT active,draft FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2 AND (CASE WHEN $4 THEN revision ELSE active_revision END)=$3 FOR SHARE")
            .bind(binding).bind(surface.key()).bind(revision).bind(draft).fetch_optional(&mut **tx).await?;
        if let Some(row) = row {
            return Ok(serde_json::from_value(if draft {
                row.try_get::<Option<Value>, _>("draft")?
                    .ok_or(Error::Conflict)?
            } else {
                row.try_get("active")?
            })?);
        }
        if !draft && surface == Surface::Embedding {
            let model: Option<Value> = sqlx::query_scalar("SELECT e.assignment FROM memory_embedding_spaces e JOIN memory_provider_history h ON h.binding_id=e.binding_id AND h.surface='memory.embedding' AND h.revision=e.assignment_revision AND h.active=jsonb_build_object('state','model','selection',e.assignment) WHERE e.binding_id=$1 AND e.assignment_revision=$2 AND e.state<>'retired' AND EXISTS(SELECT 1 FROM memory_provider_assignments a WHERE a.binding_id=e.binding_id AND a.surface='memory.embedding' AND a.active->>'state'='model') FOR SHARE OF e,h")
                .bind(binding).bind(revision).fetch_optional(&mut **tx).await?;
            if let Some(model) = model {
                return Ok(Assignment::Model {
                    selection: Box::new(serde_json::from_value(model)?),
                });
            }
        }
        Err(Error::Conflict)
    }
    pub(in crate::memory) async fn embedding_selection(
        &self,
        a: &mut Access,
        space: Option<Uuid>,
    ) -> Result<(i64, Model)> {
        let revision: i64 = if let Some(id) = space {
            sqlx::query_scalar("SELECT assignment_revision FROM memory_embedding_spaces WHERE id=$1 AND binding_id=$2 AND state<>'retired' FOR SHARE")
                .bind(id).bind(a.scope.binding_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?
        } else {
            sqlx::query_scalar("SELECT active_revision FROM memory_provider_assignments WHERE binding_id=$1 AND surface='memory.embedding' FOR SHARE")
                .bind(a.scope.binding_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::Unavailable)?
        };
        let assignment = self
            .assignment_at(
                &mut a.tx,
                a.scope.binding_id,
                Surface::Embedding,
                revision,
                false,
            )
            .await?;
        self.validate_assignment(Surface::Embedding, &assignment)?;
        let Assignment::Model { selection } = assignment else {
            return Err(Error::Unavailable);
        };
        Ok((revision, *selection))
    }
    pub async fn bind_embedding_space(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: Uuid,
    ) -> Result<std::sync::Arc<dyn crate::memory::ports::Model>> {
        let mut a = self.management(scope, fence, false).await?;
        let (revision, model) = self.embedding_selection(&mut a, Some(id)).await?;
        a.commit().await?;
        Ok(std::sync::Arc::new(super::super::runtime::BoundModel {
            providers: self.clone(),
            surface: Surface::Embedding,
            revision,
            cloud: model.placement == Placement::Cloud,
        }))
    }
    /// Whether the installed adapter can send this request for the model.
    pub(in crate::memory) fn embedding_sends(&self, model: &Model, input: &Value) -> bool {
        self.adapters
            .get(&model.provider)
            .is_some_and(|adapter| adapter.sends(model, input))
    }
    /// The most one attempt costs at the provider's listed price, for a
    /// preview; `None` when no price is known. It refuses nothing.
    pub(in crate::memory) fn embedding_estimate(
        &self,
        model: &Model,
        input: &Value,
    ) -> Option<u64> {
        self.adapters.get(&model.provider)?.estimate(model, input)
    }
    pub(in crate::memory) async fn embedding_admission(
        &self,
        a: &mut Access,
        model: &Model,
        sensitivities: &[String],
    ) -> Result<u8> {
        Ok(self.embedding_account(a, model, sensitivities).await?.0)
    }
    /// The same admission, with the identity of the account key it found.
    pub(in crate::memory::providers) async fn embedding_account(
        &self,
        a: &mut Access,
        model: &Model,
        sensitivities: &[String],
    ) -> Result<(u8, (Uuid, i64))> {
        let mut attempts = 3;
        let ids = [a.scope.tenant_id, a.scope.binding_id];
        for (_, _, value) in
            super::super::policy::shared(&mut a.tx, a.scope.tenant_id, &ids).await?
        {
            let p: Policy = serde_json::from_value(value)?;
            super::super::policy::validate(&p)?;
            if !super::super::policy::allows(&p, model, sensitivities) {
                return Err(Error::Denied);
            }
            // Actual call limits are checked and counted by reserve(), including
            // zero limits. A preflight must not silently refuse the call here.
            attempts = attempts.min(p.limits.max_attempts);
        }
        let key = self
            .account_key(&mut a.tx, a.scope.tenant_id, model)
            .await?
            .ok_or(Error::NotFound)?;
        Ok((attempts, key))
    }
}
pub(super) fn response(model: &Model, input: &Value, value: &Value) -> Result<()> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        space: String,
        vectors: Vec<Vec<f64>>,
        #[serde(default)]
        usage: Option<memory_protocol::memory::providers::embeddings::Usage>,
    }
    let req: Request = serde_json::from_value(input.clone())?;
    let reply: Reply = serde_json::from_value(value.clone())?;
    if let Some(memory_protocol::memory::providers::embeddings::Usage::Reported {
        input_tokens,
        total_tokens,
    }) = reply.usage
    {
        let bound = req.texts.iter().map(|t| t.len() as u64 + 128).sum::<u64>();
        if input_tokens == 0 || total_tokens < input_tokens || total_tokens > bound {
            return Err(Error::Invalid);
        }
    }
    if model.space.as_deref() != Some(&reply.space)
        || reply.vectors.len() != req.texts.len()
        || reply.vectors.iter().any(|v| {
            v.len() != req.dimensions
                || v.iter().any(|v| !v.is_finite())
                || !v.iter().any(|v| *v != 0.0)
                || !v.iter().map(|v| v * v).sum::<f64>().is_finite()
        })
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
