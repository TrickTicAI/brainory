//! Attested source metadata inside an already admitted transaction. Client
//! operations derive their agent owner from the installed credential, never from
//! an owner Scope supplied as a replacement source actor. No capture is admitted.
use super::*;
use crate::memory::store::items::Access;
use memory_protocol::memory::ActorKind;

pub(super) fn validate_source(scope: &Scope, s: &AttestedSource) -> Result<()> {
    if Some(s.observation.repository_id) != capture_repository(scope)
        || s.observation.source_sequence < 0
        || !["claude", "codex", "muse", "agy"].contains(&s.agent.as_str())
        || s.observation.commit_oid.as_ref().is_some_and(|v| {
            ![40, 64].contains(&v.len()) || !v.bytes().all(|b| b.is_ascii_hexdigit())
        })
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(super) async fn register_admitted(a: &mut Access, s: AttestedSource) -> Result<Uuid> {
    let scope = a.scope.clone();
    register(a, &scope, s).await
}
pub(super) async fn observe_admitted(a: &mut Access, source: Uuid, o: Observation) -> Result<()> {
    let scope = a.scope.clone();
    observe(a, &scope, source, o, None).await
}

/// Grant IDs and actor fields are taken only from this locked current client.
async fn installed_agent(
    a: &mut Access,
    client: Uuid,
    daemon: Uuid,
) -> Result<(Scope, Uuid, Uuid)> {
    let row=sqlx::query("SELECT g.*,c.host_id FROM memory_clients c JOIN memory_facade_grants g ON g.id=c.credential_id AND g.binding_id=c.binding_id WHERE c.id=$1 AND c.binding_id=$2 AND c.daemon_id=$3 AND NOT c.erased AND NOT c.revoked AND g.actor_kind='agent' AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() AND security_authority_current(g.security_generation) AND EXISTS(SELECT 1 FROM memory_client_credentials k WHERE k.client_id=c.id AND k.grant_id=g.id) FOR UPDATE OF c FOR SHARE OF g")
        .bind(client).bind(a.scope.binding_id).bind(daemon).fetch_optional(&mut *a.tx).await?.ok_or(Error::Denied)?;
    let mut scope = a.scope.clone();
    scope.actor_id = row.try_get("actor_id")?;
    scope.actor_kind = ActorKind::Agent;
    scope.grant_revision = row.try_get("revision")?;
    scope.capabilities = row.try_get("capabilities")?;
    scope.sensitivities = row.try_get("sensitivities")?;
    scope.read_only = row.try_get("read_only")?;
    if scope.read_only || !scope.capabilities.iter().any(|cap| cap == "remember") {
        return Err(Error::Denied);
    }
    a.constrain_deadline(row.try_get("expires_at")?);
    Ok((scope, row.try_get("id")?, row.try_get("host_id")?))
}

pub(in crate::memory) async fn register_client(
    a: &mut Access,
    client: Uuid,
    daemon: Uuid,
    s: AttestedSource,
) -> Result<(Uuid, Uuid)> {
    let (scope, grant, host) = installed_agent(a, client, daemon).await?;
    if s.observation.host_id != host {
        return Err(Error::Denied);
    }
    let source = register(a, &scope, s).await?;
    Ok((source, grant))
}
pub(in crate::memory) async fn observe_client(
    a: &mut Access,
    client: Uuid,
    daemon: Uuid,
    source: Uuid,
    o: Observation,
) -> Result<()> {
    let (scope, _, host) = installed_agent(a, client, daemon).await?;
    if o.host_id != host || Some(o.repository_id) != capture_repository(&scope) {
        return Err(Error::Denied);
    }
    observe(a, &scope, source, o, Some((client, daemon))).await
}

async fn register(a: &mut Access, scope: &Scope, s: AttestedSource) -> Result<Uuid> {
    validate_source(scope, &s)?;
    // Stable session/incarnation identity makes interrupted host enrollment
    // resumable, including a source committed before the workspace receipt.
    // Changed payloads and erased incarnations never reuse this identity.
    let prior: Option<(Uuid, Value, bool)> = sqlx::query_as("SELECT id,jsonb_build_object('session_id',session_id,'observation',observation,'agent',agent,'client_version',client_version,'run_id',run_id,'incarnation',incarnation,'lineage',lineage,'excluded',excluded,'internal',internal),erased FROM memory_capture_sources WHERE binding_id=$1 AND actor_id=$2 AND session_id=$3 AND incarnation=$4")
            .bind(scope.binding_id).bind(scope.actor_id).bind(s.session_id).bind(s.incarnation).fetch_optional(&mut *a.tx).await?;
    if let Some((id, prior, erased)) = prior {
        if erased {
            return Err(Error::Denied);
        }
        if prior != serde_json::to_value(&s)? {
            return Err(Error::Conflict);
        }
        return Ok(id);
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,run_id,incarnation,lineage,excluded,internal,client_version) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)")
            .bind(id).bind(scope.binding_id).bind(scope.actor_id).bind(s.session_id).bind(s.observation.host_id).bind(s.observation.workspace_id).bind(s.observation.repository_id).bind(serde_json::to_value(s.observation)?).bind(s.agent).bind(s.run_id).bind(s.incarnation).bind(s.lineage).bind(s.excluded).bind(s.internal).bind(i32::try_from(s.client_version).map_err(|_|Error::Invalid)?).execute(&mut *a.tx).await?;
    Ok(id)
}
async fn observe(
    a: &mut Access,
    scope: &Scope,
    source: Uuid,
    o: Observation,
    client: Option<(Uuid, Uuid)>,
) -> Result<()> {
    if let Some((client, daemon)) = client {
        // Repeat membership in the same state-locked transaction as the
        // observation write; rotation/rebinding between adapter calls loses.
        let current:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_clients c JOIN memory_facade_grants g ON g.id=c.credential_id WHERE c.id=$1 AND c.binding_id=$2 AND c.daemon_id=$3 AND NOT c.erased AND NOT c.revoked AND g.actor_id=$4 AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() AND security_authority_current(g.security_generation) AND EXISTS(SELECT 1 FROM jsonb_each(c.workspaces) w WHERE w.value->>'source_id'=$5))")
                .bind(client).bind(scope.binding_id).bind(daemon).bind(scope.actor_id).bind(source.to_string()).fetch_one(&mut *a.tx).await?;
        if !current {
            return Err(Error::Denied);
        }
    }
    let prior:Value=sqlx::query_scalar("SELECT observation FROM memory_capture_sources WHERE id=$1 AND binding_id=$2 AND actor_id=$3 AND NOT erased FOR UPDATE")
            .bind(source).bind(scope.binding_id).bind(scope.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
    let prior: Observation = serde_json::from_value(prior)?;
    if prior == o {
        return Ok(());
    }
    if prior.repository_id != o.repository_id
        || prior.workspace_id != o.workspace_id
        || prior.host_id != o.host_id
        || o.source_sequence <= prior.source_sequence
        || o.id == prior.id
        || o.commit_oid.as_ref().is_some_and(|v| {
            ![40, 64].contains(&v.len()) || !v.bytes().all(|b| b.is_ascii_hexdigit())
        })
    {
        return Err(Error::Denied);
    }
    sqlx::query("UPDATE memory_capture_sources SET observation=$2,fence=NULL WHERE id=$1")
        .bind(source)
        .bind(serde_json::to_value(o)?)
        .execute(&mut *a.tx)
        .await?;
    sqlx::query("UPDATE memory_capture_admissions SET revoked=true WHERE source_id=$1")
        .bind(source)
        .execute(&mut *a.tx)
        .await?;
    a.advance().await?;
    Ok(())
}
