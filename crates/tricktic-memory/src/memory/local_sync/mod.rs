//! Authorized local ingress. Attestation has no caller-facing registration route.
//! Only an isolated owned adapter selects this leaf until the cutover gate.
use crate::memory::{
    domain::*,
    store::items::{Access, Error, ItemStore, Result},
};
use hmac::{Hmac, Mac};
use memory_protocol::{
    memory::{ActorKind, Fence, Scope},
    Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use sqlx::Row;
mod admission;
mod apply;
pub mod credentials;
pub mod family;
mod http;
#[cfg(test)]
mod tests;

pub const VERSION: u32 = 1;
pub const INGRESS_CAPABILITY: &str = "memory.local_sync";
pub(super) fn capability(s: &Scope) -> &'static str {
    if s.actor_kind == ActorKind::Owner {
        "memory.manage_content"
    } else {
        INGRESS_CAPABILITY
    }
}
#[derive(Clone)]
pub struct LocalSync {
    pub store: ItemStore,
}
/// Authenticated host adapter supplies canonical owner-home path/file identity,
/// attested checkout incarnation and explicit owner authorization of this ingress.
/// A browser path, agent-supplied trust label or discovery slug cannot attest it.
pub struct AttestedRoot {
    pub observation: Observation,
    pub directory: String,
    pub workspace_root: String,
    pub directory_file_id: String,
    pub owner_authorized: bool,
}
/// EX-15: a memory directory in a host home, registered through the host's
/// owner-authorized local-sync grant. The service derives the observation from
/// the authenticated credential; the host supplies only canonical paths and
/// the directory's file identity. The root applies to the whole binding.
pub struct HostRoot {
    pub observation: Observation,
    pub directory: String,
    pub workspace_root: String,
    pub directory_file_id: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathRequest {
    pub root_id: Uuid,
    pub path: String,
    pub review: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub source_sha256: String,
    pub title: String,
    pub summary: String,
    pub content: String,
    pub memory_type: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub admission_id: Uuid,
    pub file: Option<File>,
    pub include_user: bool,
    /// EX-79: a one-time import of built-in agent notes asks the service to
    /// skip a new note that repeats a loaded instruction or an active memory.
    /// Absent for ordinary sync, which keeps its exact request bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedupe: Option<Dedupe>,
}
/// Content-free fingerprints (`automatic::fingerprint`) of the instruction
/// files the note's workspace loads; no instruction text reaches the service.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dedupe {
    pub instruction_fingerprints: Vec<String>,
}
pub(super) fn valid_dedupe(d: &Dedupe) -> Result<()> {
    if d.instruction_fingerprints.len() > 512
        || d.instruction_fingerprints.iter().any(|h| {
            h.len() != 64
                || !h
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Receipt {
    pub id: Uuid,
    pub source_id: Uuid,
    pub item_id: Option<String>,
    pub disposition: String,
    pub source_revision: i64,
    pub replayed: bool,
}
pub(super) fn mac(secret: Uuid, payload: &[u8]) -> Result<String> {
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|_| Error::Invalid)?;
    m.update(payload);
    Ok(hex::encode(m.finalize().into_bytes()))
}
pub(super) fn identity(secret: Uuid, payload: &[u8]) -> Result<Uuid> {
    let bytes = hex::decode(mac(secret, payload)?).map_err(|_| Error::Invalid)?;
    Ok(Uuid::from_bytes(
        bytes[..16].try_into().map_err(|_| Error::Invalid)?,
    ))
}
pub(super) fn valid_path(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 4096
        && !path.contains(['\\', '\0'])
        && !path.chars().any(char::is_control)
        && !path.contains("//")
        && !path.split('/').any(|p| p == "." || p == "..")
        && raw_secret_signal(path).is_none()
}
pub(super) fn valid_file(file: &File) -> Result<()> {
    if file.source_sha256.len() != 64
        || !file
            .source_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || file.content.trim().is_empty()
        || file.content.chars().count() > 20_000
        || file.title.trim().is_empty()
        || file.title.chars().count() > 220
        || file.summary.chars().count() > 800
        || file.memory_type.is_empty()
        || file.memory_type.len() > 128
        || file.memory_type != file.memory_type.trim().to_lowercase()
        || file.memory_type.chars().any(char::is_control)
        || raw_secret_signal(&file.memory_type).is_some()
        || [&file.content, &file.title, &file.summary]
            .iter()
            .any(|v| v.contains('\0') || raw_secret_signal(v).is_some())
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
pub(super) async fn root(a: &mut Access, id: Uuid, owner: bool) -> Result<sqlx::postgres::PgRow> {
    sqlx::query("SELECT * FROM memory_local_roots WHERE id=$1 AND binding_id=$2 AND NOT retired AND ($3 OR actor_id=$4) FOR UPDATE")
        .bind(id).bind(a.scope.binding_id).bind(owner).bind(a.scope.actor_id)
        .fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)
}
pub(super) async fn excluded(
    a: &mut Access,
    root: &sqlx::postgres::PgRow,
    path: &str,
) -> Result<bool> {
    let o: Observation = serde_json::from_value(root.try_get("observation")?)?;
    let relative = std::path::Path::new(path)
        .strip_prefix(root.try_get::<&str, _>("directory")?)
        .map_err(|_| Error::Denied)?
        .to_str()
        .ok_or(Error::Invalid)?;
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_local_exclusions WHERE tenant_id=$1 AND scope_id=ANY($2) AND (repository_id IS NULL OR repository_id=$3) AND (workspace_id IS NULL OR workspace_id=$4) AND ((match_kind='exact' AND pattern=$5) OR (match_kind='prefix' AND starts_with($5,pattern)))) OR EXISTS(SELECT 1 FROM memory_document_exclusions WHERE tenant_id=$1 AND scope_id=ANY($2) AND source_kind='path' AND ((match_kind='exact' AND pattern=$6) OR (match_kind='prefix' AND starts_with($6,pattern)) OR (match_kind='glob' AND $6 ~ pattern_regex)))")
        .bind(a.scope.tenant_id).bind(vec![a.scope.tenant_id,a.scope.binding_id]).bind(o.repository_id).bind(o.workspace_id).bind(relative).bind(path).fetch_one(&mut *a.tx).await?)
}
impl LocalSync {
    pub fn new(store: ItemStore) -> Self {
        Self { store }
    }
    pub async fn register_attested(&self, s: &Scope, f: &Fence, r: AttestedRoot) -> Result<Uuid> {
        if !r.owner_authorized
            || !valid_path(&r.directory)
            || !valid_path(&r.workspace_root)
            || r.directory_file_id.is_empty()
            || r.directory_file_id.len() > 128
            || Some(r.observation.repository_id) != s.repository_id
            || r.observation.source_sequence < 0
            || r.observation.commit_oid.as_ref().is_some_and(|o| {
                ![40, 64].contains(&o.len()) || !o.bytes().all(|b| b.is_ascii_hexdigit())
            })
        {
            return Err(Error::Denied);
        }
        let mut a = self.store.access(s, f, capability(s), false).await?;
        let id = Uuid::new_v4();
        // Reinstallation uses the same root ID, but a new observation retires
        // automatic admissions. Reused paths with a new workspace stay distinct.
        let id:Uuid=sqlx::query_scalar("INSERT INTO memory_local_roots(id,binding_id,actor_id,host_id,workspace_id,observation,directory,directory_file_id,workspace_root) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT(binding_id,actor_id,host_id,workspace_id,directory) DO UPDATE SET observation=EXCLUDED.observation,directory_file_id=EXCLUDED.directory_file_id,workspace_root=EXCLUDED.workspace_root,fence=NULL,last_seen=NULL RETURNING id")
            .bind(id).bind(s.binding_id).bind(s.actor_id).bind(r.observation.host_id).bind(r.observation.workspace_id).bind(serde_json::to_value(&r.observation)?).bind(r.directory).bind(r.directory_file_id).bind(r.workspace_root).fetch_one(&mut *a.tx).await?;
        sqlx::query("UPDATE memory_local_sources SET requires_review=true WHERE root_id=$1")
            .bind(id)
            .execute(&mut *a.tx)
            .await?;
        sqlx::query("UPDATE memory_local_admissions SET revoked=true WHERE source_id IN (SELECT id FROM memory_local_sources WHERE root_id=$1)").bind(id).execute(&mut *a.tx).await?;
        a.commit().await?;
        Ok(id)
    }
    /// Idempotent for an unchanged directory. A replaced directory or changed
    /// workspace is a new observation: its sources require review again.
    pub async fn register_host(&self, s: &Scope, f: &Fence, r: HostRoot) -> Result<Value> {
        if s.actor_kind == ActorKind::Owner
            || !valid_path(&r.directory)
            || !valid_path(&r.workspace_root)
            || r.directory_file_id.is_empty()
            || r.directory_file_id.len() > 128
            || r.directory_file_id.chars().any(char::is_control)
            || Some(r.observation.repository_id) != crate::memory::capture::capture_repository(s)
        {
            return Err(Error::Denied);
        }
        let mut a = self.store.access(s, f, INGRESS_CAPABILITY, false).await?;
        let observation = serde_json::to_value(&r.observation)?;
        let existing:Option<(Uuid,Value,String,String,bool,bool)>=sqlx::query_as("SELECT id,observation,directory_file_id,workspace_root,binding_wide,retired FROM memory_local_roots WHERE binding_id=$1 AND actor_id=$2 AND host_id=$3 AND workspace_id=$4 AND directory=$5 FOR UPDATE")
            .bind(s.binding_id).bind(s.actor_id).bind(r.observation.host_id).bind(r.observation.workspace_id).bind(&r.directory).fetch_optional(&mut *a.tx).await?;
        let id = match existing {
            Some((_, _, _, _, _, true)) => return Err(Error::NotFound),
            Some((id, o, file, workspace, true, false))
                if o == observation
                    && file == r.directory_file_id
                    && workspace == r.workspace_root =>
            {
                id
            }
            Some((id, ..)) => {
                sqlx::query("UPDATE memory_local_roots SET observation=$2,directory_file_id=$3,workspace_root=$4,binding_wide=true,fence=NULL,last_seen=NULL WHERE id=$1")
                    .bind(id).bind(&observation).bind(&r.directory_file_id).bind(&r.workspace_root).execute(&mut *a.tx).await?;
                sqlx::query(
                    "UPDATE memory_local_sources SET requires_review=true WHERE root_id=$1",
                )
                .bind(id)
                .execute(&mut *a.tx)
                .await?;
                sqlx::query("UPDATE memory_local_admissions SET revoked=true WHERE source_id IN (SELECT id FROM memory_local_sources WHERE root_id=$1)").bind(id).execute(&mut *a.tx).await?;
                id
            }
            None => {
                let count:i64=sqlx::query_scalar("SELECT count(*) FROM memory_local_roots WHERE binding_id=$1 AND actor_id=$2 AND NOT retired")
                    .bind(s.binding_id).bind(s.actor_id).fetch_one(&mut *a.tx).await?;
                if count >= 128 {
                    return Err(Error::Incomplete);
                }
                sqlx::query_scalar("INSERT INTO memory_local_roots(id,binding_id,actor_id,host_id,workspace_id,observation,directory,directory_file_id,workspace_root,binding_wide) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,true) RETURNING id")
                    .bind(Uuid::new_v4()).bind(s.binding_id).bind(s.actor_id).bind(r.observation.host_id).bind(r.observation.workspace_id).bind(&observation).bind(&r.directory).bind(&r.directory_file_id).bind(&r.workspace_root).fetch_one(&mut *a.tx).await?
            }
        };
        let root: Value = sqlx::query_scalar(
            "SELECT to_jsonb(r)-'fence'-'last_seen'-'actor_id' FROM memory_local_roots r WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&mut *a.tx)
        .await?;
        a.commit().await?;
        Ok(json!({"version":VERSION,"root":root}))
    }
    pub async fn roots(&self, s: &Scope, f: &Fence) -> Result<Value> {
        let owner = s.actor_kind == ActorKind::Owner;
        let mut a = self
            .store
            .access(
                s,
                f,
                if owner {
                    "memory.manage_content"
                } else {
                    INGRESS_CAPABILITY
                },
                false,
            )
            .await?;
        let roots:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(r)-'fence'-'last_seen'-'actor_id' FROM memory_local_roots r WHERE binding_id=$1 AND NOT retired AND ($2 OR actor_id=$3) ORDER BY id LIMIT 129")
            .bind(s.binding_id).bind(owner).bind(s.actor_id).fetch_all(&mut *a.tx).await?;
        if roots.len() > 128 {
            return Err(Error::Incomplete);
        }
        a.commit().await?;
        Ok(json!({"version":VERSION,"roots":roots}))
    }
}
