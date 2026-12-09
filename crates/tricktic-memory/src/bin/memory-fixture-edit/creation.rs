//! Real owner-authored creation, isolated to the migration fixture principal.
use super::Principal;
use anyhow::{anyhow, bail, Result};
use memory_protocol::Uuid;
use serde_json::{json, Value};
use sqlx::PgPool;
use tricktic_memory::memory::{
    candidates::{Proposal, Review},
    domain::Source,
    store::items::ItemStore,
};

pub(super) async fn create(store: &ItemStore, pool: &PgPool, p: &Principal) -> Result<Value> {
    let mut record = store
        .detail(&p.scope, &p.fence, "mem_migrate_new")
        .await?
        .record;
    let now = time::OffsetDateTime::now_utc();
    let now = now
        .replace_nanosecond(now.nanosecond() / 1000 * 1000)?
        .format(&time::format_description::well_known::Rfc3339)?;
    record.kind = "semantic".into();
    record.title = "Synthetic newly authored preference".into();
    record.content = "Synthetic owner preference for concise reports é 😀".into();
    record.summary = String::new();
    record.entity_id = None;
    record.entity_label = None;
    record.attribute_key = None;
    record.originating_candidate_id = None;
    record.predecessor_id = None;
    record.lineage_parents.clear();
    record.expires_at = None;
    record.valid_until = None;
    record.deleted_at = None;
    record.valid_from = now.clone();
    record.created_at = now.clone();
    record.recorded_from = now.clone();
    record.tags = json!([]);
    record.metadata = json!({});
    record.extensions.clear();
    record.aliases.clear();
    let proposal = Proposal {
        record,
        sources: vec![Source {
            id: "owner-fixture-input".into(),
            incarnation_id: Uuid::new_v4(),
            source_type: "owner_note".into(),
            source_id: p.scope.actor_id.to_string(),
            trust_tier: "owner".into(),
            source_authority: "owner".into(),
            excerpt_ref: None,
            evidence_note: None,
            metadata: json!({"origin":"owner_fixture"}),
            created_at: now,
            extensions: Default::default(),
        }],
        target: None,
        admission_id: None,
        forget: false,
    };
    let key = "fixture-new-owner-lineage";
    let created = store
        .create_candidate(&p.scope, &p.fence, key, proposal.clone())
        .await?;
    if created
        != store
            .create_candidate(&p.scope, &p.fence, key, proposal)
            .await?
    {
        bail!("owner creation retry changed receipt");
    }
    let id = created["candidate"]["id"]
        .as_str()
        .ok_or_else(|| anyhow!("owner candidate receipt missing"))?;
    let pending = store.candidate_detail(&p.scope, &p.fence, id).await?;
    let pending_row: Value = sqlx::query_scalar(
        "SELECT to_jsonb(c) FROM memory_write_candidates c WHERE id=$1 AND binding_id=$2",
    )
    .bind(id)
    .bind(p.scope.binding_id)
    .fetch_one(pool)
    .await?;
    let review = Review {
        expected_revision: pending.revision,
        action: "promote".into(),
        merge_target: None,
        applicability: None,
        applicability_confirmation: None,
    };
    let key = "fixture-promote-new-owner-lineage";
    let promoted_receipt = store
        .review_candidate(&p.scope, &p.fence, id, key, review.clone())
        .await?;
    if promoted_receipt
        != store
            .review_candidate(&p.scope, &p.fence, id, key, review)
            .await?
    {
        bail!("owner promotion retry changed receipt");
    }
    let promoted = store.candidate_detail(&p.scope, &p.fence, id).await?;
    let result = promoted
        .result_id
        .as_deref()
        .ok_or_else(|| anyhow!("owner promotion result missing"))?;
    let current = store.detail(&p.scope, &p.fence, result).await?;
    let candidate_row: Value = sqlx::query_scalar(
        "SELECT to_jsonb(c) FROM memory_write_candidates c WHERE id=$1 AND binding_id=$2",
    )
    .bind(id)
    .bind(p.scope.binding_id)
    .fetch_one(pool)
    .await?;
    let reviews: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(r) FROM memory_write_reviews r WHERE candidate_id=$1 ORDER BY id",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    if reviews.len() != 1 {
        bail!("owner creation has unexpected review history");
    }
    Ok(
        json!({"contract_version":"tricktic.memory.reverse_owner_creation.v1",
        "actor_id":p.scope.actor_id,"pending":pending,"promoted":promoted,"current":current,
        "pending_row":pending_row,"candidate_row":candidate_row,"review_row":reviews[0],
        "create_receipt":created,"promote_receipt":promoted_receipt,
        "target_frozen":true,"production_ready":false}),
    )
}
