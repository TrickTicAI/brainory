use super::*;
use crate::memory::{
    jobs::{
        self,
        registry::{self, Failure, Step},
        Context,
    },
    ports::Model,
};
use memory_protocol::memory::{
    jobs::Reference,
    providers::generation::{Mode as GenerationMode, Request},
};
use sqlx::{Postgres, Transaction};
use std::sync::Arc;
struct Auditor {
    quality: Quality,
    model: Arc<dyn Model>,
}
impl Quality {
    pub fn register_auditor(
        &self,
        r: &mut registry::Registry,
        model: Arc<dyn Model>,
    ) -> jobs::Result<()> {
        r.register(
            registry::Descriptor {
                kind: "memory.auto_promotion_audit",
                capability: "remember",
                purpose: registry::PurposeClass::Learning,
            },
            Arc::new(Auditor {
                quality: self.clone(),
                model,
            }),
        )
    }
}
pub(in crate::memory) fn independent(a: &Value, b: &Value) -> jobs::Result<()> {
    for identity in [a, b] {
        if identity["model"].as_str().is_none_or(str::is_empty)
            || identity["revision"].as_str().is_none_or(str::is_empty)
        {
            return Err(jobs::Error::Invalid);
        }
    }
    // Revision changes alone do not make the producer its own independent judge.
    if crate::memory::providers::generation::same_model(
        a["model"].as_str().ok_or(jobs::Error::Invalid)?,
        b["model"].as_str().ok_or(jobs::Error::Invalid)?,
    ) {
        return Err(jobs::Error::Denied);
    }
    Ok(())
}
async fn load(tx: &mut Transaction<'static, Postgres>, r: &Reference) -> jobs::Result<Value> {
    if r.sources.is_empty() || r.sources.len() > 10 || r.sources.iter().any(|v| v.family != "items")
    {
        return Err(jobs::Error::Invalid);
    }
    let mut items = vec![];
    for source in &r.sources {
        let value:Value=sqlx::query_scalar("SELECT payload FROM memory_item_versions WHERE binding_id=$1 AND tenant_id=$2 AND id=$3 AND revision=$4 AND is_latest AND status='active' AND payload IS NOT NULL AND sensitivity=ANY($5)")
            .bind(r.scope.binding_id).bind(r.scope.tenant_id).bind(&source.id).bind(source.revision).bind(&r.scope.sensitivities).fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Denied)?;
        let item: Record = serde_json::from_value(value)?;
        if item.requires_owner() || item.originating_candidate_id.is_none() {
            return Err(jobs::Error::Denied);
        }
        items.push(json!({"id":item.id,"revision":item.revision,"content":item.content,"summary":item.summary,"title":item.title}));
    }
    Ok(
        json!({"candidates":items,"counterexamples":criteria::memory_audit_negative_examples(),"rejection_rules":criteria::MEMORY_AUDIT_REJECTION_RULES}),
    )
}
#[async_trait::async_trait]
impl registry::Handler for Auditor {
    async fn execute(&self, ctx: &Context, _payload: &Value) -> std::result::Result<Step, Failure> {
        let r = ctx.reference();
        let mut a = self
            .quality
            .retrieval
            .store
            .access(&r.scope, &r.fence, "remember", false)
            .await
            .map_err(|_| Failure::Permanent)?;
        let evidence = load(&mut a.tx, r).await.map_err(|_| Failure::Permanent)?;
        a.commit().await.map_err(|_| Failure::Permanent)?;
        let input = json!(Request::new(
            GenerationMode::PromotionAudit,
            evidence.clone()
        ));
        let reply = ctx
            .model(
                self.model.as_ref(),
                "memory.auto_promotion_audit_judge",
                &input,
            )
            .await?;
        if reply["origin"] != "model" || reply["judged"] != true {
            return Err(Failure::InvalidOutput);
        }
        crate::memory::providers::generation::response(&input, &json!({"output":reply["output"]}))
            .map_err(|_| Failure::InvalidOutput)?;
        crate::memory::providers::generation::validate_identity(&reply["model"])
            .map_err(|_| Failure::InvalidOutput)?;
        if !reply["producer"].is_null() {
            independent(&reply["model"], &reply["producer"]).map_err(|_| Failure::InvalidOutput)?;
        }
        Ok(Step {
            done: true,
            result: json!({"job_id":ctx.job_id(),"evidence":evidence,"output":reply["output"],"model":reply["model"],"producer":reply["producer"]}),
        })
    }
    async fn commit(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        result: &Value,
    ) -> jobs::Result<()> {
        if load(tx, r).await? != result["evidence"] {
            return Err(jobs::Error::Conflict);
        }
        crate::memory::providers::generation::validate_identity(&result["model"])
            .map_err(|_| jobs::Error::Invalid)?;
        if !result["producer"].is_null() {
            independent(&result["model"], &result["producer"])?;
        }
        let values = result["output"]["results"]
            .as_array()
            .ok_or(jobs::Error::Invalid)?;
        let passed = |v: &Value| {
            v["approved"] == true
                && v["score"].as_f64().is_some_and(|n| n >= 0.70)
                && criteria::memory_audit_rejection_class(v["reason"].as_str().unwrap_or(""))
                    .is_none()
        };
        let approved = values.iter().filter(|v| passed(v)).count();
        let job: Uuid = serde_json::from_value(result["job_id"].clone())?;
        // EX-14: a memory that went live on a midband vote and fails this
        // recheck is listed for archiving. The worker archives it once this
        // job is done: archiving here would fence this job's own lease.
        let mut failed = vec![];
        for v in values.iter().filter(|v| !passed(v)) {
            let Some(source) = r.sources.iter().find(|s| v["id"] == s.id.as_str()) else {
                continue;
            };
            let value:Option<Value>=sqlx::query_scalar("SELECT payload FROM memory_item_versions WHERE binding_id=$1 AND tenant_id=$2 AND id=$3 AND revision=$4 AND is_latest AND status='active' AND payload IS NOT NULL")
                .bind(r.scope.binding_id).bind(r.scope.tenant_id).bind(&source.id).bind(source.revision).fetch_optional(&mut **tx).await?;
            if let Some(value) = value {
                let item: Record = serde_json::from_value(value)?;
                if crate::memory::candidates::settle::midband(&item) {
                    failed.push(item.id);
                }
            }
        }
        let precision = approved as f64 / values.len() as f64;
        let report = json!({"sample_size":values.len(),"approved":approved,"precision":precision,"precision_threshold":0.90,"independent":true,"results":values,"failed_midband":failed});
        sqlx::query("INSERT INTO memory_promotion_audits(job_id,binding_id,item_ids,lineages,model_identity,producer_identity,report) VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(job).bind(r.scope.binding_id).bind(r.sources.iter().map(|s|s.id.clone()).collect::<Vec<_>>()).bind(r.sources.iter().map(|s|s.lineage).collect::<Vec<_>>()).bind(&result["model"]).bind(&result["producer"]).bind(&report).execute(&mut **tx).await?;
        // Public scoreboards contain only aggregate verdicts, never sampled content.
        let aggregate = json!({"sample_size":values.len(),"approved":approved,"precision":precision,"precision_threshold":0.90,"independent":true});
        sqlx::query("INSERT INTO memory_quality_runs(id,binding_id,kind,day,state,report) VALUES($1,$2,'promotion_audit',(now() AT TIME ZONE 'UTC')::date,'completed',$3) ON CONFLICT(binding_id,kind,day) DO UPDATE SET report=excluded.report,state=excluded.state")
            .bind(job).bind(r.scope.binding_id).bind(aggregate).execute(&mut **tx).await?;
        for (code, active) in
            super::audit_status::states(tx, r.scope.binding_id, OffsetDateTime::now_utc()).await?
        {
            super::schedule::alarm(tx, r.scope.binding_id, code, active).await?;
        }
        Ok(())
    }
}
