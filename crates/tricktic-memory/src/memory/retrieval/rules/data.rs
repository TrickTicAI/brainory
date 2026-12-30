//! Reads and derived writes of the rules' stored state. Rule text is read
//! only from current authorized versions; tags and themes hold no text.
use super::*;
use memory_protocol::Uuid;
use sqlx::Row;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Setting {
    pub enabled: bool,
    pub max_bytes: usize,
    pub revision: i64,
}

/// The owner's setting for this (global) memory; `None` before the first save.
pub(in crate::memory) async fn setting(a: &mut Access) -> Result<Option<Setting>> {
    let row: Option<(bool, i32, i64)> = sqlx::query_as(
        "SELECT enabled,max_bytes,revision FROM memory_rule_settings WHERE binding_id=$1",
    )
    .bind(a.scope.binding_id)
    .fetch_optional(&mut *a.tx)
    .await?;
    Ok(row.map(|(enabled, max_bytes, revision)| Setting {
        enabled,
        max_bytes: (max_bytes.max(0) as usize).min(MAX_BYTES),
        revision,
    }))
}

pub(in crate::memory) async fn vocabulary(a: &mut Access) -> Result<Vec<Theme>> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT name,description FROM memory_rule_themes WHERE binding_id=$1 AND retired_at IS NULL ORDER BY position,name",
    )
    .bind(a.scope.binding_id)
    .fetch_all(&mut *a.tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(name, description)| Theme { name, description })
        .collect())
}

/// The vocabulary with each theme's stored vector in `space`, if any.
pub(super) async fn theme_vectors(
    a: &mut Access,
    space: &Value,
) -> Result<Vec<(Theme, Option<Vec<f64>>)>> {
    let rows: Vec<(String, String, Option<Vec<f64>>)> = sqlx::query_as(
        "SELECT t.name,t.description,tv.embedding FROM memory_rule_themes t LEFT JOIN memory_rule_theme_vectors tv ON tv.binding_id=t.binding_id AND tv.name=t.name AND tv.model_space=$2 WHERE t.binding_id=$1 AND t.retired_at IS NULL ORDER BY t.position,t.name",
    )
    .bind(a.scope.binding_id)
    .bind(space)
    .fetch_all(&mut *a.tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(name, description, v)| (Theme { name, description }, v))
        .collect())
}

/// Keep newly embedded theme vectors, then tag the rules saved before they
/// existed. Returns how many rules were tagged.
pub(super) async fn store_vectors(
    a: &mut Access,
    space: &Value,
    vectors: &[(String, Vec<f64>)],
) -> Result<i32> {
    for (name, v) in vectors {
        sqlx::query("INSERT INTO memory_rule_theme_vectors(binding_id,name,model_space,embedding) SELECT $1,$2,$3,$4 WHERE EXISTS(SELECT 1 FROM memory_rule_themes WHERE binding_id=$1 AND name=$2 AND retired_at IS NULL) ON CONFLICT DO NOTHING")
            .bind(a.scope.binding_id).bind(name).bind(space).bind(v)
            .execute(&mut *a.tx).await?;
    }
    if vectors.is_empty() {
        return Ok(0);
    }
    Ok(sqlx::query_scalar("SELECT memory_rule_tag_untagged($1,$2)")
        .bind(a.scope.binding_id)
        .bind(space)
        .fetch_one(&mut *a.tx)
        .await?)
}

/// One current owner rule that may be delivered.
#[derive(Clone, Debug)]
pub(super) struct Rule {
    pub id: String,
    pub revision: i64,
    pub record: Record,
    pub closeness: Option<f64>,
}

pub(super) struct Filter<'a> {
    pub themes: &'a [String],
    /// Task start: rules of `every task` and rules merged into an accepted
    /// section are not delivered by theme.
    pub task_start: bool,
    pub task: Option<&'a [f64]>,
    pub space: &'a Value,
    pub limit: usize,
}

