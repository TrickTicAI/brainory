use super::*;
impl Graph {
    async fn editable(&self, a: &mut Access, id: Uuid, q: &Query) -> Result<Value> {
        q.validate()?;
        if a.scope.actor_kind != memory_protocol::memory::ActorKind::Owner {
            return Err(Error::Denied);
        }
        sqlx::query("SET LOCAL statement_timeout='2000ms'")
            .execute(&mut *a.tx)
            .await?;
        let entity = self
            .visible_entity(a, id, q.workspace_id, q.observation_id)
            .await?;
        if entity["merged_into"].is_string()
            || entity["allowed_actions"]
                .as_array()
                .is_none_or(|a| a.is_empty())
        {
            return Err(Error::Denied);
        }
        Ok(entity)
    }
    #[allow(clippy::too_many_arguments)]
    pub async fn rename(
        &self,
        s: &Scope,
        f: &Fence,
        id: Uuid,
        q: Query,
        key: &str,
        revision: i64,
        name: &str,
    ) -> Result<Value> {
        let name = text(name)?;
        let normalized = super::key(&name)?;
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        self.editable(&mut a, id, &q).await?;
        let digest = a.request_mac(
            &json!({"graph.rename":id,"revision":revision,"name":name,"selection":q}),
        )?;
        if let Some(v) = a.replay(key, &digest).await? {
            a.commit().await?;
            return Ok(v);
        }
        let changed=sqlx::query("UPDATE memory_graph_entities SET canonical_name=$1,normalized_name=$2,revision=revision+1,updated_at=now() WHERE id=$3 AND binding_id=$4 AND revision=$5 AND merged_into IS NULL")
            .bind(&name).bind(normalized).bind(id).bind(s.binding_id).bind(revision).execute(&mut *a.tx).await?;
        if changed.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        // Rename is an explicit owner alias on each affected authorized membership.
        sqlx::query("UPDATE memory_graph_memberships SET names=names||jsonb_build_array($1::text) WHERE entity_id=$2 AND NOT names ? $1").bind(&name).bind(id).execute(&mut *a.tx).await?;
        a.advance().await?;
        let v = a
            .save_receipt(key, &digest, vec![], json!({"id":id,"revision":revision+1}))
            .await?;
        a.commit().await?;
        Ok(v)
    }
    pub async fn merge_preview(
        &self,
        s: &Scope,
        f: &Fence,
        id: Uuid,
        target: Uuid,
        q: Query,
    ) -> Result<Value> {
        if id == target {
            return Err(Error::Invalid);
        }
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        let source = self.editable(&mut a, id, &q).await?;
        let survivor = self.editable(&mut a, target, &q).await?;
        let same:bool=sqlx::query_scalar("SELECT a.applicability_key=b.applicability_key AND a.kind=b.kind FROM memory_graph_entities a,memory_graph_entities b WHERE a.id=$1 AND b.id=$2").bind(id).bind(target).fetch_one(&mut *a.tx).await?;
        if !same {
            return Err(Error::Conflict);
        }
        let (links,edges):(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM memory_graph_memberships WHERE entity_id=$1),(SELECT count(*) FROM memory_graph_relations WHERE source_entity_id=$1 OR target_entity_id=$1)").bind(id).fetch_one(&mut *a.tx).await?;
        let preview = Uuid::new_v4();
        let expires = OffsetDateTime::now_utc() + time::Duration::minutes(5);
        let digest=a.request_mac(&json!({"preview":preview,"source":id,"target":target,"source_revision":source["revision"],"target_revision":survivor["revision"],"snapshot":a.snapshot,"scope":s,"fence":f,"selection":q}))?;
        sqlx::query("DELETE FROM memory_graph_previews WHERE binding_id=$1 AND expires_at<now()")
            .bind(s.binding_id)
            .execute(&mut *a.tx)
            .await?;
        sqlx::query("INSERT INTO memory_graph_previews(id,binding_id,actor_id,snapshot,source_id,target_id,source_revision,target_revision,digest,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
            .bind(preview).bind(s.binding_id).bind(s.actor_id).bind(a.snapshot).bind(id).bind(target).bind(source["revision"].as_i64().ok_or(Error::Invalid)?).bind(survivor["revision"].as_i64().ok_or(Error::Invalid)?).bind(&digest).bind(expires).execute(&mut *a.tx).await?;
        a.commit().await?;
        Ok(
            json!({"id":preview,"digest":digest,"source_revision":source["revision"],"target_entity_id":target,"expires_at":crate::memory::store::items::formatted(expires),"impact":format!("Move {links} evidence links and {edges} relationships to the survivor. Keep source provenance and aliases; coalesce identical links and remove self-links." )}),
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub async fn merge(
        &self,
        s: &Scope,
        f: &Fence,
        id: Uuid,
        target: Uuid,
        q: Query,
        key: &str,
        revision: i64,
        preview: Uuid,
        digest: &str,
    ) -> Result<Value> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        // A consumed preview may replay only while both identities remain visible.
        self.visible_entity(&mut a, target, q.workspace_id, q.observation_id)
            .await?;
        let mac=a.request_mac(&json!({"graph.merge":id,"target":target,"preview":preview,"digest":digest,"revision":revision,"selection":q}))?;
        if let Some(v) = a.replay(key, &mac).await? {
            a.commit().await?;
            return Ok(v);
        }
        let source = self.editable(&mut a, id, &q).await?;
        let survivor = self.editable(&mut a, target, &q).await?;
        let row:Option<(i64,i64,i64,String)>=sqlx::query_as("SELECT snapshot,source_revision,target_revision,digest FROM memory_graph_previews WHERE id=$1 AND binding_id=$2 AND actor_id=$3 AND source_id=$4 AND target_id=$5 AND expires_at>clock_timestamp() FOR UPDATE")
            .bind(preview).bind(s.binding_id).bind(s.actor_id).bind(id).bind(target).fetch_optional(&mut *a.tx).await?;
        let Some((snapshot, srev, trev, saved)) = row else {
            return Err(Error::Conflict);
        };
        let expected=a.request_mac(&json!({"preview":preview,"source":id,"target":target,"source_revision":source["revision"],"target_revision":survivor["revision"],"snapshot":a.snapshot,"scope":s,"fence":f,"selection":q}))?;
        if snapshot != a.snapshot
            || srev != revision
            || source["revision"] != revision
            || survivor["revision"] != trev
            || saved != digest
            || saved != expected
        {
            return Err(Error::Conflict);
        }
        sqlx::query("INSERT INTO memory_graph_memberships(entity_id,evidence_id,names) SELECT $2,evidence_id,names FROM memory_graph_memberships WHERE entity_id=$1 ON CONFLICT(entity_id,evidence_id) DO UPDATE SET names=(SELECT jsonb_agg(DISTINCT n) FROM jsonb_array_elements(memory_graph_memberships.names||excluded.names) n)").bind(id).bind(target).execute(&mut *a.tx).await?;
        sqlx::query("DELETE FROM memory_graph_memberships WHERE entity_id=$1")
            .bind(id)
            .execute(&mut *a.tx)
            .await?;
        sqlx::query("INSERT INTO memory_graph_relation_history(id,edge_id,evidence_id,payload,reason) SELECT gen_random_uuid(),id,evidence_id,to_jsonb(r),'entity_merge' FROM memory_graph_relations r WHERE source_entity_id=$1 OR target_entity_id=$1").bind(id).execute(&mut *a.tx).await?;
        sqlx::query("WITH moved AS (DELETE FROM memory_graph_relations WHERE source_entity_id=$1 OR target_entity_id=$1 RETURNING *) INSERT INTO memory_graph_relations(id,source_entity_id,target_entity_id,evidence_id,relation_kind,confidence,valid_from,valid_until,provenance) SELECT id,CASE WHEN source_entity_id=$1 THEN $2 ELSE source_entity_id END,CASE WHEN target_entity_id=$1 THEN $2 ELSE target_entity_id END,evidence_id,relation_kind,confidence,valid_from,valid_until,provenance||jsonb_build_object('merged_from',$1::uuid,'original_edge_id',id) FROM moved WHERE (CASE WHEN source_entity_id=$1 THEN $2 ELSE source_entity_id END)<>(CASE WHEN target_entity_id=$1 THEN $2 ELSE target_entity_id END) ON CONFLICT(source_entity_id,target_entity_id,evidence_id,relation_kind) DO UPDATE SET provenance=memory_graph_relations.provenance||jsonb_build_object('merged_provenance',excluded.provenance)")
            .bind(id).bind(target).execute(&mut *a.tx).await?;
        sqlx::query(
            "DELETE FROM memory_graph_relations WHERE source_entity_id=$1 OR target_entity_id=$1",
        )
        .bind(id)
        .execute(&mut *a.tx)
        .await?;
        sqlx::query("UPDATE memory_graph_entities SET merged_into=$2,canonical_name='',normalized_name=id::text,revision=revision+1,updated_at=now() WHERE id=$1").bind(id).bind(target).execute(&mut *a.tx).await?;
        sqlx::query(
            "UPDATE memory_graph_entities SET revision=revision+1,updated_at=now() WHERE id=$1",
        )
        .bind(target)
        .execute(&mut *a.tx)
        .await?;
        sqlx::query("DELETE FROM memory_graph_previews WHERE id=$1")
            .bind(preview)
            .execute(&mut *a.tx)
            .await?;
        a.advance().await?;
        let result = a
            .save_receipt(
                key,
                &mac,
                vec![],
                json!({"id":target,"merged_from":id,"revision":trev+1}),
            )
            .await?;
        a.commit().await?;
        Ok(result)
    }
}
