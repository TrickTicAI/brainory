use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub search: Option<String>,
    pub kind: Option<String>,
    pub workspace_id: Option<Uuid>,
    pub observation_id: Option<Uuid>,
    pub focus_entity_id: Option<Uuid>,
    pub entity_id: Option<Uuid>,
    pub relation_kind: Option<String>,
    pub limit: Option<usize>,
    pub node_limit: Option<usize>,
    pub edge_limit: Option<usize>,
    pub max_depth: Option<u8>,
    pub top_member_limit: Option<usize>,
    pub cursor: Option<String>,
}
pub(super) const VISIBLE: &str =
    "WITH ve AS MATERIALIZED (SELECT * FROM memory_graph_visible_evidence($1,$2,$3,$4))";
pub(super) const ENTITY:&str="SELECT jsonb_build_object('id',g.id,'canonical_name',CASE WHEN EXISTS(SELECT 1 FROM memory_graph_memberships m JOIN ve ON ve.id=m.evidence_id WHERE m.entity_id=g.id AND m.names ? g.canonical_name) THEN g.canonical_name ELSE (SELECT m.names->>0 FROM memory_graph_memberships m JOIN ve ON ve.id=m.evidence_id WHERE m.entity_id=g.id ORDER BY m.evidence_id LIMIT 1) END,'kind',g.kind,'revision',g.revision,'merged_into',g.merged_into,'scope_type',$5,'scope_id',$6,'workspace_id',CASE WHEN g.applicability_key<>$1 THEN g.applicability_key END,'observation_id',$4,'item_count',(SELECT count(DISTINCT (ve.current_item_id,ve.candidate_id)) FROM memory_graph_memberships m JOIN ve ON ve.id=m.evidence_id WHERE m.entity_id=g.id),'allowed_actions',CASE WHEN $7 AND NOT EXISTS(SELECT 1 FROM memory_graph_memberships m WHERE m.entity_id=g.id AND NOT EXISTS(SELECT 1 FROM ve WHERE ve.id=m.evidence_id)) THEN '[\"rename\",\"merge\"]'::jsonb ELSE '[]'::jsonb END,'updated_at',g.updated_at) FROM memory_graph_entities g WHERE g.binding_id=$1 AND EXISTS(SELECT 1 FROM memory_graph_memberships m JOIN ve ON ve.id=m.evidence_id WHERE m.entity_id=g.id)";
impl Query {
    pub(super) fn validate(&self) -> Result<()> {
        if !(1..=6).contains(&self.top_member_limit.unwrap_or(6))
            || !(1..=100).contains(&self.limit.unwrap_or(50))
            || !(2..=100).contains(&self.node_limit.unwrap_or(100))
            || !(1..=200).contains(&self.edge_limit.unwrap_or(200))
            || !(1..=8).contains(&self.max_depth.unwrap_or(1))
            || self.search.as_ref().is_some_and(|s| s.len() > 240)
            || self.kind.as_deref().is_some_and(|s| !KINDS.contains(&s))
            || self
                .relation_kind
                .as_deref()
                .is_some_and(|s| !RELATIONS.contains(&s))
            || self.cursor.as_ref().is_some_and(|s| s.len() > 12000)
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}
#[derive(Serialize, Deserialize, Default)]
pub(super) struct Position {
    pub(super) after: Option<Uuid>,
    pub(super) after_kind: Option<String>,
    pub(super) frontier: Vec<Uuid>,
    pub(super) visited: Vec<Uuid>,
    pub(super) next: Vec<Uuid>,
    pub(super) depth: u8,
}
#[derive(Serialize, Deserialize)]
struct Cursor {
    position: Position,
    authorization: String,
    snapshot: i64,
    query: Query,
    route: String,
    expires: i64,
}
impl Graph {
    pub(super) fn decode(a: &Access, q: &Query, route: &str) -> Result<Position> {
        let Some(token) = &q.cursor else {
            return Ok(Position::default());
        };
        let (data, mac) = token.split_once('.').ok_or(Error::Invalid)?;
        let bytes = URL_SAFE_NO_PAD.decode(data).map_err(|_| Error::Invalid)?;
        let value: Value = serde_json::from_slice(&bytes)?;
        // Constant-time MAC comparison via HMAC verification.
        use hmac::{Hmac, Mac};
        use sha2::Sha256;
        let mut verifier =
            Hmac::<Sha256>::new_from_slice(a.secret.as_bytes()).map_err(|_| Error::Invalid)?;
        verifier.update(&serde_json::to_vec(&value)?);
        verifier
            .verify_slice(&hex::decode(mac).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?;
        let c: Cursor = serde_json::from_value(value)?;
        let mut expected = q.clone();
        expected.cursor = None;
        if c.authorization != a.request_mac(&json!({"scope":a.scope,"fence":a.fence}))?
            || c.snapshot != a.snapshot
            || c.query != expected
            || c.route != route
            || c.expires <= OffsetDateTime::now_utc().unix_timestamp()
        {
            return Err(Error::Conflict);
        }
        if c.position.frontier.len() > 100
            || c.position.visited.len() > 100
            || c.position.next.len() > 100
        {
            return Err(Error::Invalid);
        }
        Ok(c.position)
    }
    pub(super) fn encode(a: &Access, q: &Query, route: &str, position: Position) -> Result<String> {
        let mut query = q.clone();
        query.cursor = None;
        let value = json!(Cursor {
            position,
            authorization: a.request_mac(&json!({"scope":a.scope,"fence":a.fence}))?,
            snapshot: a.snapshot,
            query,
            route: route.into(),
            expires: OffsetDateTime::now_utc().unix_timestamp() + 300
        });
        Ok(format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&value)?),
            a.request_mac(&value)?
        ))
    }
    pub(in crate::memory) async fn visible_entity(
        &self,
        a: &mut Access,
        id: Uuid,
        workspace: Option<Uuid>,
        observation: Option<Uuid>,
    ) -> Result<Value> {
        let query = format!("{VISIBLE} {ENTITY} AND g.id=$8");
        let v = sqlx::query_scalar(&query)
            .bind(a.scope.binding_id)
            .bind(&a.scope.sensitivities)
            .bind(workspace)
            .bind(observation)
            .bind(&a.scope.scope_type)
            .bind(&a.scope.upstream_project_id)
            .bind(
                !a.scope.read_only
                    && a.scope
                        .capabilities
                        .iter()
                        .any(|c| c == "memory.manage_content"),
            )
            .bind(id)
            .fetch_optional(&mut *a.tx)
            .await?
            .ok_or(Error::NotFound)?;
        Ok(v)
    }
    pub async fn page(&self, s: &Scope, f: &Fence, q: Query, route: &str) -> Result<Value> {
        q.validate()?;
        if !["entities", "neighborhood", "clusters", "rejected-for"].contains(&route) {
            return Err(Error::Invalid);
        }
        let mut a = self.store.access(s, f, "memory.inspect", false).await?;
        if f.mode == memory_protocol::memory::Mode::Off {
            return Err(Error::Denied);
        }
        sqlx::query("SET LOCAL statement_timeout='2000ms'")
            .execute(&mut *a.tx)
            .await?;
        let mut position = Self::decode(&a, &q, route)?;
        let limit = q.limit.unwrap_or(50);
        let mut limited = false;
        let mut edges: Vec<Value> = vec![];
        let entities: Vec<Value>;
        let mut more = false;
        let mut focus = None;
        let mut clusters = None;
        if route == "clusters" {
            let mut rows = self
                .clusters(&mut a, &q, position.after_kind.as_deref())
                .await?;
            more = rows.len() > limit;
            rows.truncate(limit);
            position.after_kind = rows
                .last()
                .and_then(|v| v["kind"].as_str())
                .map(str::to_owned);
            entities = rows
                .iter()
                .flat_map(|v| v["top_members"].as_array().unwrap().iter().cloned())
                .collect();
            clusters = Some(rows);
        } else if route == "entities" {
            let query=format!("{VISIBLE} {ENTITY} AND g.merged_into IS NULL AND ($8::uuid IS NULL OR g.id>$8) AND ($9::text IS NULL OR g.kind=$9) AND ($10::text IS NULL OR EXISTS(SELECT 1 FROM memory_graph_memberships m JOIN ve ON ve.id=m.evidence_id CROSS JOIN LATERAL jsonb_array_elements_text(m.names) n WHERE m.entity_id=g.id AND strpos(lower(n),lower($10))>0)) ORDER BY g.id LIMIT $11");
            let mut values: Vec<Value> = sqlx::query_scalar(&query)
                .bind(s.binding_id)
                .bind(&s.sensitivities)
                .bind(q.workspace_id)
                .bind(q.observation_id)
                .bind(&s.scope_type)
                .bind(&s.upstream_project_id)
                .bind(!s.read_only && s.capabilities.iter().any(|c| c == "memory.manage_content"))
                .bind(position.after)
                .bind(&q.kind)
                .bind(&q.search)
                .bind((limit + 1) as i64)
                .fetch_all(&mut *a.tx)
                .await?;
            more = values.len() > limit;
            values.truncate(limit);
            position.after = values
                .last()
                .and_then(|v| v["id"].as_str())
                .and_then(|v| v.parse().ok());
            entities = values;
        } else {
            let root = q.focus_entity_id.or(q.entity_id).ok_or(Error::Invalid)?;
            focus = Some(
                self.visible_entity(&mut a, root, q.workspace_id, q.observation_id)
                    .await?,
            );
            if position.frontier.is_empty() {
                position.frontier = vec![root];
                position.visited = vec![root];
            }
            let cap = limit.min(q.edge_limit.unwrap_or(200));
            let node_cap = q.node_limit.unwrap_or(100);
            let mut page_ids = BTreeSet::from([root]);
            loop {
                if position.frontier.is_empty() || position.depth >= q.max_depth.unwrap_or(1) {
                    break;
                }
                let query=format!("{VISIBLE} SELECT jsonb_build_object('id',e.id,'source_entity_id',e.source_entity_id,'target_entity_id',e.target_entity_id,'relation_kind',e.relation_kind,'confidence',e.confidence,'valid_from',e.valid_from,'valid_until',e.valid_until,'evidence_memory_item_id',ve.current_item_id,'evidence_memory_candidate_id',ve.candidate_id,'provenance',e.provenance) FROM memory_graph_relations e JOIN ve ON ve.id=e.evidence_id WHERE ($5::uuid IS NULL OR e.id>$5) AND (e.source_entity_id=ANY($6) OR e.target_entity_id=ANY($6)) AND e.valid_from<=now() AND (e.valid_until IS NULL OR e.valid_until>now()) AND ($7::text IS NULL OR e.relation_kind=$7) AND EXISTS(SELECT 1 FROM memory_graph_memberships m JOIN ve v ON v.id=m.evidence_id WHERE m.entity_id=e.source_entity_id) AND EXISTS(SELECT 1 FROM memory_graph_memberships m JOIN ve v ON v.id=m.evidence_id WHERE m.entity_id=e.target_entity_id) AND ($9::text IS NULL OR EXISTS(SELECT 1 FROM memory_graph_entities g WHERE g.id IN (e.source_entity_id,e.target_entity_id) AND g.kind=$9)) AND ($10::text IS NULL OR EXISTS(SELECT 1 FROM memory_graph_memberships m JOIN ve v ON v.id=m.evidence_id CROSS JOIN LATERAL jsonb_array_elements_text(m.names) n WHERE m.entity_id IN(e.source_entity_id,e.target_entity_id) AND strpos(lower(n),lower($10))>0)) ORDER BY e.id LIMIT $8");
                let values: Vec<Value> = sqlx::query_scalar(&query)
                    .bind(s.binding_id)
                    .bind(&s.sensitivities)
                    .bind(q.workspace_id)
                    .bind(q.observation_id)
                    .bind(position.after)
                    .bind(&position.frontier)
                    .bind(&q.relation_kind)
                    .bind((cap - edges.len() + 1) as i64)
                    .bind(&q.kind)
                    .bind(&q.search)
                    .fetch_all(&mut *a.tx)
                    .await?;
                let exhausted = values.len() <= cap - edges.len();
                for v in values.into_iter().take(cap - edges.len()) {
                    let left: Uuid = v["source_entity_id"]
                        .as_str()
                        .ok_or(Error::Invalid)?
                        .parse()
                        .map_err(|_| Error::Invalid)?;
                    let right: Uuid = v["target_entity_id"]
                        .as_str()
                        .ok_or(Error::Invalid)?
                        .parse()
                        .map_err(|_| Error::Invalid)?;
                    let extra = [left, right]
                        .iter()
                        .filter(|id| !page_ids.contains(id))
                        .count();
                    let new_nodes = [left, right]
                        .iter()
                        .filter(|id| !position.visited.contains(id))
                        .count();
                    if page_ids.len() + extra > node_cap || position.visited.len() + new_nodes > 100
                    {
                        more = true;
                        limited = position.visited.len() + new_nodes > 100;
                        break;
                    }
                    position.after = v["id"].as_str().and_then(|id| id.parse().ok());
                    for id in [left, right] {
                        page_ids.insert(id);
                        if !position.visited.contains(&id) {
                            position.visited.push(id);
                            if position.depth + 1 < q.max_depth.unwrap_or(1) {
                                position.next.push(id);
                            }
                        }
                    }
                    if !edges.iter().any(|e| e["id"] == v["id"]) {
                        edges.push(v);
                    }
                }
                if more || !exhausted {
                    more = true;
                    break;
                }
                position.depth += 1;
                position.frontier = std::mem::take(&mut position.next);
                position.after = None;
                if edges.len() >= cap {
                    more =
                        !position.frontier.is_empty() && position.depth < q.max_depth.unwrap_or(1);
                    break;
                }
            }
            let mut values = vec![];
            for id in page_ids {
                if id != root {
                    values.push(
                        self.visible_entity(&mut a, id, q.workspace_id, q.observation_id)
                            .await?,
                    );
                }
            }
            entities = values;
        }
        let cursor = if more && !limited {
            Some(Self::encode(&a, &q, route, position)?)
        } else {
            None
        };
        let page = json!({"has_more":more && !limited,"next_cursor":cursor});
        let mut result = json!({"schema":SCHEMA,"entities":entities,"edges":edges,"page":page,"snapshot_revision":a.snapshot,"partial":more,"stale":false,"limited":limited});
        if let Some(v) = focus {
            result["focus"] = v;
        }
        if let Some(clusters) = clusters {
            result["clusters"] = json!(clusters);
        }
        if route == "rejected-for" {
            if q.cursor.is_some() {
                result["partial"] = json!(true);
            }
            // Only stored directed depends_on paths support rejection explanation.
            let root = q.entity_id.or(q.focus_entity_id).ok_or(Error::Invalid)?;
            let rejection: Vec<_> = edges
                .iter()
                .filter(|e| {
                    e["relation_kind"] == "rejected_for" && e["source_entity_id"] == json!(root)
                })
                .collect();
            let mut distances = BTreeMap::from([(root, 0u8)]);
            let mut paths = BTreeMap::from([(root, vec![root])]);
            for _ in 0..q.max_depth.unwrap_or(1) {
                for e in edges.iter().filter(|e| e["relation_kind"] == "depends_on") {
                    let left: Uuid = e["source_entity_id"]
                        .as_str()
                        .unwrap()
                        .parse()
                        .map_err(|_| Error::Invalid)?;
                    let right: Uuid = e["target_entity_id"]
                        .as_str()
                        .unwrap()
                        .parse()
                        .map_err(|_| Error::Invalid)?;
                    if let Some(depth) = distances.get(&right).copied() {
                        if depth < q.max_depth.unwrap_or(1)
                            && distances.get(&left).is_none_or(|old| *old > depth + 1)
                        {
                            distances.insert(left, depth + 1);
                            let mut p = vec![left];
                            p.extend(paths[&right].iter());
                            paths.insert(left, p);
                        }
                    }
                }
            }
            let mut dependents = vec![];
            for (id, depth) in distances {
                if id != root {
                    for e in &rejection {
                        if dependents.len() < limit {
                            dependents.push(json!({"dependent_entity_id":id,"depth":depth,"dependency_entity_path":paths[&id],"rejection_edge_id":e["id"],"rejection_memory_item_id":e["evidence_memory_item_id"]}));
                        } else {
                            result["partial"] = json!(true);
                        }
                    }
                }
            }
            result["dependents"] = json!(dependents);
        }
        a.commit().await?;
        Ok(result)
    }
}