/// Current owner rules sharing a theme, with the same trust, scope, erasure
/// and validity checks as task memory; closest to the task first when its
/// vector is given.
/// id, revision, payload, themes, closeness to the task.
type RuleRow = (String, i64, Value, Vec<String>, Option<f64>);

pub(super) async fn rules(a: &mut Access, q: &Recall, f: Filter<'_>) -> Result<Vec<Rule>> {
    let rows: Vec<RuleRow> = sqlx::query_as(
        "SELECT v.id,v.revision,v.payload,t.themes,CASE WHEN $6::double precision[] IS NULL THEN NULL ELSE memory_retrieval_cosine(e.embedding,$6) END \
         FROM memory_item_versions v \
         JOIN memory_rule_current_tags t ON t.binding_id=v.binding_id AND t.lineage_id=v.lineage_id \
         LEFT JOIN memory_retrieval_vectors e ON e.tenant_id=v.tenant_id AND e.item_id=v.id AND e.item_revision=v.revision AND e.model_space=$7 \
         WHERE v.tenant_id=$1 AND v.binding_id=$2 AND v.is_latest AND v.status='active' AND v.recorded_until IS NULL AND v.payload IS NOT NULL \
         AND v.sensitivity=ANY($3) AND v.payload#>>'{applicability,kind}'='owner_preference' \
         AND v.payload->>'trust_tier'<>'derived_untrusted' AND v.payload->>'review_status'='approved' \
         AND (v.payload->>'instruction_risk'<>'high' OR v.payload->>'verified_at' IS NOT NULL) \
         AND NOT v.payload ? 'durable_instruction' AND t.themes && $4::text[] \
         AND NOT ($5 AND $8=ANY(t.themes)) \
         AND NOT ($5 AND EXISTS(SELECT 1 FROM memory_rule_sections s WHERE s.binding_id=v.binding_id AND s.state='accepted' AND s.accepted_members @> jsonb_build_array(jsonb_build_object('lineage_id',v.lineage_id::text)))) \
         AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id) \
         ORDER BY 5 DESC NULLS LAST,v.id LIMIT $9",
    )
    .bind(a.scope.tenant_id)
    .bind(a.scope.binding_id)
    .bind(&a.scope.sensitivities)
    .bind(f.themes)
    .bind(f.task_start)
    .bind(f.task.map(<[f64]>::to_vec))
    .bind(f.space)
    .bind(EVERY)
    .bind(f.limit as i64)
    .fetch_all(&mut *a.tx)
    .await?;
    let at = OffsetDateTime::now_utc();
    let mut out = vec![];
    for (id, revision, payload, _themes, closeness) in rows {
        let Ok(record) = serde_json::from_value::<Record>(payload) else {
            continue;
        };
        if a.authorize_record(&record).is_err()
            || record.applicability != Applicability::OwnerPreference
            || record.deleted_at.is_some()
            || record.scope_type != a.scope.scope_type
            || record.scope_id != a.scope.upstream_project_id
            || !domain::policy::recallable(&record, &selection(q, &a.scope), at)
            || !q.allowed_sensitivities.is_empty()
                && !q.allowed_sensitivities.contains(&record.sensitivity)
        {
            continue;
        }
        out.push(Rule {
            id,
            revision,
            record,
            closeness,
        });
    }
    Ok(out)
}

