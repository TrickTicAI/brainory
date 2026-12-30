use super::*;
impl Context {
    /// Receipt acknowledges exact pack injection, never a learned usefulness label.
    pub async fn deliver(&self, s: &Scope, f: &Fence, q: DeliveryRequest) -> Result<Value> {
        self.deliver_output(s, f, q, None).await
    }
    pub(super) async fn deliver_output(
        &self,
        s: &Scope,
        f: &Fence,
        q: DeliveryRequest,
        emitted: Option<Vec<crate::memory::retrieval::events::Appearance>>,
    ) -> Result<Value> {
        if q.sequence < 0
            || !["managed_launch", "prompt", "proactive"].contains(&q.surface.as_str())
        {
            return Err(Error::Invalid);
        }
        let mut a = self.gate(s, f).await?;
        let (id, copy) = sources::load_pack(&mut a, &q.pack_id, false).await?;
        let copy = copy.ok_or(Error::NotFound)?;
        if copy.request.source_id != Some(q.source_id)
            || copy.request.observation_id != Some(q.observation_id)
        {
            return Err(Error::Denied);
        }
        sources::workspace(&mut a, q.source_id, q.observation_id).await?;
        if let Some(items) = emitted {
            if !copy.request.automatic || q.surface != "prompt" {
                return Err(Error::Denied);
            }
            let retrieval: Uuid = sqlx::query_scalar(
                "SELECT retrieval_id FROM memory_context_packs WHERE id=$1 AND binding_id=$2 AND actor_id=$3")
                .bind(id).bind(s.binding_id).bind(s.actor_id)
                .fetch_one(&mut *a.tx).await?;
            crate::memory::retrieval::events::confirm(&mut a, retrieval, items, None).await?;
        }
        let receipt:Uuid=sqlx::query_scalar("INSERT INTO memory_context_deliveries(id,pack_id,source_id,observation_id,surface,sequence) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(pack_id,source_id,surface,sequence) DO UPDATE SET id=memory_context_deliveries.id RETURNING id")
            .bind(Uuid::new_v4()).bind(id).bind(q.source_id).bind(q.observation_id).bind(&q.surface).bind(q.sequence).fetch_one(&mut *a.tx).await?;
        a.commit().await?;
        Ok(
            json!({"receipt_id":receipt,"pack_id":q.pack_id,"source_id":q.source_id,"observation_id":q.observation_id,"sequence":q.sequence,"surface":q.surface,"injected":true,"learning_feedback":false}),
        )
    }
    pub async fn evidence(&self, s: &Scope, f: &Fence, mut q: ReadyEvidence) -> Result<Value> {
        if q.events.len() > 512 {
            return Err(Error::Invalid);
        }
        q.events.sort_by_key(|e| e.sequence);
        if q.events.windows(2).any(|w| w[0].sequence == w[1].sequence)
            || q.events.iter().any(|e| {
                e.sequence < 0
                    || !["read", "explore", "mutation"].contains(&e.kind.as_str())
                    || e.tool_name.is_empty()
                    || e.tool_name.len() > 120
                    || e.target.as_ref().is_some_and(|p| p.len() > 4096)
            })
            || crate::memory::domain::raw_secret_signal(&serde_json::to_string(&q)?).is_some()
        {
            return Err(Error::Invalid);
        }
        let mut a = self.gate(s, f).await?;
        let (id, copy) = sources::load_pack(&mut a, &q.pack_id, false).await?;
        copy.ok_or(Error::NotFound)?;
        let row=sqlx::query("SELECT * FROM memory_context_deliveries WHERE id=$1 AND pack_id=$2 AND source_id=$3 AND observation_id=$4 FOR SHARE").bind(q.delivery_id).bind(id).bind(q.source_id).bind(q.observation_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        sources::workspace(&mut a, q.source_id, q.observation_id).await?;
        let sequence: i64 = row.try_get("sequence")?;
        let first = q
            .events
            .iter()
            .find(|e| e.kind == "mutation")
            .map(|e| e.sequence);
        let ready =
            q.transcript_complete_through_first_edit && first.is_some_and(|first| sequence < first);
        if let Some(h) = q.handoff_id {
            let owned:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_capture_handoffs WHERE id=$1 AND source_id=$2 AND payload IS NOT NULL)").bind(h).bind(q.source_id).fetch_one(&mut *a.tx).await?;
            if !owned {
                return Err(Error::NotFound);
            }
        }
        let value = json!({"metric_version":"task-ready/v1","evidence":q,"delivery_sequence":sequence,"first_mutation_sequence":first,"eligible":ready,"reason":if ready{"delivery_before_first_mutation"}else{"incomplete_or_unordered_evidence"},"learning_feedback":false});
        let previous: Option<Option<Value>> =
            sqlx::query_scalar("SELECT payload FROM memory_context_ready WHERE delivery_id=$1")
                .bind(q.delivery_id)
                .fetch_optional(&mut *a.tx)
                .await?;
        if previous
            .as_ref()
            .is_some_and(|v| v.as_ref() != Some(&value))
        {
            return Err(Error::Conflict);
        }
        if previous.is_none() {
            sqlx::query(
                "INSERT INTO memory_context_ready(delivery_id,handoff_id,payload) VALUES($1,$2,$3)",
            )
            .bind(q.delivery_id)
            .bind(q.handoff_id)
            .bind(&value)
            .execute(&mut *a.tx)
            .await?;
        }
        a.commit().await?;
        Ok(value)
    }
    pub async fn inspect(&self, s: &Scope, f: &Fence, pack: &str) -> Result<Value> {
        let mut a = self.store.access(s, f, "memory.inspect", false).await?;
        if f.mode == Mode::Off {
            return Err(Error::Denied);
        }
        let (id, copy) = sources::load_pack(&mut a, pack, true).await?;
        let value = if let Some(copy) = copy {
            let deliveries:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('receipt_id',d.id,'surface',d.surface,'sequence',d.sequence,'created_at',d.created_at,'task_ready',e.payload) FROM memory_context_deliveries d LEFT JOIN memory_context_ready e ON e.delivery_id=d.id WHERE d.pack_id=$1 ORDER BY d.created_at,d.id LIMIT 50").bind(id).fetch_all(&mut *a.tx).await?;
            json!({"pack":copy.pack,"legacy_references":copy.legacy_references,"deliveries":deliveries,"evidence_state":"available"})
        } else {
            json!({"pack":null,"deliveries":[],"legacy_references":[],"evidence_state":"unavailable","message":"Historical evidence is unavailable under the current policy or source state."})
        };
        a.commit().await?;
        Ok(value)
    }
}
