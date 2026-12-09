use super::*;
impl Graph {
    pub(super) async fn clusters(
        &self,
        a: &mut Access,
        q: &Query,
        after: Option<&str>,
    ) -> Result<Vec<Value>> {
        // Group counts cover authorized evidence, while only ranked top members
        // leave the database. Never infer counts from a truncated entity page.
        let query = format!("{}, visible AS MATERIALIZED ({} AND g.merged_into IS NULL AND ($9::text IS NULL OR g.kind=$9) AND ($10::text IS NULL OR EXISTS(SELECT 1 FROM memory_graph_memberships m JOIN ve ON ve.id=m.evidence_id CROSS JOIN LATERAL jsonb_array_elements_text(m.names) n WHERE m.entity_id=g.id AND strpos(lower(n),lower($10))>0))), ranked AS (SELECT payload,row_number() OVER(PARTITION BY payload->>'kind' ORDER BY (payload->>'item_count')::bigint DESC,payload->>'updated_at' DESC,payload->>'id' DESC) AS rank FROM visible AS v(payload)) SELECT jsonb_build_object('kind',payload->>'kind','scope_type',$5::text,'scope_id',$6::text,'entity_count',count(*),'count_scope','authorized_scope','top_members',jsonb_agg(payload ORDER BY rank) FILTER(WHERE rank<=$12)) FROM ranked WHERE ($8::text IS NULL OR payload->>'kind'>$8) GROUP BY payload->>'kind' ORDER BY payload->>'kind' LIMIT $11",read::VISIBLE,read::ENTITY);
        Ok(sqlx::query_scalar(&query)
            .bind(a.scope.binding_id)
            .bind(&a.scope.sensitivities)
            .bind(q.workspace_id)
            .bind(q.observation_id)
            .bind(&a.scope.scope_type)
            .bind(&a.scope.upstream_project_id)
            .bind(
                !a.scope.read_only
                    && a.scope
                        .capabilities
                        .iter()
                        .any(|c| c == "memory.manage_content"),
            )
            .bind(after)
            .bind(&q.kind)
            .bind(&q.search)
            .bind((q.limit.unwrap_or(50) + 1) as i64)
            .bind(q.top_member_limit.unwrap_or(6) as i64)
            .fetch_all(&mut *a.tx)
            .await?)
    }
}