/// Add the delivered rules to the lookup's own receipt, so an agent marks
/// them useful or not useful like any delivered memory, and the receipt's
/// erasure handling covers them. Erased rules are never added.
pub(in crate::memory::retrieval) async fn add_to_receipt(
    a: &mut Access,
    receipt: Uuid,
    items: &[(String, i64)],
    section: &str,
) -> Result<bool> {
    let ids: Vec<&str> = items.iter().map(|(id, _)| id.as_str()).collect();
    let revisions: Vec<i64> = items.iter().map(|(_, r)| *r).collect();
    let updated = sqlx::query(
        "UPDATE memory_retrieval_receipts r SET selection=coalesce(r.selection,'[]'::jsonb)||coalesce(( \
           SELECT jsonb_agg(jsonb_build_object('id',v.id,'revision',v.revision,'section',$7::text) ORDER BY x.n) \
           FROM unnest($4::text[],$5::bigint[]) WITH ORDINALITY AS x(id,revision,n) \
           JOIN memory_item_versions v ON v.tenant_id=$6 AND v.binding_id=r.binding_id AND v.id=x.id AND v.revision=x.revision \
           WHERE NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id)),'[]'::jsonb) \
         WHERE r.id=$1 AND r.binding_id=$2 AND r.actor_id=$3 AND NOT r.invalidated",
    )
    .bind(receipt)
    .bind(a.scope.binding_id)
    .bind(a.scope.actor_id)
    .bind(&ids)
    .bind(&revisions)
    .bind(a.scope.tenant_id)
    .bind(section)
    .execute(&mut *a.tx)
    .await?
    .rows_affected();
    Ok(updated == 1)
}

/// Recheck both cached and newly ranked entries in the transaction that adds
/// them to the receipt. Neither a score nor a theme grants access.
pub(super) async fn current(
    a: &mut Access,
    q: &Recall,
    ids: &[&str],
) -> Result<std::collections::HashMap<String, Record>> {
    let sql = format!(
        "{VISIBLE} AND v.id=ANY($4) AND v.is_latest AND v.recorded_until IS NULL
        AND v.status='active' AND NOT v.payload ? 'durable_instruction'
        AND NOT EXISTS (SELECT 1 FROM memory_rule_current_tags t WHERE t.binding_id=$2
            AND t.lineage_id=v.lineage_id AND $5=ANY(t.themes))
        AND NOT EXISTS (SELECT 1 FROM memory_rule_sections s WHERE s.binding_id=$2
            AND s.state='accepted' AND s.accepted_members @> jsonb_build_array(jsonb_build_object('lineage_id',v.lineage_id::text)))
        AND NOT EXISTS (SELECT 1 FROM memory_item_derivations d JOIN memory_item_erasure_fences e
            ON e.tenant_id=d.tenant_id AND e.lineage_id=d.parent WHERE d.tenant_id=$1 AND d.child=v.lineage_id)
        AND NOT EXISTS (SELECT 1 FROM memory_item_sources x LEFT JOIN memory_item_erasure_fences e
            ON e.tenant_id=x.tenant_id AND e.source_incarnation=x.incarnation_id
            WHERE x.tenant_id=$1 AND x.item_id=v.id AND (x.payload IS NULL OR x.payload->>'deleted_at' IS NOT NULL
                OR x.payload->>'revoked'='true' OR x.payload#>>'{{metadata,revoked}}'='true'
                OR x.payload#>>'{{metadata,deleted}}'='true' OR e.lineage_id IS NOT NULL))"
    );
    let mut authorized = std::collections::HashMap::new();
    let at = OffsetDateTime::now_utc();
    for row in sqlx::query(&sql)
        .bind(a.scope.tenant_id)
        .bind(a.scope.binding_id)
        .bind(&a.scope.sensitivities)
        .bind(ids)
        .bind(EVERY)
        .fetch_all(&mut *a.tx)
        .await?
    {
        let record: Record = serde_json::from_value(row.try_get("payload")?)?;
        if a.authorize_record(&record).is_ok()
            && domain::policy::recallable(&record, &selection(q, &a.scope), at)
            && (q.allowed_sensitivities.is_empty()
                || q.allowed_sensitivities.contains(&record.sensitivity))
            && !automatic::duplicate(&record, &q.instruction_fingerprints)
            && !automatic::foreign(&record, q, &a.scope)
        {
            authorized.insert(record.id.clone(), record);
        }
    }
    Ok(authorized)
}
