use super::*;
impl Feedback {
    pub async fn tool(&self, s: &Scope, f: &Fence, key: &str, args: &Value) -> Result<Value> {
        let id = args["memory_item_id"].as_str().ok_or(Error::Invalid)?;
        let signal = match args["verdict"].as_str() {
            Some("positive" | "useful" | "helpful") => "positive",
            Some("negative" | "not_useful" | "unhelpful") => "negative",
            Some("mixed") => "mixed",
            _ => return Err(Error::Invalid),
        };
        let score = args["score"].as_f64().unwrap_or(match signal {
            "positive" => 1.0,
            "negative" => -1.0,
            _ => 0.0,
        });
        let mut a = self.store.access(s, f, "memory.mark_useful", false).await?;
        a.learning()?;
        let row = a.stored(id).await?;
        let revision = row.revision;
        let recall = args["recall_id"]
            .as_str()
            .map(str::parse::<Uuid>)
            .transpose()
            .map_err(|_| Error::Invalid)?;
        let actors = super::receipt_actors(&mut a).await?;
        let receipt:Option<Uuid>=sqlx::query_scalar("SELECT id FROM memory_retrieval_receipts WHERE binding_id=$1 AND actor_id=ANY($2) AND purpose='recall' AND learning_allowed AND NOT invalidated AND NOT withheld AND memory_output_items(memory_retrieval_receipts) @> $3 AND ($4::uuid IS NULL OR id=$4) ORDER BY created_at DESC,id DESC LIMIT 1")
   .bind(s.binding_id).bind(&actors).bind(json!([{"id":id,"revision":revision}])).bind(recall).fetch_optional(&mut *a.tx).await?;
        let receipt = match receipt {
            Some(receipt) => receipt,
            None => {
                // A real delivery blocked by learning policy is a denial, not
                // proof that this caller never saw the memory.
                let shown: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_retrieval_receipts WHERE binding_id=$1 AND actor_id=ANY($2) AND selection @> $3 AND ($4::uuid IS NULL OR id=$4))")
                    .bind(s.binding_id).bind(&actors).bind(json!([{"id":id,"revision":revision}])).bind(recall)
                    .fetch_one(&mut *a.tx).await?;
                return Err(if shown {
                    Error::Denied
                } else {
                    Error::NotFound
                });
            }
        };
        a.commit().await?;
        let result = self
            .explicit(
                s,
                f,
                key,
                Label {
                    receipt_id: receipt,
                    item_id: id.into(),
                    expected_revision: revision,
                    signal: signal.into(),
                    score,
                },
            )
            .await?;
        Ok(
            json!({"mark_useful":{"interface":"metrix.memory.mcp.v1","memory_item_id":id,"recall_id":receipt,"source":"explicit.v1","helpful_signal":signal,"helpfulness_score":score,"updated_injections":1,"affected_items":1,"receipt_id":result["receipt_id"]}}),
        )
    }
}
