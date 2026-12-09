//! Bounded extraction through the admitted model port, never memory promotion.
use crate::memory::{
    graph::{self, EntityInput, Graph},
    jobs::{self, registry, Context},
    ports::Model,
};
use memory_protocol::{
    memory::{
        jobs::Reference,
        providers::generation::{Mode, Request},
    },
    Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Postgres, Transaction};
use std::{collections::BTreeSet, sync::Arc};
#[derive(Clone)]
pub struct Entities {
    graph: Graph,
    model: Arc<dyn Model>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    items: Vec<Item>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    id: String,
    entities: Vec<EntityInput>,
}
impl Entities {
    pub fn new(graph: Graph, model: Arc<dyn Model>) -> Self {
        Self { graph, model }
    }
    pub fn register(&self, r: &mut registry::Registry) -> jobs::Result<()> {
        r.source("candidates", Arc::new(graph::CandidateSources))?;
        r.register(
            registry::Descriptor {
                kind: "memory.entities",
                capability: "remember",
                purpose: registry::PurposeClass::Learning,
            },
            Arc::new(self.clone()),
        )
    }
}
#[async_trait::async_trait]
impl registry::Handler for Entities {
    async fn execute(
        &self,
        ctx: &Context,
        payload: &Value,
    ) -> std::result::Result<registry::Step, registry::Failure> {
        if !payload.is_null() && payload != &json!({}) {
            return Err(registry::Failure::Permanent);
        }
        let r = ctx.reference();
        let mut a = self
            .graph
            .store
            .access(&r.scope, &r.fence, "remember", false)
            .await
            .map_err(|_| registry::Failure::Cancelled)?;
        a.learning().map_err(|_| registry::Failure::Cancelled)?;
        let mut evidence = graph::load(&mut a.tx, r)
            .await
            .map_err(|_| registry::Failure::Cancelled)?;
        let lineages = evidence
            .iter()
            .flat_map(|e| {
                e.record
                    .lineage_parents
                    .iter()
                    .copied()
                    .chain([e.reference.lineage])
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let incarnations = evidence
            .iter()
            .flat_map(|e| e.incarnations.iter().copied())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if lineages.len() > 128 || incarnations.len() > 128 {
            return Err(registry::Failure::Permanent);
        }
        sqlx::query("INSERT INTO memory_graph_enrichment(job_id,tenant_id,binding_id,actor_id,lineages,incarnations,sensitivities) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(job_id) DO NOTHING")
            .bind(ctx.job_id()).bind(r.scope.tenant_id).bind(r.scope.binding_id).bind(r.scope.actor_id).bind(lineages).bind(incarnations).bind(evidence.iter().map(|e|e.record.sensitivity.clone()).collect::<Vec<_>>()).execute(&mut *a.tx).await.map_err(|_|registry::Failure::Permanent)?;
        a.commit().await.map_err(|_| registry::Failure::Cancelled)?;
        let request = json!(Request::new(
            Mode::Entities,
            json!({"items":evidence.iter().map(|e|json!({"id":e.reference.id,"title":e.record.title,"content":e.record.content})).collect::<Vec<_>>()})
        ));
        if serde_json::to_vec(&request)
            .map_err(|_| registry::Failure::Permanent)?
            .len()
            > 24000
        {
            return Err(registry::Failure::Permanent);
        }
        let result = ctx
            .model(
                self.model.as_ref(),
                Mode::Entities.surface().key(),
                &request,
            )
            .await?;
        if serde_json::to_vec(&result)
            .map_err(|_| registry::Failure::InvalidOutput)?
            .len()
            > 65536
        {
            return Err(registry::Failure::InvalidOutput);
        }
        let output: Output = serde_json::from_value(result["output"].clone())
            .map_err(|_| registry::Failure::InvalidOutput)?;
        let expected: BTreeSet<_> = evidence.iter().map(|e| e.reference.id.as_str()).collect();
        let actual: BTreeSet<_> = output.items.iter().map(|e| e.id.as_str()).collect();
        if expected != actual || actual.len() != output.items.len() {
            return Err(registry::Failure::InvalidOutput);
        }
        for item in output.items {
            if item.entities.len() > 5 {
                return Err(registry::Failure::InvalidOutput);
            }
            let names = item
                .entities
                .iter()
                .map(EntityInput::normalized)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| registry::Failure::InvalidOutput)?;
            evidence
                .iter_mut()
                .find(|e| e.reference.id == item.id)
                .ok_or(registry::Failure::InvalidOutput)?
                .names = names;
        }
        Ok(registry::Step {
            done: true,
            result: json!({"job":ctx.job_id(),"evidence":evidence}),
        })
    }
    async fn commit(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        result: &Value,
    ) -> jobs::Result<()> {
        let job: Uuid = serde_json::from_value(result["job"].clone())?;
        let evidence = serde_json::from_value::<Vec<graph::Evidence>>(result["evidence"].clone())?;
        Graph::apply(tx, r, Some(job), &evidence).await
    }
}
