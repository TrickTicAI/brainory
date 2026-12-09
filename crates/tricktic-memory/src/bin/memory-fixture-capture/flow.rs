use super::*;
use memory_protocol::{
    memory::{
        capture::{BoundaryRequest, Handoff},
        integration::{AttestedSource, AttestedWorkspace, Observation},
        retrieval::{Budget, Recall},
    },
    memory_client::{Action, Home},
};
use tricktic_memory::memory::{
    capture::Capture,
    clients::{AttestedHome, Fleet},
    retrieval::Retrieval,
};
const SUMMARY: &str = "Synthetic capture recovery checkpoint preserves acknowledged evidence.";
pub(super) fn fresh(p: &Principal) -> Receipt {
    Receipt {
        contract: CONTRACT.into(),
        seed_generation: Uuid::new_v4(),
        tenant: p.scope.tenant_id,
        original_binding: p.scope.binding_id,
        capture_binding: Uuid::new_v4(),
        repository: Uuid::new_v4(),
        installation: p.scope.installation_id,
        authority: p.scope.authority_id,
        authority_epoch: p.scope.authority_epoch,
        host: Uuid::new_v4(),
        daemon: Uuid::new_v4(),
        client: Uuid::nil(),
        source: Uuid::nil(),
        session: Uuid::new_v4(),
        workspace: Uuid::new_v4(),
        observation: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
        lineage: Uuid::new_v4(),
        generation: Uuid::new_v4(),
        agent_grant: Uuid::nil(),
        agent_actor: Uuid::nil(),
        owner_grants: vec![],
        command: Uuid::nil(),
        handoff: Uuid::nil(),
        admission: Uuid::nil(),
        pending_admission: Uuid::nil(),
        job: Uuid::nil(),
        recall: Uuid::nil(),
        start: 0,
        end: 0,
        cursor: 0,
        request_key: format!("fixture-{}", Uuid::new_v4()),
        parent_receipt_sha256: None,
        state_fingerprints: BTreeMap::new(),
        changed_tables: evidence::CHANGED_TABLES
            .iter()
            .map(|s| s.to_string())
            .collect(),
    }
}
pub(super) async fn seed(pool: &PgPool, p: &Principal) -> Result<Receipt> {
    let mut r = fresh(p);
    // Establish preservation evidence before any fixture authority is created.
    let before = super::rows::capture(pool).await?;
    let history = evidence::fingerprints(pool, &r).await?;
    let principals = principal::bootstrap(pool, p, r.capture_binding, r.repository, true).await?;
    r.owner_grants = principals.grants.clone();
    run(pool, &principals, &mut r, None).await?;
    principal::close(pool, &principals, r.agent_grant).await?;
    super::rows::seed_existing(
        &before,
        &super::rows::capture(pool).await?,
        r.original_binding,
    )?;
    r.state_fingerprints = evidence::fingerprints(pool, &r).await?;
    for key in ["original_versions", "original_sources"] {
        if r.state_fingerprints.get(key) != history.get(key) {
            bail!("original history changed during fixture seed");
        }
    }
    evidence::verify(pool, p, &r).await?;
    Ok(r)
}
pub(super) async fn resume(
    pool: &PgPool,
    p: &Principal,
    old: Receipt,
    parent_digest: &str,
) -> Result<Receipt> {
    let before = super::rows::capture(pool).await?;
    let retained = evidence::retained(pool, &old).await?;
    let principals =
        principal::bootstrap(pool, p, old.capture_binding, old.repository, false).await?;
    let mut r = old.clone();
    r.parent_receipt_sha256 = Some(parent_digest.into());
    r.generation = Uuid::new_v4();
    r.request_key = format!("fixture-{}", Uuid::new_v4());
    r.owner_grants = principals.grants.clone();
    run(pool, &principals, &mut r, Some(&old)).await?;
    principal::close(pool, &principals, r.agent_grant).await?;
    if evidence::retained(pool, &old).await? != retained {
        bail!("acknowledged fixture history changed");
    }
    r.state_fingerprints = evidence::fingerprints(pool, &r).await?;
    for key in ["original_versions", "original_sources"] {
        if r.state_fingerprints.get(key) != old.state_fingerprints.get(key) {
            bail!("original history changed");
        }
    }
    super::rows::resume_changes(&before, &super::rows::capture(pool).await?, &old, &r)?;
    evidence::verify(pool, p, &r).await?;
    Ok(r)
}
fn handoff(r: &Receipt, admission: Uuid, start: i64, end: i64) -> Handoff {
    Handoff {
        version: 1,
        admission_id: admission,
        source_id: r.source,
        generation: r.generation,
        start,
        end,
        phase: "checkpoint".into(),
        summary: SUMMARY.into(),
        files_touched: vec![],
        commands_run: vec![],
        usage: Value::Null,
        effort: Value::Null,
    }
}
async fn run(
    pool: &PgPool,
    p: &principal::Principals,
    r: &mut Receipt,
    old: Option<&Receipt>,
) -> Result<()> {
    let store = ItemStore::new(pool.clone(), AuthoritySelection::OwnedFixture);
    let fleet = Fleet::new(store.clone());
    if old.is_none() {
        r.client = fleet
            .enroll(
                &p.project,
                &p.project_fence,
                AttestedHome {
                    host: r.host,
                    daemon: r.daemon,
                    home: Home {
                        account: "fixture".into(),
                        path: "/synthetic/capture-recovery".into(),
                        uid: 1234,
                    },
                    authority_origin: "https://memory.example.invalid".into(),
                },
            )
            .await?;
    }
    fleet
        .connection(&p.project, &p.project_fence, r.host, r.daemon, true)
        .await?;
    let revision: i64 =
        sqlx::query_scalar("SELECT revision FROM memory_clients WHERE id=$1 AND binding_id=$2")
            .bind(r.client)
            .bind(r.capture_binding)
            .fetch_one(pool)
            .await?;
    let action = if old.is_some() {
        Action::Rotate
    } else {
        Action::Install
    };
    let key = format!("capture-{}", Uuid::new_v4());
    r.command = fleet
        .request(&p.project, &p.project_fence, r.host, action, revision, &key)
        .await?;
    if fleet
        .request(&p.project, &p.project_fence, r.host, action, revision, &key)
        .await?
        != r.command
    {
        bail!("client request retry differs");
    }
    let command = fleet
        .delivery(&p.project, &p.project_fence, r.command, r.daemon)
        .await?;
    let credential = command
        .credential
        .ok_or_else(|| anyhow::anyhow!("scoped credential missing"))?;
    r.agent_grant = credential.id;
    let token_matches:bool=sqlx::query_scalar("SELECT token_hash=$2 FROM memory_facade_grants WHERE id=$1 AND actor_kind='agent' AND credential_id=id AND revoked_at IS NULL")
        .bind(credential.id).bind(tricktic_memory::auth::hash_secret(&credential.token)).fetch_one(pool).await?;
    if !token_matches {
        bail!("scoped agent credential differs");
    }
    // Do not serialize, print or retain the delivered credential in a receipt.
    drop(credential);
    let agent = principal::agent(pool, &p.project, r.agent_grant).await?;
    r.agent_actor = agent.actor_id;
    let source = AttestedSource {
        session_id: r.session,
        observation: Observation {
            id: r.observation,
            repository_id: r.repository,
            workspace_id: r.workspace,
            host_id: r.host,
            commit_oid: Some("a".repeat(40)),
            branch_ref: None,
            dirty: false,
            source_sequence: 0,
        },
        agent: "codex".into(),
        client_version: 1,
        run_id: None,
        incarnation: r.incarnation,
        lineage: r.lineage,
        excluded: false,
        internal: false,
    };
    let bound = fleet
        .bind_workspace(
            &p.project,
            &p.project_fence,
            r.client,
            r.daemon,
            AttestedWorkspace {
                root: "/synthetic/capture-recovery/workspace".into(),
                file_id: "fixture-file-id".into(),
                provider_session_id: r.session.to_string(),
                transcript_roots: vec!["/synthetic/capture-recovery/transcripts".into()],
                source,
            },
        )
        .await?;
    if old.is_some() && bound != r.source {
        bail!("restored source identity changed");
    }
    r.source = bound;
    let capture = Capture::new(store.clone());
    if let Some(old) = old {
        let old_scope = principal::agent(pool, &p.project, old.agent_grant).await?;
        let old_result = capture
            .handoff(
                &old_scope,
                &p.project_fence,
                handoff(old, old.pending_admission, old.end, old.cursor),
            )
            .await;
        let new_result = capture
            .handoff(
                &agent,
                &p.project_fence,
                handoff(old, old.pending_admission, old.end, old.cursor),
            )
            .await;
        use tricktic_memory::memory::store::items::Error;
        if !matches!(old_result, Err(Error::NotFound | Error::Denied))
            || !matches!(new_result, Err(Error::NotFound | Error::Denied))
        {
            bail!("old capture authority was not denied");
        }
    }
    let skip = match old {
        Some(old) => old
            .cursor
            .checked_add(20)
            .filter(|v| v.checked_add(40).is_some())
            .ok_or_else(|| anyhow::anyhow!("capture cursor bound exceeded"))?,
        None => 0,
    };
    let initial = capture
        .boundary(
            &agent,
            &p.project_fence,
            BoundaryRequest {
                version: 1,
                source_id: r.source,
                observation_id: r.observation,
                generation: r.generation,
                end: skip,
                uncertain: true,
            },
        )
        .await?;
    if initial.admission_id.is_some() || initial.start != skip || initial.reason != "uncertain" {
        bail!("uncertain bytes were admitted");
    }
    let boundary = capture
        .boundary(
            &agent,
            &p.project_fence,
            BoundaryRequest {
                version: 1,
                source_id: r.source,
                observation_id: r.observation,
                generation: r.generation,
                end: skip + 20,
                uncertain: false,
            },
        )
        .await?;
    r.admission = boundary
        .admission_id
        .ok_or_else(|| anyhow::anyhow!("fresh capture not admitted"))?;
    r.start = boundary.start;
    r.end = boundary.end;
    if r.start != skip || r.end != skip + 20 {
        bail!("fresh capture span differs");
    }
    let request = handoff(r, r.admission, r.start, r.end);
    let accepted = capture
        .handoff_with_key(&agent, &p.project_fence, request.clone(), &r.request_key)
        .await?;
    let retry = capture
        .handoff_with_key(&agent, &p.project_fence, request.clone(), &r.request_key)
        .await?;
    if accepted.id != retry.id || accepted.replayed || !retry.replayed {
        bail!("capture retry duplicated evidence");
    }
    let mut altered = request;
    altered.summary.push_str(" changed");
    if !matches!(
        capture
            .handoff_with_key(&agent, &p.project_fence, altered, &r.request_key)
            .await,
        Err(tricktic_memory::memory::store::items::Error::Conflict)
    ) {
        bail!("changed request was accepted");
    }
    r.handoff = accepted.id;
    r.job = super::queue::enqueue(pool, &agent, &p.project_fence, r).await?;
    let pending = capture
        .boundary(
            &agent,
            &p.project_fence,
            BoundaryRequest {
                version: 1,
                source_id: r.source,
                observation_id: r.observation,
                generation: r.generation,
                end: r.end + 20,
                uncertain: false,
            },
        )
        .await?;
    r.pending_admission = pending
        .admission_id
        .ok_or_else(|| anyhow::anyhow!("pending span missing"))?;
    r.cursor = pending.end;
    r.recall = recall(pool, &store, &p.global, &p.global_fence).await?;
    Ok(())
}
async fn recall(pool: &PgPool, store: &ItemStore, scope: &Scope, fence: &Fence) -> Result<Uuid> {
    let title:String=sqlx::query_scalar("SELECT payload->>'title' FROM memory_item_versions WHERE binding_id=$1 AND is_latest AND status='active' AND payload IS NOT NULL AND payload->'applicability'->>'kind'='owner_preference' AND payload->>'kind'='semantic' ORDER BY id LIMIT 1")
        .bind(scope.binding_id).fetch_optional(pool).await?.ok_or_else(||anyhow::anyhow!("recallable original fixture absent"))?;
    let query = Recall {
        query: title.chars().take(200).collect(),
        budget: Budget {
            max_items: Some(20),
            max_tokens: Some(8000),
            ..Default::default()
        },
        include_content: false,
        ..Default::default()
    };
    let reply = Retrieval {
        store: store.clone(),
        provider: None,
    }
    .recall(scope, fence, query, false)
    .await?;
    if reply["memory_item_ids"]
        .as_array()
        .is_none_or(Vec::is_empty)
        || reply["semantic_available"] != false
        || reply["degraded"] != true
    {
        bail!("fixture lexical recall failed");
    }
    Ok(serde_json::from_value(reply["recall_id"].clone())?)
}
