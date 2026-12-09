use super::*;
use crate::memory::domain::Applicability;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntityInput {
    pub name: String,
    pub kind: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
}
impl EntityInput {
    pub(in crate::memory) fn normalized(&self) -> Result<Self> {
        let name = text(&self.name)?;
        key(&name)?;
        let kind = self
            .kind
            .as_deref()
            .unwrap_or("concept")
            .trim()
            .to_ascii_lowercase();
        if !KINDS.contains(&kind.as_str()) || self.aliases.len() > 8 {
            return Err(Error::Invalid);
        }
        let mut names = BTreeMap::new();
        names.insert(key(&name)?, name.clone());
        for alias in &self.aliases {
            let alias = text(alias)?;
            names.insert(key(&alias)?, alias);
        }
        Ok(Self {
            name,
            kind: Some(kind),
            aliases: names.into_values().collect(),
        })
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Relation {
    pub source_entity_id: Uuid,
    pub target_entity_id: Uuid,
    pub relation_kind: String,
    /// Exact authorized source statement, supplied by explicit owner curation.
    pub quote: String,
    pub valid_from: String,
    pub valid_until: Option<String>,
}
impl Graph {
    pub(in crate::memory) async fn apply(
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        job: Option<Uuid>,
        evidence: &[Evidence],
    ) -> jobs::Result<()> {
        sqlx::query("SET LOCAL statement_timeout='2000ms'")
            .execute(&mut **tx)
            .await?;
        let current = load(tx, r).await?;
        if current.len() != evidence.len()
            || current.iter().zip(evidence).any(|(a, b)| {
                a.reference != b.reference
                    || a.record != b.record
                    || a.incarnations != b.incarnations
            })
        {
            return Err(jobs::Error::Conflict);
        }
        for e in evidence {
            if e.names.len() > 5 {
                return Err(jobs::Error::Invalid);
            }
            let (app, obs) = match &e.record.applicability {
                Applicability::Workspace { observation } => {
                    (observation.workspace_id, Some(observation.id))
                }
                _ => (r.scope.binding_id, None),
            };
            let id:Uuid=sqlx::query_scalar("INSERT INTO memory_graph_evidence(id,binding_id,tenant_id,family,source_id,revision,lineage,incarnation,sensitivity,applicability_key,observation_id,job_id,lineages,incarnations,original_entity_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15) ON CONFLICT(binding_id,family,source_id,revision,incarnation) WHERE migration_origin IS NULL DO UPDATE SET source_id=excluded.source_id RETURNING id")
                .bind(Uuid::new_v4()).bind(r.scope.binding_id).bind(r.scope.tenant_id).bind(&e.reference.family).bind(&e.reference.id).bind(e.reference.revision).bind(e.reference.lineage).bind(e.reference.incarnation).bind(&e.record.sensitivity).bind(app).bind(obs).bind(job).bind(e.record.lineage_parents.iter().copied().chain([e.reference.lineage]).collect::<Vec<_>>()).bind(&e.incarnations).bind(&e.record.entity_id).fetch_one(&mut **tx).await?;
            let mut entities = vec![];
            for input in &e.names {
                let n = input.normalized()?;
                let found:Vec<Uuid>=sqlx::query_scalar("SELECT DISTINCT g.id FROM memory_graph_entities g JOIN memory_graph_memberships m ON m.entity_id=g.id WHERE g.binding_id=$1 AND g.applicability_key=$2 AND g.kind=$3 AND g.merged_into IS NULL AND EXISTS(SELECT 1 FROM jsonb_array_elements_text(m.names) x WHERE btrim(lower(regexp_replace(x,'[^a-zA-Z0-9]+','-','g')),'-')=$4) ORDER BY g.id LIMIT 2")
                    .bind(r.scope.binding_id).bind(app).bind(&n.kind).bind(key(&n.name)?).fetch_all(&mut **tx).await?;
                if found.len() > 1 {
                    // An ambiguous extracted alias identifies neither entity.
                    // Other names from this source can still be linked safely.
                    continue;
                }
                let entity = if let Some(id) = found.first().copied() {
                    id
                } else {
                    sqlx::query_scalar("INSERT INTO memory_graph_entities(id,binding_id,applicability_key,kind,canonical_name,normalized_name) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(binding_id,applicability_key,kind,normalized_name) WHERE merged_into IS NULL DO UPDATE SET updated_at=memory_graph_entities.updated_at RETURNING id")
                        .bind(Uuid::new_v4()).bind(r.scope.binding_id).bind(app).bind(&n.kind).bind(&n.name).bind(key(&n.name)?).fetch_one(&mut **tx).await?
                };
                sqlx::query("INSERT INTO memory_graph_memberships(entity_id,evidence_id,names) VALUES($1,$2,$3) ON CONFLICT DO NOTHING").bind(entity).bind(id).bind(json!(n.aliases)).execute(&mut **tx).await?;
                if !entities.contains(&entity) {
                    entities.push(entity);
                }
            }
            // Co-occurrence is an association, never a causal or durable fact.
            for (i, left) in entities.iter().enumerate() {
                for right in entities.iter().skip(i + 1) {
                    sqlx::query("INSERT INTO memory_graph_relations(id,source_entity_id,target_entity_id,evidence_id,relation_kind,confidence,valid_from,valid_until,provenance) VALUES($1,$2,$3,$4,'relates_to','inferred',$5,$6,$7) ON CONFLICT DO NOTHING")
                    .bind(Uuid::new_v4()).bind(left).bind(right).bind(id).bind(domain::timestamp(&e.record.valid_from).map_err(|_|jobs::Error::Invalid)?).bind(e.record.valid_until.as_deref().map(domain::timestamp).transpose().map_err(|_|jobs::Error::Invalid)?).bind(json!({"association":"co_mentioned","source":e.reference,"trust_tier":"derived_untrusted","job_id":job})).execute(&mut **tx).await?;
                }
            }
        }
        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1").bind(r.scope.binding_id).execute(&mut **tx).await?;
        Ok(())
    }
    /// Explicit evidence-backed owner relationship, independent of model output.
    pub async fn relate(&self, r: &Reference, key: &str, relation: Relation) -> Result<Value> {
        if r.scope.actor_kind != memory_protocol::memory::ActorKind::Owner
            || r.sources.len() != 1
            || !RELATIONS.contains(&relation.relation_kind.as_str())
            || relation.source_entity_id == relation.target_entity_id
        {
            return Err(Error::Invalid);
        }
        let mut a = self
            .store
            .access(&r.scope, &r.fence, "memory.manage_content", true)
            .await?;
        a.learning()?;
        let evidence = load(&mut a.tx, r).await.map_err(|_| Error::Denied)?;
        a.authorize_record(&evidence[0].record)?;
        if evidence[0].record.instruction_risk != "none"
            || evidence[0].record.trust_tier == "derived_untrusted"
        {
            return Err(Error::Denied);
        }
        if relation.quote.trim().len() < 3
            || relation.quote.len() > 2000
            || !evidence[0].record.content.contains(&relation.quote)
        {
            return Err(Error::Invalid);
        }
        let mac = a.request_mac(&json!({"relate":relation,"reference":r}))?;
        self.visible_entity(
            &mut a,
            relation.source_entity_id,
            r.workspace_id,
            r.observation_id,
        )
        .await?;
        self.visible_entity(
            &mut a,
            relation.target_entity_id,
            r.workspace_id,
            r.observation_id,
        )
        .await?;
        if let Some(v) = a.replay(key, &mac).await? {
            a.commit().await?;
            return Ok(v);
        }
        let id:Uuid=sqlx::query_scalar("SELECT id FROM memory_graph_evidence WHERE binding_id=$1 AND family=$2 AND source_id=$3 AND revision=$4 AND incarnation=$5 AND migration_origin IS NULL")
            .bind(r.scope.binding_id).bind(&r.sources[0].family).bind(&r.sources[0].id).bind(r.sources[0].revision).bind(r.sources[0].incarnation).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        let linked:i64=sqlx::query_scalar("SELECT count(*) FROM memory_graph_memberships WHERE evidence_id=$1 AND entity_id=ANY($2)").bind(id).bind([relation.source_entity_id,relation.target_entity_id].as_slice()).fetch_one(&mut *a.tx).await?;
        if linked != 2 {
            return Err(Error::Denied);
        }
        let from = domain::timestamp(&relation.valid_from)?;
        let until = relation
            .valid_until
            .as_deref()
            .map(domain::timestamp)
            .transpose()?;
        if until.is_some_and(|t| t <= from) {
            return Err(Error::Invalid);
        }
        // A new owner edit retains the previous relationship and quotation.
        // Same-key replay returned above and does not create duplicate history.
        sqlx::query("INSERT INTO memory_graph_relation_history(id,edge_id,evidence_id,payload,reason) SELECT gen_random_uuid(),id,evidence_id,to_jsonb(r),'owner_curation' FROM memory_graph_relations r WHERE source_entity_id=$1 AND target_entity_id=$2 AND evidence_id=$3 AND relation_kind=$4")
            .bind(relation.source_entity_id).bind(relation.target_entity_id).bind(id)
            .bind(&relation.relation_kind).execute(&mut *a.tx).await?;
        let edge:Uuid=sqlx::query_scalar("INSERT INTO memory_graph_relations(id,source_entity_id,target_entity_id,evidence_id,relation_kind,confidence,valid_from,valid_until,provenance) VALUES($1,$2,$3,$4,$5,'confirmed',$6,$7,$8) ON CONFLICT(source_entity_id,target_entity_id,evidence_id,relation_kind) DO UPDATE SET provenance=excluded.provenance,valid_from=excluded.valid_from,valid_until=excluded.valid_until RETURNING id")
            .bind(Uuid::new_v4()).bind(relation.source_entity_id).bind(relation.target_entity_id).bind(id).bind(&relation.relation_kind).bind(from).bind(until).bind(json!({"owner_actor":r.scope.actor_id,"quote":relation.quote,"source":r.sources[0]})).fetch_one(&mut *a.tx).await?;
        a.advance().await?;
        let result = a
            .save_receipt(key, &mac, vec![], json!({"edge_id":edge}))
            .await?;
        a.commit().await?;
        Ok(result)
    }
}
