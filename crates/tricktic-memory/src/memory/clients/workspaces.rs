//! Host-attested capture binding. No browser/agent route accepts this payload.
use super::*;
use crate::memory::{
    capture::attested,
    store::items::{once_more_after_deadlock, Access},
};
pub use memory_protocol::memory::integration::AttestedWorkspace;

impl Fleet {
    pub async fn observe_workspace(
        &self,
        s: &Scope,
        f: &Fence,
        client: Uuid,
        daemon: Uuid,
        source: Uuid,
        observation: memory_protocol::memory::integration::Observation,
    ) -> Result<()> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", true)
            .await?;
        attested::observe_client(&mut a, client, daemon, source, observation).await?;
        a.commit().await
    }
    pub async fn bind_workspace(
        &self,
        s: &Scope,
        f: &Fence,
        client: Uuid,
        daemon: Uuid,
        w: AttestedWorkspace,
    ) -> Result<Uuid> {
        validate(&w)?;
        once_more_after_deadlock(|| async {
            let mut a = self
                .store
                .access(s, f, "memory.manage_clients", true)
                .await?;
            let id = bind_admitted(&mut a, client, daemon, w.clone()).await?;
            a.commit().await?;
            Ok(id)
        })
        .await
    }
}
fn validate(w: &AttestedWorkspace) -> Result<()> {
    if !w.root.starts_with('/')
        || w.root.len() > 4096
        || w.file_id.len() > 128
        || w.provider_session_id.is_empty()
        || w.provider_session_id.len() > 256
        || w.transcript_roots.len() > 16
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
/// Registration and the installed workspace map commit as one operation. No
/// acknowledged source can be orphaned by a failed map update or grant recheck.
pub(super) async fn bind_admitted(
    a: &mut Access,
    client: Uuid,
    daemon: Uuid,
    w: AttestedWorkspace,
) -> Result<Uuid> {
    validate(&w)?;
    let s = a.scope.clone();
    let row=sqlx::query("SELECT host_id,home,workspaces FROM memory_clients WHERE id=$1 AND binding_id=$2 AND daemon_id=$3 AND NOT erased AND NOT revoked FOR UPDATE")
        .bind(client).bind(s.binding_id).bind(daemon).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
    let home: Home = serde_json::from_value(row.try_get("home")?)?;
    if w.source.observation.host_id != row.try_get::<Uuid, _>("host_id")?
        || Some(w.source.observation.repository_id) != s.repository_id
        || w.transcript_roots
            .iter()
            .any(|p| !std::path::Path::new(p).starts_with(&home.path) || p.contains("/../"))
    {
        return Err(Error::Denied);
    }
    let workspaces: std::collections::BTreeMap<String, Workspace> =
        serde_json::from_value(row.try_get("workspaces")?)?;
    if workspaces.len() >= 128 && !workspaces.contains_key(&w.root) {
        return Err(Error::Unavailable);
    }
    let mut entry = Workspace {
        workspace_id: w.source.observation.workspace_id,
        repository_id: w.source.observation.repository_id,
        observation_id: w.source.observation.id,
        source_id: Uuid::nil(),
        session_id: w.provider_session_id,
        agent: w.source.agent.clone(),
        file_id: w.file_id,
        commit_oid: w.source.observation.commit_oid.clone(),
        dirty: w.source.observation.dirty,
    };
    let (source, grant) = attested::register_client(a, client, daemon, w.source).await?;
    entry.source_id = source;
    let (value,roots):(Value,Value)=sqlx::query_as("SELECT workspaces,transcript_roots FROM memory_clients WHERE id=$1 AND binding_id=$2 AND credential_id=$3 AND NOT revoked AND NOT erased FOR UPDATE")
        .bind(client).bind(s.binding_id).bind(grant).fetch_optional(&mut *a.tx).await?.ok_or(Error::Conflict)?;
    if value.get(&w.root) == Some(&serde_json::to_value(&entry)?)
        && roots == serde_json::to_value(&w.transcript_roots)?
    {
        return Ok(source);
    }
    let mut workspaces: std::collections::BTreeMap<String, Workspace> =
        serde_json::from_value(value)?;
    if workspaces.len() >= 128 && !workspaces.contains_key(&w.root) {
        return Err(Error::Unavailable);
    }
    workspaces.insert(w.root, entry);
    let n=sqlx::query("UPDATE memory_clients SET workspaces=$3,transcript_roots=$4,revision=revision+1 WHERE id=$1 AND binding_id=$2 AND credential_id=$5 AND NOT revoked AND NOT erased")
        .bind(client).bind(s.binding_id).bind(serde_json::to_value(workspaces)?).bind(serde_json::to_value(w.transcript_roots)?)
        .bind(grant).execute(&mut *a.tx).await?.rows_affected();
    if n != 1 {
        return Err(Error::Conflict);
    }
    Ok(source)
}
