//! Query-independent standing contribution, hydrated under the final recall gate.
//! No projection cache or extra provider calls. Only content-free delivery state.
use crate::memory::{
    domain::{self, policy::Selection, Record},
    store::items::{Access, Result, Stored, VISIBLE},
};
use memory_protocol::{
    memory::{
        retrieval::Recall,
        standing::{DurableInstruction, FIELD, VERSION},
    },
    Uuid,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use time::OffsetDateTime;
mod delivery;
pub(in crate::memory) use delivery::line as instruction_line;

pub(in crate::memory) struct Contribution {
    pub metadata: Value,
    pub items: Vec<Value>,
    pub exclude: BTreeSet<String>,
    pub bytes: usize,
}
impl Contribution {
    pub(in crate::memory) fn active(&self) -> bool {
        !matches!(
            self.metadata["state"].as_str(),
            Some("disabled" | "not_task_boundary")
        )
    }
    fn empty(state: &str) -> Self {
        Self {
            metadata: json!({"version":VERSION,"state":state,"entries":[],"omissions":[],"failure":null}),
            items: vec![],
            exclude: BTreeSet::new(),
            bytes: 0,
        }
    }
}

/// Where a binding's standing delivery comes from: its own owner policy, the
/// account-wide default, or nowhere.
pub(in crate::memory) async fn delivery_source(
    a: &mut Access,
    enabled: bool,
    policy: &Option<Value>,
) -> Result<(&'static str, Option<i64>)> {
    if enabled || policy.is_some() {
        return Ok((
            if enabled {
                "project_policy"
            } else {
                "project_policy_off"
            },
            None,
        ));
    }
    let default: Option<(bool, i32)> = sqlx::query_as(
        "SELECT d.enabled,d.max_bytes FROM memory_facade_bindings b JOIN memory_account_standing_defaults d ON d.account_id=b.account_id WHERE b.id=$1"
    ).bind(a.scope.binding_id).fetch_optional(&mut *a.tx).await?;
    Ok(match default {
        Some((true, bytes)) => ("account_default", Some(i64::from(bytes))),
        _ => ("off", None),
    })
}

/// The allowance policy in force when standing delivery is on, else `None`.
async fn effective(
    a: &mut Access,
    enabled: bool,
    policy: Option<Value>,
) -> Result<Option<Option<Value>>> {
    Ok(match delivery_source(a, enabled, &policy).await? {
        ("project_policy", _) => Some(policy),
        ("account_default", Some(bytes)) => {
            Some(Some(json!({"max_bytes":bytes,"max_tokens":bytes})))
        }
        _ => None,
    })
}

pub(in crate::memory) async fn contribute(
    a: &mut Access,
    q: &Recall,
    receipt: Uuid,
    budget: usize,
    limit: usize,
) -> Result<Contribution> {
    contribute_at(a, q, receipt, budget, limit, OffsetDateTime::now_utc()).await
}

// Internal clock injection for deterministic expiry tests; never a wire input.
pub(in crate::memory) async fn contribute_at(
    a: &mut Access,
    q: &Recall,
    receipt: Uuid,
    budget: usize,
    limit: usize,
    at: OffsetDateTime,
) -> Result<Contribution> {
    if !matches!(
        q.query_source.as_deref(),
        Some("task_start" | "task_change" | "session_task_start" | "skip_task_unchanged")
    ) || q.session_id.is_none()
        || q.as_of.is_some()
        || q.valid_at.is_some()
    {
        return Ok(Contribution::empty("not_task_boundary"));
    }
    let (enabled, revision, policy): (bool, i64, Option<Value>) = sqlx::query_as(
        "SELECT standing_brief_enabled,standing_brief_revision,recall_composition_policy FROM memory_item_store_state WHERE binding_id=$1"
    ).bind(a.scope.binding_id).fetch_one(&mut *a.tx).await?;
    // EX-162: a project without its own owner recall policy, and the global
    // scope, follow the account-wide default. An explicit project policy wins
    // in both directions, so a per-project rollback stays off.
    let Some(policy) = effective(a, enabled, policy).await? else {
        return Ok(Contribution::empty("disabled"));
    };
    // The owner's recall policy authorizes the standing allowance. A host-route
    // hook splits a legacy 1,200-character task budget across scopes, so half
    // of one leg could never fit an instruction (EX-151).
    let budget = policy
        .as_ref()
        .and_then(|p| Some(p["max_bytes"].as_u64()?.min(p["max_tokens"].as_u64()?) as usize / 2))
        .map_or(budget, |allowed| budget.max(allowed));
    let Some(entries) = Box::pin(current_entries(a, q, at)).await? else {
        let mut result = Contribution::empty("unavailable");
        result.metadata["failure"] = json!("projection_limit");
        return Ok(result);
    };
    let exclude = entries
        .iter()
        .filter_map(|e| e["id"].as_str().map(str::to_owned))
        .collect();
    delivery::finish(
        a,
        q,
        receipt,
        budget,
        limit,
        revision,
        entries,
        vec![],
        exclude,
    )
    .await
}

/// Certified current instructions, before the per-session delivery digest.
pub(in crate::memory) async fn current_entries(
    a: &mut Access,
    q: &Recall,
    at: OffsetDateTime,
) -> Result<Option<Vec<Value>>> {
    // Indexed and bounded independently of lexical/semantic candidate selection.
    let rows: Vec<Stored> = sqlx::query_as(&format!(
        "{VISIBLE} AND v.is_latest AND v.payload ? 'durable_instruction' ORDER BY v.id LIMIT 65"
    ))
    .bind(a.scope.tenant_id)
    .bind(a.scope.binding_id)
    .bind(&a.scope.sensitivities)
    .fetch_all(&mut *a.tx)
    .await?;
    if rows.len() > 64 {
        return Ok(None);
    }
    let selection = Selection {
        workspace_id: q.workspace_id,
        observation_id: q.observation_id,
        business_context_id: domain::policy::business_context(&a.scope),
        include_historical_workspaces: false,
    };
    let mut entries = vec![];
    for row in rows {
        let r: Record = serde_json::from_value(row.payload.clone())?;
        a.authorize_record(&r)?;
        // Final scope, lifecycle and time checks use now, never historical recall.
        if !domain::policy::recallable(&r, &selection, at)
            || !q.allowed_sensitivities.is_empty()
                && !q.allowed_sensitivities.contains(&r.sensitivity)
        {
            continue;
        }
        let Some(d) = r
            .extensions
            .get(FIELD)
            .and_then(|v| serde_json::from_value::<DurableInstruction>(v.clone()).ok())
            .filter(|d| d.valid())
        else {
            continue;
        };
        if r.trust_tier != "owner"
            || r.source_authority != "owner"
            || r.created_by_actor_type != "user"
            || r.verified_at.is_none()
        {
            continue;
        }
        // Caller-controlled provenance and imported historical labels cannot
        // manufacture owner authority. Only the native owner edit certifies it.
        let certified: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_receipts WHERE binding_id=$1 AND result_id=$2 AND operation='owner_edit')")
            .bind(a.scope.binding_id).bind(&r.id).fetch_one(&mut *a.tx).await?;
        if !certified {
            continue;
        }
        let v = a.hydrate(row).await?;
        if v.sources
            .iter()
            .any(|s| s.metadata["revoked"] == true || s.metadata["deleted"] == true)
        {
            continue;
        }
        let source = v.sources.iter().find(|s| {
            s.source_type == "memory_review"
                && s.source_id == r.id
                && s.source_authority == "owner"
                && s.trust_tier == "owner"
                && s.metadata["revoked"] != true
                && s.metadata["deleted"] != true
                && s.metadata["snapshot"][FIELD] == json!(d)
        });
        let Some(source) = source else {
            continue;
        };
        let incarnations: Vec<_> = v.sources.iter().map(|s| s.incarnation_id).collect();
        let erased: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (source_incarnation=ANY($2) OR lineage_id=ANY($3)))")
            .bind(a.scope.tenant_id).bind(incarnations).bind(&r.lineage_parents).fetch_one(&mut *a.tx).await?;
        // EX-184: a section merging owner rules is withheld once one of its
        // rules is erased, until the owner reviews it again.
        let withheld: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_rule_sections WHERE binding_id=$1 AND item_lineage=$2 AND erased_member)")
            .bind(a.scope.binding_id).bind(r.lineage_id).fetch_one(&mut *a.tx).await?;
        if erased || withheld {
            continue;
        }
        let duplicate =
            crate::memory::retrieval::automatic::duplicate(&r, &q.instruction_fingerprints);
        let mut citations = vec![
            json!({"id":source.id,"source_id":source.source_id,"source_type":source.source_type,
            "source_authority":source.source_authority,"incarnation":source.incarnation_id,"revision":r.revision}),
        ];
        if let Some(capture) = v.sources.iter().find(|s| s.source_type != "memory_review") {
            citations.push(json!({"id":capture.id,"source_id":capture.source_id,"source_type":capture.source_type,
                "source_authority":capture.source_authority,"incarnation":capture.incarnation_id,"revision":r.revision}));
        }
        entries.push(json!({"id":r.id,"revision":r.revision,"lineage_id":r.lineage_id,
            "scope":{"type":r.scope_type,"id":r.scope_id},"source_authority":"owner",
            "status":"current","text":r.content,"reason":d.reason,"qualifications":d.qualifications,
            "loaded_instruction_duplicate":duplicate,"key":d.key,"intent":d.intent,"applicability":r.applicability,"applicability_revision":r.applicability_revision,
            "citations":citations,
            "predecessor_id":r.predecessor_id,"expires_at":r.expires_at,"valid_until":r.valid_until}));
    }
    Ok(Some(entries))
}
