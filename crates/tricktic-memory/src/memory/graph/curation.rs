//! Explicit owner curation of current stored evidence; no model or promotion.
use super::*;
use memory_protocol::memory::{jobs::Purpose, ActorKind, Dispatch};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    source: SourceRef,
    #[serde(default)]
    names: Vec<EntityInput>,
    relation: Option<Relation>,
    workspace_id: Option<Uuid>,
    observation_id: Option<Uuid>,
}

impl Graph {
    pub(super) async fn curate(&self, r: &Dispatch, route: &str) -> Result<Value> {
        if r.scope.actor_kind != ActorKind::Owner
            || r.query.is_some()
            || serde_json::to_vec(&r.body)?.len() > 16000
        {
            return Err(Error::Denied);
        }
        let input: Request = serde_json::from_value(r.body.clone())?;
        let key = r.idempotency_key.as_deref().ok_or(Error::Invalid)?;
        if key.is_empty() || key.len() > 128 || input.source.family != "items" {
            return Err(Error::Invalid);
        }
        if r.expected_revision
            .as_deref()
            .is_none_or(|v| v.trim_matches('"') != input.source.revision.to_string())
        {
            return Err(Error::Conflict);
        }
        let reference = Reference {
            scope: r.scope.clone(),
            fence: r.fence.clone(),
            purpose: Purpose::Learning,
            egress_revision: 0,
            sources: vec![input.source],
            workspace_id: input.workspace_id,
            observation_id: input.observation_id,
        };
        if route == "relations" {
            if !input.names.is_empty() {
                return Err(Error::Invalid);
            }
            return self
                .relate(&reference, key, input.relation.ok_or(Error::Invalid)?)
                .await;
        }
        if route != "evidence"
            || input.relation.is_some()
            || input.names.is_empty()
            || input.names.len() > 5
        {
            return Err(Error::Invalid);
        }
        let mut a = self
            .store
            .access(&r.scope, &r.fence, "memory.manage_content", true)
            .await?;
        a.learning()?;
        let mut evidence = load(&mut a.tx, &reference)
            .await
            .map_err(|_| Error::Denied)?;
        let record = &evidence[0].record;
        a.authorize_record(record)?;
        if record.instruction_risk != "none" || record.trust_tier == "derived_untrusted" {
            return Err(Error::Denied);
        }
        // Each supplied name/alias must literally occur in this authorized record.
        // Curation never manufactures an entity from another project's text.
        let content = format!("{}\n{}\n{}", record.title, record.summary, record.content);
        for name in &input.names {
            let normalized = name.normalized()?;
            if !content.contains(&normalized.name)
                || normalized
                    .aliases
                    .iter()
                    .any(|alias| !content.contains(alias))
            {
                return Err(Error::Invalid);
            }
        }
        let mac = a.request_mac(&json!({"curate_evidence":input.names,"reference":reference}))?;
        if let Some(old) = a.replay(key, &mac).await? {
            a.commit().await?;
            return Ok(old);
        }
        evidence[0].names = input.names;
        Self::apply(&mut a.tx, &reference, None, &evidence)
            .await
            .map_err(|_| Error::Denied)?;
        let entities: Vec<Uuid> = sqlx::query_scalar("SELECT m.entity_id FROM memory_graph_memberships m JOIN memory_graph_evidence e ON e.id=m.evidence_id WHERE e.binding_id=$1 AND e.family=$2 AND e.source_id=$3 AND e.revision=$4 AND e.incarnation=$5 ORDER BY m.entity_id")
            .bind(r.scope.binding_id).bind(&reference.sources[0].family).bind(&reference.sources[0].id)
            .bind(reference.sources[0].revision).bind(reference.sources[0].incarnation)
            .fetch_all(&mut *a.tx).await?;
        let result = a
            .save_receipt(
                key,
                &mac,
                vec![],
                json!({"source":reference.sources[0],"entity_ids":entities}),
            )
            .await?;
        a.commit().await?;
        Ok(result)
    }
}
