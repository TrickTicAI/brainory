//! Optional content-free composition evidence; never authorizes a recall.
use super::*;
use memory_protocol::Uuid;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventRequest {
    action: String,
    outputs: Option<Vec<Output>>,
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
        // Both kinds of lookup can overlap their two legs (EX-299 added the
        // automatic one). The reply names the kind the client asked for.
        let parallel = match r.action.as_str() {
            "begin_parallel_asked" => Some(("parallel_asked", false)),
            "begin_parallel_automatic" => Some(("parallel_automatic", true)),
            _ => None,
        };
        if r.action == "begin" || parallel.is_some() {
            if r.outputs.is_some() {
                return Err(Error::Invalid);
            }
            let count = r.expected_legs.ok_or(Error::Invalid)?;
            if !(1..=2).contains(&count) || (count == 2 && scope.scope_type != "project") {
                return Err(Error::Invalid);
            }
            if parallel.is_some_and(|(_, automatic)| {
                count != 2
                    || r.automatic != Some(automatic)
                    || (!automatic && r.standing_only == Some(true))
            }) {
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
            let mut response = json!({"contract":"memory.recall-event/v1","event_id":id,"ticket":ticket,"item_output":true,"rule_output":true});
            if let Some((granted, automatic)) = parallel {
                // Authenticate the origin in the same transaction as the
                // ticket. Both recalls still verify their own grants and the
                // recorded session and fence when attaching their real receipts.
                let q = Recall {
                    session_id: r.session_id,
                    standing_only: r.standing_only.unwrap_or(false),
                    composition: Some(memory_protocol::memory::retrieval::Composition {
                        event_id: id,
                        ticket,
                    }),
                    ..Default::default()
                };
                Self::attach_event(&mut a, &q, automatic).await?;
                response[granted] = json!(true);
            }
            a.commit().await?;
            return Ok(response);
        }
        if r.action != "acknowledge_output" {
            return Err(Error::Invalid);
        }
        let ticket = r.ticket.ok_or(Error::Invalid)?;
        // Serialize final claims across callbacks, including the empty subset.
        let (automatic, legs, acknowledged): (bool,i32,bool) = sqlx::query_as(
            "SELECT automatic,expected_legs,acknowledged_at IS NOT NULL FROM memory_recall_events WHERE id=$1 AND ticket_hash=$2 AND account_id=$3 AND binding_id=$4 AND actor_id=$5 FOR UPDATE")
            .bind(r.event_id).bind(hash(ticket)).bind(scope.tenant_id).bind(scope.binding_id).bind(scope.actor_id)
            .fetch_optional(&mut *a.tx).await?.ok_or(Error::Denied)?;
        let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_recall_events e WHERE e.id=$1 AND e.ticket_hash=$2 AND e.account_id=$3 AND e.binding_id=$4 AND e.actor_id=$5 AND memory_recall_event_safe(e.id) AND (SELECT count(*) FROM memory_recall_event_legs l WHERE l.event_id=e.id)=e.expected_legs AND NOT EXISTS(SELECT 1 FROM memory_recall_event_legs l WHERE l.event_id=e.id AND (NOT EXISTS(SELECT 1 FROM memory_retrieval_receipts r WHERE r.composition_id=e.id AND r.binding_id=l.binding_id) OR EXISTS(SELECT 1 FROM memory_recall_observations o WHERE o.composition_id=e.id AND o.binding_id=l.binding_id AND (o.outcome IS NULL OR o.outcome='failed')))))")
            .bind(r.event_id).bind(hash(ticket)).bind(scope.tenant_id).bind(scope.binding_id).bind(scope.actor_id)
            .fetch_one(&mut *a.tx).await?;
        if !valid {
            return Err(Error::Denied);
        }
        if let Some(outputs) = r.outputs {
            if !automatic || outputs.len() != legs as usize {
                return Err(Error::Invalid);
            }
            let mut bindings = std::collections::HashSet::new();
            for output in outputs {
                let binding: Uuid = sqlx::query_scalar(
                    "SELECT r.binding_id FROM memory_retrieval_receipts r
                     JOIN memory_recall_event_legs l ON l.event_id=r.composition_id AND l.binding_id=r.binding_id
                       AND l.actor_id=r.actor_id AND l.session_id IS NOT DISTINCT FROM r.session_id
                     JOIN memory_facade_bindings b ON b.id=l.binding_id
                     WHERE r.id=$1 AND r.composition_id=$2 AND r.hook AND b.scope_type=$3
                       AND (r.confirmed_at IS NOT NULL)=$4")
                    .bind(output.receipt_id).bind(r.event_id).bind(&output.leg).bind(acknowledged)
                    .fetch_optional(&mut *a.tx).await?.ok_or(Error::Denied)?;
                if !bindings.insert(binding) {
                    return Err(Error::Invalid);
                }
                confirm(
                    &mut a,
                    output.receipt_id,
                    output.emitted,
                    output.before_presentation,
                )
                .await?;
            }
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
        let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_recall_events e JOIN memory_facade_bindings b ON b.id=$4 WHERE e.id=$1 AND e.ticket_hash=$2 AND e.account_id=$3 AND b.account_id=e.account_id AND e.automatic=$5 AND e.acknowledged_at IS NULL AND e.standing_only=$7 AND e.created_at>clock_timestamp()-interval '10 minutes' AND (e.binding_id=b.id AND e.actor_id=$6 OR e.expected_legs=2 AND b.scope_type='global_user'))")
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    receipt_id: Uuid,
    // Echo the already attached leg. This field cannot select a scope.
    leg: String,
    emitted: Vec<Appearance>,
    before_presentation: Option<Vec<Appearance>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::memory) struct Appearance {
    id: String,
    revision: i64,
    section: String,
}

/// The caller authenticates the exact event leg or stored automatic pack.
/// Resolve full IDs here, never a display handle or a client-supplied rank.
pub(in crate::memory) async fn confirm(
    a: &mut Access,
    receipt: Uuid,
    emitted: Vec<Appearance>,
    before_presentation: Option<Vec<Appearance>>,
) -> Result<()> {
    let (selection, previous): (Value, Option<Vec<i32>>) = sqlx::query_as(
        "SELECT selection,emitted_positions FROM memory_retrieval_receipts
         WHERE id=$1 AND hook AND purpose='recall' AND NOT withheld AND NOT invalidated
           AND selection IS NOT NULL FOR UPDATE",
    )
    .bind(receipt)
    .fetch_optional(&mut *a.tx)
    .await?
    .ok_or(Error::Denied)?;
    let selected = selection.as_array().ok_or(Error::Invalid)?;
    let positions = resolve_positions(selected, emitted, false)?;
    // Older clients supply only the final subset. Never infer a budget cut
    // from a missing acknowledgement or give a pre-layout row delivery credit.
    let fitted = before_presentation
        .map(|rows| resolve_positions(selected, rows, true))
        .transpose()?;
    let mut drops = Vec::new();
    for (index, item) in selected.iter().enumerate() {
        if !matches!(item["section"].as_str(), Some("theme" | "rulebook")) {
            continue;
        }
        let position = i32::try_from(index + 1).map_err(|_| Error::Invalid)?;
        let before = fitted.as_ref().map(|ids| ids.contains(&position));
        if positions.contains(&position) {
            if before == Some(false) {
                return Err(Error::Invalid);
            }
            continue;
        }
        let reason = match before {
            Some(true) => "presentation",
            Some(false) => "briefing_budget",
            None => "client_layout",
        };
        drops.push(json!({"position":position,"reason":reason}));
    }
    if let Some(old) = previous {
        return if old == positions {
            Ok(())
        } else {
            Err(Error::Conflict)
        };
    }
    sqlx::query("UPDATE memory_retrieval_receipts SET emitted_positions=$2,confirmed_at=statement_timestamp(),
        delivery_accounting=CASE WHEN $3::jsonb='[]' THEN delivery_accounting ELSE
        coalesce(delivery_accounting,'{}') || jsonb_build_object('rule_drops',$3::jsonb) END WHERE id=$1")
        .bind(receipt).bind(positions).bind(json!(drops)).execute(&mut *a.tx).await?;
    Ok(())
}

fn resolve_positions(
    selected: &[Value],
    rows: Vec<Appearance>,
    rules_only: bool,
) -> Result<Vec<i32>> {
    if rows.len() > selected.len() {
        return Err(Error::Invalid);
    }
    let mut positions = Vec::with_capacity(rows.len());
    for row in rows {
        if rules_only && !matches!(row.section.as_str(), "theme" | "rulebook") {
            return Err(Error::Invalid);
        }
        let index = selected
            .iter()
            .position(|item| {
                item["id"] == row.id
                    && item["revision"] == row.revision
                    && item["section"].as_str().unwrap_or("task") == row.section
            })
            .ok_or(Error::Denied)?;
        positions.push(i32::try_from(index + 1).map_err(|_| Error::Invalid)?);
    }
    positions.sort_unstable();
    if positions.windows(2).any(|w| w[0] == w[1]) {
        return Err(Error::Invalid);
    }
    Ok(positions)
}
