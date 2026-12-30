//! DB-only mutations under the worker's already admitted policy transaction.
use super::*;
pub(super) fn sources(s: &source::Snapshot, job: Uuid) -> Vec<Source> {
    s.evidence.iter().map(|e|Source {
        id:format!("memsrc_{}",Uuid::new_v4()),incarnation_id:e.reference.incarnation,
        source_type:if e.document {"document"}else if e.reference.family=="capture" {"memory_episodic"}else{"memory_item"}.into(),
        source_id:e.reference.id.clone(),trust_tier:"derived_untrusted".into(),source_authority:if e.document{"external"}else{"agent"}.into(),
        excerpt_ref:Some(e.content.clone()),evidence_note:Some("Source-linked usefulness-first processing".into()),
        metadata:json!({"source_ref":e.reference,"job_id":job,"applicability":s.applicability,"document_ingest":if e.document {json!({"review_policy":"owner_required"})}else{Value::Null}}),
        created_at:formatted(OffsetDateTime::now_utc()),extensions:Default::default(),
    }).collect()
}
#[allow(clippy::too_many_arguments)]
pub(super) fn draft(
    r: &Reference,
    job: Uuid,
    s: &source::Snapshot,
    f: &wire::Fact,
    q: Option<&wire::Quality>,
    target: Option<&Record>,
    reflection: bool,
) -> Record {
    let now = formatted(OffsetDateTime::now_utc());
    let mut parents = r
        .sources
        .iter()
        .map(|s| s.lineage)
        .chain(target.map(|t| t.lineage_id))
        .collect::<Vec<_>>();
    parents.sort();
    parents.dedup();
    let mut record = Record {
        id: format!("mem_{}", Uuid::new_v4()),
        lineage_id: Uuid::new_v4(),
        revision: 1,
        lineage_parents: parents.clone(),
        originating_candidate_id: None,
        predecessor_id: None,
        scope_type: r.scope.scope_type.clone(),
        scope_id: r.scope.upstream_project_id.clone(),
        kind: f.kind.clone().unwrap_or("semantic".into()),
        entity_id: None,
        entity_label: None,
        attribute_key: None,
        title: f.title.trim().into(),
        content: f.content.trim().into(),
        summary: f
            .summary
            .clone()
            .unwrap_or_else(|| f.content.chars().take(240).collect()),
        confidence: "likely".into(),
        sensitivity: s.sensitivity.clone(),
        trust_tier: "derived_untrusted".into(),
        source_authority: if s.document() { "external" } else { "agent" }.into(),
        instruction_risk: "none".into(),
        review_status: "pending".into(),
        verified_at: None,
        read_only: false,
        pinned: false,
        status: "active".into(),
        deleted_at: None,
        valid_from: now.clone(),
        valid_until: None,
        expires_at: None,
        recorded_from: now.clone(),
        created_at: now,
        created_by_actor_type: if reflection {
            "memory_reflection_worker"
        } else {
            "memory_consolidation_worker"
        }
        .into(),
        created_by_actor_id: Some(job.to_string()),
        tags: json!(f.tags),
        metadata: json!({"transient_identifiers":policy::identifiers(&f.content).0,"source":if reflection{"memory_reflection"}else{"memory_consolidation"},"policy":POLICY,"independent_quality":q,"quality_surface":"memory.distill_quality_judge","document_ingest":if s.document(){json!({"review_policy":"owner_required"})}else{Value::Null},"promotion_audit_required":true}),
        applicability: s.applicability.clone(),
        applicability_revision: 1,
        provenance_completeness: Completeness::Verified,
        policy_epochs: r.fence.policy_epochs.clone(),
        aliases: vec![],
        extensions: Default::default(),
    };
    if let Some(knowledge) = &f.knowledge {
        record.metadata["formation"] = json!(knowledge);
    }
    if crate::memory::candidates::policy::risk(&record) {
        record.instruction_risk = "high".into();
    }
    record
}
#[allow(clippy::too_many_arguments)]
pub(super) async fn candidate(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    job: Uuid,
    s: &source::Snapshot,
    f: &wire::Fact,
    q: Option<&wire::Quality>,
    target: Option<&Record>,
    stale: Option<&Target>,
    owner_required: bool,
    reflection: bool,
    evidence: &[Source],
) -> jobs::Result<Candidate> {
    let record = draft(r, job, s, f, q, target, reflection);
    let mut parents = record.lineage_parents.clone();
    let owner_required = owner_required || record.instruction_risk == "high";
    record.validate().map_err(|_| jobs::Error::Invalid)?;
    domain::validate_owner_edit(&record).map_err(|_| jobs::Error::Invalid)?;
    let (credential,expires):(Uuid,OffsetDateTime)=sqlx::query_as("SELECT credential_id,expires_at FROM memory_facade_grants WHERE binding_id=$1 AND actor_id=$2 AND revoked_at IS NULL AND expires_at>clock_timestamp() FOR SHARE")
        .bind(r.scope.binding_id).bind(r.scope.actor_id).fetch_one(&mut **tx).await?;
    let sources = evidence.to_vec();
    let incarnations = s
        .sources()
        .iter()
        .map(|s| s.incarnation)
        .collect::<Vec<_>>();
    let admission = Uuid::new_v4();
    let observation = match &s.applicability {
        Applicability::Workspace { observation } => json!(observation),
        Applicability::BusinessContext { .. } => serde_json::to_value(&s.applicability)?,
        _ => json!({}),
    };
    sqlx::query("INSERT INTO memory_write_admissions(id,binding_id,actor_id,credential_id,fence,observation,sources,source_incarnations,auto_promote,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,false,$9)")
        .bind(admission).bind(r.scope.binding_id).bind(r.scope.actor_id).bind(credential).bind(serde_json::to_value(&r.fence)?).bind(observation).bind(serde_json::to_value(&sources)?).bind(&incarnations).bind(expires).execute(&mut **tx).await?;
    let target = stale.cloned().or_else(|| {
        target.map(|t| Target {
            id: t.id.clone(),
            revision: t.revision,
        })
    });
    parents.push(record.lineage_id);
    let c = Candidate {
        id: format!("memcand_{}", Uuid::new_v4()),
        revision: 1,
        status: "pending".into(),
        proposal: Proposal {
            record,
            sources,
            target,
            admission_id: Some(admission),
            forget: false,
        },
        owner_required,
        result_id: None,
    };
    sqlx::query("INSERT INTO memory_write_candidates(id,tenant_id,binding_id,actor_id,credential_id,admission_id,sensitivity,lineages,source_incarnations,target_id,target_revision,payload) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)")
        .bind(&c.id).bind(r.scope.tenant_id).bind(r.scope.binding_id).bind(r.scope.actor_id).bind(credential).bind(admission).bind(&c.proposal.record.sensitivity).bind(parents).bind(incarnations).bind(c.proposal.target.as_ref().map(|t|&t.id)).bind(c.proposal.target.as_ref().map(|t|t.revision)).bind(serde_json::to_value(&c)?).execute(&mut **tx).await?;
    derive(
        tx,
        r.scope.tenant_id,
        c.proposal.record.lineage_id,
        &c.proposal.record.lineage_parents,
    )
    .await?;
    Ok(c)
}
pub(super) async fn derive(
    tx: &mut Transaction<'static, Postgres>,
    tenant: Uuid,
    child: Uuid,
    parents: &[Uuid],
) -> jobs::Result<()> {
    for parent in parents.iter().filter(|p| **p != child) {
        sqlx::query("INSERT INTO memory_item_derivations(tenant_id,child,parent) VALUES($1,$2,$3) ON CONFLICT DO NOTHING").bind(tenant).bind(child).bind(parent).execute(&mut **tx).await?;
    }
    Ok(())
}
pub(super) async fn publish(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    c: &Candidate,
    target: Option<&Record>,
) -> jobs::Result<()> {
    publish_as(tx, r, c, target, true).await
}
pub(in crate::memory) async fn publish_as(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    c: &Candidate,
    target: Option<&Record>,
    trusted: bool,
) -> jobs::Result<()> {
    if c.owner_required {
        return Err(jobs::Error::Denied);
    }
    let mut item = c.proposal.record.clone();
    let mut evidence = c.proposal.sources.clone();
    if let Some(t) = target {
        if t.requires_owner()
            || t.applicability != item.applicability
            || t.sensitivity != item.sensitivity
        {
            return Err(jobs::Error::Denied);
        }
        // Every update is a successor. Concrete identifiers stay in the text.
        item.content = merge(&t.content, &item.content);
        item.lineage_id = t.lineage_id;
        item.lineage_parents = t.lineage_parents.clone();
        item.predecessor_id = Some(t.id.clone());
        item.revision = t.revision + 1;
        item.kind = t.kind.clone();
        item.entity_id = t.entity_id.clone();
        item.entity_label = t.entity_label.clone();
        item.attribute_key = t.attribute_key.clone();
        item.aliases = t.aliases.clone();
        let now = OffsetDateTime::now_utc().max(
            domain::timestamp(&t.recorded_from).map_err(|_| jobs::Error::Invalid)?
                + time::Duration::microseconds(1),
        );
        let now = now
            .replace_nanosecond(now.nanosecond() / 1000 * 1000)
            .map_err(|_| jobs::Error::Invalid)?;
        item.recorded_from = formatted(now);
        item.created_at = item.recorded_from.clone();
        domain::policy::validate_edit(t, &item).map_err(|_| jobs::Error::Invalid)?;
        let n=sqlx::query("UPDATE memory_item_versions SET recorded_until=$4,successor_id=$5,is_latest=false WHERE tenant_id=$1 AND id=$2 AND revision=$3 AND is_latest")
            .bind(r.scope.tenant_id).bind(&t.id).bind(t.revision).bind(now).bind(&item.id).execute(&mut **tx).await?;
        if n.rows_affected() != 1 {
            return Err(jobs::Error::Conflict);
        }
        let values:Vec<Value>=sqlx::query_scalar("SELECT payload FROM memory_item_sources WHERE tenant_id=$1 AND item_id=$2 AND payload IS NOT NULL ORDER BY id LIMIT 201").bind(r.scope.tenant_id).bind(&t.id).fetch_all(&mut **tx).await?;
        if values.len() > 200 {
            return Err(jobs::Error::Backpressure);
        }
        evidence.extend(
            values
                .into_iter()
                .map(serde_json::from_value::<Source>)
                .collect::<std::result::Result<Vec<_>, _>>()?,
        );
        derive(
            tx,
            r.scope.tenant_id,
            item.lineage_id,
            &[c.proposal.record.lineage_id],
        )
        .await?;
    }
    let resolution:Option<Value>=sqlx::query_scalar("SELECT jsonb_build_object('job_id',job_id,'primary',primary_vote,'audit',audit_vote,'primary_identity',primary_identity,'audit_identity',audit_identity,'candidate_revision',candidate_revision) FROM memory_candidate_judgments WHERE binding_id=$1 AND candidate_id=$2 AND candidate_revision=$3 AND decision='approve' ORDER BY created_at DESC LIMIT 1")
        .bind(r.scope.binding_id).bind(&c.id).bind(c.revision).fetch_optional(&mut **tx).await?;
    if let Some(proof) = resolution {
        item.metadata["independent_second_opinion"] = proof;
    }
    item.review_status = "approved".into();
    item.trust_tier = if trusted {
        "derived_trusted"
    } else {
        "derived_untrusted"
    }
    .into();
    item.verified_at = Some(item.recorded_from.clone());
    item.originating_candidate_id = Some(c.id.clone());
    insert(tx, r, &item, &evidence).await?;
    finish(tx,r,c,"promoted",Some(&item.id),json!({"policy":POLICY,"quality":c.proposal.record.metadata["independent_quality"],"owner_approved":false,"reason":if trusted{"quality_approved"}else{"midband_ttl_promoted"},"trusted":trusted})).await
}
pub(super) fn now_after(t: Option<&Record>) -> jobs::Result<OffsetDateTime> {
    let mut now = OffsetDateTime::now_utc();
    if let Some(t) = t {
        now = now.max(
            domain::timestamp(&t.recorded_from).map_err(|_| jobs::Error::Invalid)?
                + time::Duration::microseconds(1),
        );
    }
    now.replace_nanosecond(now.nanosecond() / 1000 * 1000)
        .map_err(|_| jobs::Error::Invalid)
}
/// EX-14: the version a judge publishes. Nobody approved it as the owner, so
/// it is agent-authored and trusted by the judge's vote, never read-only owner
/// truth, even when an older client relayed it as the owner's own words.
fn judged(c: &Candidate, decision: Value) -> jobs::Result<Record> {
    let mut item = c.proposal.record.clone();
    let now = formatted(now_after(None)?);
    item.recorded_from = now.clone();
    item.created_at = now.clone();
    item.verified_at = Some(now);
    item.review_status = "approved".into();
    item.trust_tier = "derived_trusted".into();
    if item.source_authority == "owner" {
        item.source_authority = "agent".into();
    }
    if item.created_by_actor_type == "user" {
        item.created_by_actor_type = "agent".into();
    }
    item.read_only = false;
    item.pinned = false;
    item.status = "active".into();
    item.originating_candidate_id = Some(c.id.clone());
    if !item.metadata.is_object() {
        item.metadata = json!({});
    }
    item.metadata["automatic_decision"] = decision;
    Ok(item)
}
/// Publish a new memory the judge decided, at full or midband confidence.
pub(in crate::memory) async fn publish_judged(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    c: &Candidate,
    decision: Value,
) -> jobs::Result<String> {
    let item = judged(c, decision.clone())?;
    insert(tx, r, &item, &c.proposal.sources).await?;
    finish(
        tx,
        r,
        c,
        "promoted",
        Some(&item.id),
        json!({"policy":crate::memory::candidates::settle::POLICY,"decision":decision,"owner_approved":false,"terminal":true}),
    )
    .await?;
    Ok(item.id)
}
/// The current, active version a correction names, if it is still current.
pub(in crate::memory) async fn current_target(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    t: &Target,
) -> jobs::Result<Option<Record>> {
    let value:Option<Value>=sqlx::query_scalar("SELECT payload FROM memory_item_versions v WHERE tenant_id=$1 AND binding_id=$2 AND id=$3 AND revision=$4 AND is_latest AND status='active' AND payload IS NOT NULL AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=v.tenant_id AND e.lineage_id=v.lineage_id) AND v.sensitivity=ANY($5) AND NOT EXISTS(SELECT 1 FROM memory_item_sources s WHERE s.tenant_id=v.tenant_id AND s.item_id=v.id AND (s.payload IS NULL OR coalesce(s.payload->>'revoked','false')='true' OR coalesce(s.payload#>>'{metadata,revoked}','false')='true' OR s.payload->>'deleted_at' IS NOT NULL OR EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=s.tenant_id AND e.source_incarnation=s.incarnation_id))) FOR UPDATE OF v")
        .bind(r.scope.tenant_id).bind(r.scope.binding_id).bind(&t.id).bind(t.revision).bind(&r.scope.sensitivities).fetch_optional(&mut **tx).await?;
    Ok(value.map(serde_json::from_value).transpose()?)
}
pub(super) async fn sources_of(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    id: &str,
) -> jobs::Result<Vec<Source>> {
    let values:Vec<Value>=sqlx::query_scalar("SELECT payload FROM memory_item_sources WHERE tenant_id=$1 AND item_id=$2 AND payload IS NOT NULL ORDER BY id LIMIT 201").bind(r.scope.tenant_id).bind(id).fetch_all(&mut **tx).await?;
    if values.len() > 200 {
        return Err(jobs::Error::Backpressure);
    }
    Ok(values
        .into_iter()
        .map(serde_json::from_value)
        .collect::<std::result::Result<Vec<_>, _>>()?)
}
/// One memory version holds at most this many sources.
pub(super) const MAX_SOURCES: usize = 200;
/// Whether a successor can carry every source of `target` and the proposal's.
pub(super) async fn successor_fits(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    c: &Candidate,
    target: &Record,
) -> jobs::Result<bool> {
    let held: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_item_sources WHERE tenant_id=$1 AND item_id=$2 AND payload IS NOT NULL")
        .bind(r.scope.tenant_id).bind(&target.id).fetch_one(&mut **tx).await?;
    Ok(held as usize + c.proposal.sources.len() <= MAX_SOURCES)
}
/// Retire `before` behind `after`, a retained successor: history is never
/// rewritten, so the replaced version stays readable and restorable.
pub(super) async fn succeed(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    before: &Record,
    after: &Record,
    sources: &[Source],
) -> jobs::Result<()> {
    domain::policy::validate_edit(before, after).map_err(|_| jobs::Error::Invalid)?;
    let n=sqlx::query("UPDATE memory_item_versions SET recorded_until=$4,successor_id=$5,is_latest=false WHERE tenant_id=$1 AND id=$2 AND revision=$3 AND is_latest")
        .bind(r.scope.tenant_id).bind(&before.id).bind(before.revision).bind(domain::timestamp(&after.recorded_from).map_err(|_|jobs::Error::Invalid)?).bind(&after.id).execute(&mut **tx).await?;
    if n.rows_affected() != 1 {
        return Err(jobs::Error::Conflict);
    }
    insert(tx, r, after, sources).await
}
/// Apply a correction the judge approved: the proposal's text replaces the
/// target as its next version, protected (owner-approved) or not. The new
/// version is agent-authored; the replaced one stays in history.
pub(in crate::memory) async fn replace(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    c: &Candidate,
    target: &Record,
    decision: Value,
) -> jobs::Result<String> {
    if target.applicability != c.proposal.record.applicability
        || target.sensitivity != c.proposal.record.sensitivity
    {
        return Err(jobs::Error::Denied);
    }
    let mut item = judged(c, decision.clone())?;
    let now = formatted(now_after(Some(target))?);
    item.recorded_from = now.clone();
    item.created_at = now.clone();
    item.verified_at = Some(now);
    item.lineage_id = target.lineage_id;
    item.lineage_parents = target.lineage_parents.clone();
    item.predecessor_id = Some(target.id.clone());
    item.revision = target.revision + 1;
    item.kind = target.kind.clone();
    item.entity_id = target.entity_id.clone();
    item.entity_label = target.entity_label.clone();
    item.attribute_key = target.attribute_key.clone();
    item.aliases = target.aliases.clone();
    item.pinned = target.pinned;
    item.metadata["automatic_decision"]["replaced"] =
        json!({"id":target.id,"revision":target.revision,"protected":target.requires_owner()});
    item.metadata["formation_transition"] = json!({
        "relationship": decision["correction"]["relationship"],
        "previous_id":target.id,"previous_revision":target.revision,
        "at":item.recorded_from,"historical_status":"superseded",
        "current_status":"current","evidence":c.proposal.sources.iter().map(|s| &s.source_id).collect::<Vec<_>>(),
        "authority_recheck_required":true
    });
    let mut evidence = c.proposal.sources.clone();
    evidence.extend(sources_of(tx, r, &target.id).await?);
    succeed(tx, r, target, &item, &evidence).await?;
    derive(
        tx,
        r.scope.tenant_id,
        item.lineage_id,
        &[c.proposal.record.lineage_id],
    )
    .await?;
    finish(
        tx,
        r,
        c,
        "promoted",
        Some(&item.id),
        json!({"policy":crate::memory::candidates::settle::POLICY,"decision":item.metadata["automatic_decision"],"owner_approved":false,"terminal":true}),
    )
    .await?;
    Ok(item.id)
}
/// Archive a live version as a retained successor (never a delete). The owner
/// can set it active again.
pub(in crate::memory) async fn archive(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    before: &Record,
    evidence: Option<Value>,
) -> jobs::Result<()> {
    let mut after = before.clone();
    after.id = format!("mem_{}", Uuid::new_v4());
    after.predecessor_id = Some(before.id.clone());
    after.revision += 1;
    after.status = "archived".into();
    after.recorded_from = formatted(now_after(Some(before))?);
    after.created_at = after.recorded_from.clone();
    after.valid_until = Some(after.recorded_from.clone());
    if let Some(evidence) = evidence {
        if !after.metadata.is_object() {
            after.metadata = json!({});
        }
        after.metadata["automatic_decision"]["archived"] = evidence;
    }
    let sources = sources_of(tx, r, &before.id).await?;
    succeed(tx, r, before, &after, &sources).await
}
fn merge(existing: &str, addition: &str) -> String {
    let mut blocks = existing
        .split("\n\n")
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    for block in addition
        .split("\n\n")
        .map(str::trim)
        .filter(|b| !b.is_empty())
    {
        if !blocks.iter().any(|b| b == block) {
            blocks.push(block.into());
        }
    }
    while blocks.len() > 1 && blocks.join("\n\n").chars().count() > 20000 {
        blocks.remove(0);
    }
    blocks.join("\n\n").chars().take(20000).collect()
}
pub(super) async fn insert(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    item: &Record,
    sources: &[Source],
) -> jobs::Result<()> {
    item.validate().map_err(|_| jobs::Error::Invalid)?;
    if sources.len() > 200 {
        return Err(jobs::Error::Backpressure);
    }
    let denied:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=ANY($2) OR source_incarnation=ANY($3)))")
        .bind(r.scope.tenant_id).bind([item.lineage_parents.clone(),vec![item.lineage_id]].concat()).bind(sources.iter().map(|s|s.incarnation_id).collect::<Vec<_>>()).fetch_one(&mut **tx).await?;
    if denied {
        return Err(jobs::Error::Denied);
    }
    let applicability_key = match &item.applicability {
        Applicability::Workspace { observation } => observation.workspace_id,
        _ => r.scope.binding_id,
    };
    sqlx::query("INSERT INTO memory_item_versions(tenant_id,binding_id,id,lineage_id,revision,predecessor_id,recorded_from,created_at,is_latest,status,sensitivity,entity_id,attribute_key,applicability_key,payload) VALUES($1,$2,$3,$4,$5,$6,$7,$8,true,$9,$10,$11,$12,$13,$14)")
        .bind(r.scope.tenant_id).bind(r.scope.binding_id).bind(&item.id).bind(item.lineage_id).bind(item.revision).bind(&item.predecessor_id).bind(domain::timestamp(&item.recorded_from).map_err(|_|jobs::Error::Invalid)?).bind(domain::timestamp(&item.created_at).map_err(|_|jobs::Error::Invalid)?).bind(&item.status).bind(&item.sensitivity).bind(&item.entity_id).bind(&item.attribute_key).bind(applicability_key).bind(serde_json::to_value(item)?).execute(&mut **tx).await?;
    derive(
        tx,
        r.scope.tenant_id,
        item.lineage_id,
        &item.lineage_parents,
    )
    .await?;
    for s in sources {
        sqlx::query("INSERT INTO memory_item_sources(tenant_id,item_id,id,incarnation_id,payload) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING")
            .bind(r.scope.tenant_id).bind(&item.id).bind(&s.id).bind(s.incarnation_id).bind(serde_json::to_value(s)?).execute(&mut **tx).await?;
    }
    Ok(())
}
pub(in crate::memory) async fn finish(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    c: &Candidate,
    status: &str,
    result: Option<&str>,
    evidence: Value,
) -> jobs::Result<()> {
    let n=sqlx::query("UPDATE memory_write_candidates SET status=$3,result_id=$4,revision=revision+1 WHERE id=$1 AND binding_id=$2 AND status IN ('pending','deferred')")
        .bind(&c.id).bind(r.scope.binding_id).bind(status).bind(result).execute(&mut **tx).await?;
    if n.rows_affected() != 1 {
        return Err(jobs::Error::Conflict);
    }
    sqlx::query("INSERT INTO memory_write_reviews(id,candidate_id,actor_id,action,payload) VALUES($1,$2,$3,$4,$5)")
        .bind(Uuid::new_v4()).bind(&c.id).bind(r.scope.actor_id).bind(status).bind(evidence).execute(&mut **tx).await?;
    Ok(())
}
