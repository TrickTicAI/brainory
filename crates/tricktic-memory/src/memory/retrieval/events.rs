//! Optional content-free composition evidence; never authorizes a recall.
use super::*;
use memory_protocol::Uuid;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventRequest {
    action: String,
    event_id: Uuid,
    ticket: Option<Uuid>,
    automatic: Option<bool>,
    diagnostic: Option<bool>,
    standing_only: Option<bool>,
    session_id: Option<Uuid>,
    expected_legs: Option<i32>,
}
fn hash(ticket: Uuid) -> String {
    hex::encode(Sha256::digest(ticket.as_bytes()))
}
impl Retrieval {
    pub(crate) async fn event(&self, scope: &Scope, fence: &Fence, body: Value) -> Result<Value> {
        let r: EventRequest = serde_json::from_value(body)?;
        let mut a = self.gate(scope, fence).await?;
        let parallel = r.action == "begin_parallel_asked";
        if r.action == "begin" || parallel {
            let count = r.expected_legs.ok_or(Error::Invalid)?;
            if !(1..=2).contains(&count) || (count == 2 && scope.scope_type != "project") {
                return Err(Error::Invalid);
            }
            if parallel
                && (count != 2 || r.automatic != Some(false) || r.standing_only == Some(true))
            {
                return Err(Error::Invalid);
            }
            let id = Uuid::new_v4();
            let ticket = Uuid::new_v4();
            // A duplicate must not rotate a ticket already used by another callback.
            let inserted = sqlx::query("INSERT INTO memory_recall_events(id,ticket_hash,account_id,binding_id,actor_id,client_event_id,automatic,diagnostic,expected_legs,standing_only) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT(binding_id,actor_id,client_event_id) DO NOTHING")
                .bind(id).bind(hash(ticket)).bind(scope.tenant_id).bind(scope.binding_id).bind(scope.actor_id)
                .bind(r.event_id).bind(r.automatic.ok_or(Error::Invalid)?).bind(r.diagnostic.unwrap_or(false)).bind(count).bind(r.standing_only.unwrap_or(false))
                .execute(&mut *a.tx).await?.rows_affected();
            if inserted != 1 {
                return Err(Error::Conflict);
            }
            let mut response =
                json!({"contract":"memory.recall-event/v1","event_id":id,"ticket":ticket});
            if parallel {
                // Authenticate the origin in the same transaction as the
                // ticket. Both recalls still verify their own grants and the
                // recorded session and fence when attaching their real receipts.
                let q = Recall {
                    session_id: r.session_id,
                    composition: Some(memory_protocol::memory::retrieval::Composition {
                        event_id: id,
                        ticket,
                    }),
                    ..Default::default()
                };
                Self::attach_event(&mut a, &q, false).await?;
                response["parallel_asked"] = json!(true);
            }
            a.commit().await?;
            return Ok(response);
        }
        if r.action != "acknowledge_output" {
            return Err(Error::Invalid);
        }
        let ticket = r.ticket.ok_or(Error::Invalid)?;
        let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_recall_events e WHERE e.id=$1 AND e.ticket_hash=$2 AND e.account_id=$3 AND e.binding_id=$4 AND e.actor_id=$5 AND memory_recall_event_safe(e.id) AND (SELECT count(*) FROM memory_recall_event_legs l WHERE l.event_id=e.id)=e.expected_legs AND NOT EXISTS(SELECT 1 FROM memory_recall_event_legs l WHERE l.event_id=e.id AND (NOT EXISTS(SELECT 1 FROM memory_retrieval_receipts r WHERE r.composition_id=e.id AND r.binding_id=l.binding_id) OR EXISTS(SELECT 1 FROM memory_recall_observations o WHERE o.composition_id=e.id AND o.binding_id=l.binding_id AND (o.outcome IS NULL OR o.outcome='failed')))))")
            .bind(r.event_id).bind(hash(ticket)).bind(scope.tenant_id).bind(scope.binding_id).bind(scope.actor_id)
            .fetch_one(&mut *a.tx).await?;
        if !valid {
            return Err(Error::Denied);
        }
        sqlx::query("UPDATE memory_recall_events SET acknowledged_at=coalesce(acknowledged_at,clock_timestamp()) WHERE id=$1")
            .bind(r.event_id).execute(&mut *a.tx).await?;
        a.commit().await?;
        Ok(json!({"contract":"memory.recall-event/v1","acknowledged":true}))
    }

    pub(super) async fn attach_event(
        a: &mut Access,
        q: &Recall,
        hook: bool,
    ) -> Result<Option<Uuid>> {
        let Some(event) = &q.composition else {
            return Ok(None);
        };
        let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_recall_events e JOIN memory_facade_bindings b ON b.id=$4 WHERE e.id=$1 AND e.ticket_hash=$2 AND e.account_id=$3 AND b.account_id=e.account_id AND e.automatic=$5 AND e.standing_only=$7 AND e.created_at>clock_timestamp()-interval '10 minutes' AND (e.binding_id=b.id AND e.actor_id=$6 OR e.expected_legs=2 AND b.scope_type='global_user'))")
            .bind(event.event_id).bind(hash(event.ticket)).bind(a.scope.tenant_id).bind(a.scope.binding_id)
            .bind(hook).bind(a.scope.actor_id).bind(q.standing_only).fetch_one(&mut *a.tx).await?;
        if !valid {
            return Err(Error::Denied);
        }
        sqlx::query("INSERT INTO memory_recall_event_legs(event_id,binding_id,actor_id,session_id,grant_revision,binding_revision,fence) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING")
            .bind(event.event_id).bind(a.scope.binding_id).bind(a.scope.actor_id).bind(q.session_id)
            .bind(a.scope.grant_revision).bind(a.scope.binding_revision).bind(json!(a.fence))
            .execute(&mut *a.tx).await?;
        let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_recall_event_legs WHERE event_id=$1 AND binding_id=$2 AND actor_id=$3 AND session_id IS NOT DISTINCT FROM $4) AND memory_recall_event_safe($1)")
            .bind(event.event_id).bind(a.scope.binding_id).bind(a.scope.actor_id).bind(q.session_id)
            .fetch_one(&mut *a.tx).await?;
        if !valid {
            return Err(Error::Denied);
        }
        Ok(Some(event.event_id))
    }
}
