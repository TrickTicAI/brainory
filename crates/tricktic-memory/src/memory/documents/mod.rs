//! Owner supplied document excerpts. The active Metrix authority remains selected
//! until the memory cutover gate; this leaf runs only through OwnedFixture.
use crate::memory::{
    domain::raw_secret_signal,
    store::items::{Error, ItemStore, Result},
};
use hmac::{Hmac, Mac};
use memory_protocol::{
    memory::{ActorKind, Fence, Mode, Scope},
    Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::Row;

pub mod family;
mod http;
#[cfg(test)]
mod tests;

pub const VERSION: u32 = 1;
const MAX_TEXT_CHARS: usize = 500_000;
const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
const MAX_CHUNKS: usize = 300;

#[derive(Clone)]
pub struct Documents {
    pub store: ItemStore,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub source_kind: String,
    pub source_ref: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub version: u32,
    pub source_kind: String,
    pub source_ref: String,
    pub media_type: String,
    pub title: String,
    pub source_sha256: String,
    pub text: String,
    pub chunk_chars: usize,
    pub review_policy: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Receipt {
    pub id: Uuid,
    pub chunk_count: usize,
    pub handoff_ids: Vec<Uuid>,
    pub review_policy: String,
    pub replayed: bool,
}
struct Chunk {
    start: i32,
    end: i32,
    text: String,
}

fn source_valid(s: &Source) -> bool {
    if s.source_ref.is_empty()
        || s.source_ref.len() > 600
        || raw_secret_signal(&s.source_ref).is_some()
        || s.source_ref.chars().any(char::is_control)
        || s.source_ref.contains(['\0', '\\'])
    {
        return false;
    }
    match s.source_kind.as_str() {
        "path" => {
            s.source_ref.starts_with('/')
                && !s.source_ref.split('/').any(|c| c == "." || c == "..")
                && !s.source_ref.contains("//")
        }
        "url" => reqwest::Url::parse(&s.source_ref).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.host_str().is_some()
                && u.username().is_empty()
                && u.password().is_none()
                && u.fragment().is_none()
                && u.query_pairs().all(|(name, _)| {
                    let name = name.to_ascii_lowercase();
                    ![
                        "token",
                        "key",
                        "secret",
                        "auth",
                        "password",
                        "sig",
                        "credential",
                        "session",
                    ]
                    .iter()
                    .any(|word| name.contains(word))
                })
        }),
        _ => false,
    }
}
fn source_ids(secret: Uuid, s: &Source, sha: &str) -> Result<(String, String, Uuid, Uuid)> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|_| Error::Invalid)?;
    mac.update(s.source_kind.as_bytes());
    mac.update(&[0]);
    mac.update(s.source_ref.as_bytes());
    let source = mac.finalize().into_bytes();
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|_| Error::Invalid)?;
    mac.update(&source);
    mac.update(&[0]);
    mac.update(sha.as_bytes());
    let version = mac.finalize().into_bytes();
    let lineage = Uuid::from_bytes(source[..16].try_into().map_err(|_| Error::Invalid)?);
    let incarnation = Uuid::from_bytes(version[..16].try_into().map_err(|_| Error::Invalid)?);
    Ok((
        hex::encode(source),
        hex::encode(version),
        lineage,
        incarnation,
    ))
}
fn chunks(text: &str, max: usize) -> Result<Vec<Chunk>> {
    if !(500..=1900).contains(&max) {
        return Err(Error::Invalid);
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut cursor = 0;
    while cursor < chars.len() {
        while cursor < chars.len() && chars[cursor].is_whitespace() {
            cursor += 1;
        }
        if cursor == chars.len() {
            break;
        }
        let hard = (cursor + max).min(chars.len());
        let mut end = hard;
        if hard < chars.len() {
            let minimum = cursor + max / 2;
            for separator in ['\n', ' '] {
                if let Some(at) = (minimum..hard).rev().find(|&i| chars[i] == separator) {
                    end = end.min(at);
                    break;
                }
            }
            if end <= cursor {
                end = hard;
            }
        }
        let mut trimmed = end;
        while trimmed > cursor && chars[trimmed - 1].is_whitespace() {
            trimmed -= 1;
        }
        if trimmed == cursor {
            trimmed = hard;
        }
        out.push(Chunk {
            start: i32::try_from(cursor).map_err(|_| Error::Invalid)?,
            end: i32::try_from(trimmed).map_err(|_| Error::Invalid)?,
            text: chars[cursor..trimmed].iter().collect(),
        });
        if out.len() > MAX_CHUNKS {
            return Err(Error::Invalid);
        }
        cursor = end.max(trimmed);
    }
    if out.is_empty() {
        return Err(Error::Invalid);
    }
    Ok(out)
}
fn valid_input(input: &Input) -> Result<Vec<Chunk>> {
    let source = Source {
        source_kind: input.source_kind.clone(),
        source_ref: input.source_ref.clone(),
    };
    if input.version != VERSION
        || !source_valid(&source)
        || !matches!(
            input.media_type.as_str(),
            "text" | "markdown" | "pdf" | "html"
        )
        || (input.media_type == "html" && input.source_kind != "url")
        || input.review_policy != "owner_required"
        || input.title.is_empty()
        || input.title.chars().count() > 220
        || input.title.chars().any(char::is_control)
        || input.source_sha256.len() != 64
        || !input
            .source_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || input.text.chars().count() > MAX_TEXT_CHARS
        || input.text.len() > MAX_TEXT_BYTES
        || input.text.trim() != input.text
        || input.text.contains(['\r', '\0'])
        || raw_secret_signal(&input.title).is_some()
        || raw_secret_signal(&input.text).is_some()
    {
        return Err(Error::Invalid);
    }
    chunks(&input.text, input.chunk_chars)
}
async fn excluded(a: &mut crate::memory::store::items::Access, s: &Source) -> Result<bool> {
    let denied:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_document_exclusions WHERE tenant_id=$1 AND scope_id=ANY($2) AND source_kind=$3 AND ((match_kind='exact' AND pattern=$4) OR (match_kind='prefix' AND starts_with($4,pattern)) OR (match_kind='glob' AND $4 ~ pattern_regex)))")
        .bind(a.scope.tenant_id).bind(vec![a.scope.tenant_id,a.scope.binding_id])
        .bind(&s.source_kind).bind(&s.source_ref).fetch_one(&mut *a.tx).await?;
    Ok(denied)
}
impl Documents {
    pub fn new(store: ItemStore) -> Self {
        Self { store }
    }
    /// A content-free read gate. Clients call this before local reads/network
    /// requests, after download, and after extraction. No rows are written.
    pub async fn admit(&self, scope: &Scope, fence: &Fence, source: Source) -> Result<Value> {
        if !source_valid(&source) || scope.actor_kind != ActorKind::Owner {
            return Err(Error::Denied);
        }
        let mut a = self.store.access(scope, fence, "remember", true).await?;
        a.learning()?;
        if excluded(&mut a, &source).await? {
            return Err(Error::Denied);
        }
        let out = serde_json::json!({"admitted":true,"policy_epochs":fence.policy_epochs,
            "deletion_watermark":fence.deletion_watermark,"mode":"learn"});
        a.commit().await?;
        Ok(out)
    }
    /// Verify all normalized text before the first write. Source, request and
    /// every excerpt commit in one transaction under the current policy lock.
    pub async fn ingest(
        &self,
        scope: &Scope,
        fence: &Fence,
        key: &str,
        input: Input,
    ) -> Result<Receipt> {
        if key.is_empty()
            || key.len() > 128
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
            || scope.actor_kind != ActorKind::Owner
            || fence.mode != Mode::Learn
            || fence.paused
        {
            return Err(Error::Denied);
        }
        let chunks = valid_input(&input)?;
        let source = Source {
            source_kind: input.source_kind.clone(),
            source_ref: input.source_ref.clone(),
        };
        let mut a = self.store.access(scope, fence, "remember", true).await?;
        a.learning()?;
        if excluded(&mut a, &source).await? {
            return Err(Error::Denied);
        }
        let (source_mac, version_mac, lineage, incarnation) =
            source_ids(a.secret, &source, &input.source_sha256)?;
        let erased:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=$2 OR source_incarnation=$3))")
            .bind(scope.tenant_id).bind(lineage).bind(incarnation).fetch_one(&mut *a.tx).await?;
        if erased {
            return Err(Error::Denied);
        }
        let mut mac =
            Hmac::<Sha256>::new_from_slice(a.secret.as_bytes()).map_err(|_| Error::Invalid)?;
        mac.update(&serde_json::to_vec(&input)?);
        let digest = hex::encode(mac.finalize().into_bytes());
        let previous:Option<(Uuid,Option<String>)>=sqlx::query_as("SELECT source_id,request_mac FROM memory_document_requests WHERE binding_id=$1 AND actor_id=$2 AND authority_epoch=$3 AND request_key=$4")
            .bind(scope.binding_id).bind(scope.actor_id).bind(scope.authority_epoch).bind(key)
            .fetch_optional(&mut *a.tx).await?;
        if previous
            .as_ref()
            .is_some_and(|(_, mac)| mac.as_deref() != Some(&digest))
        {
            return Err(Error::Conflict);
        }
        let existing:Option<(Uuid,bool,i32,Vec<i64>,i64)>=sqlx::query_as("SELECT id,erased,chunk_count,policy_epochs,deletion_watermark FROM memory_document_sources WHERE binding_id=$1 AND actor_id=$2 AND version_mac=$3 FOR UPDATE")
            .bind(scope.binding_id).bind(scope.actor_id).bind(&version_mac).fetch_optional(&mut *a.tx).await?;
        let (id, replayed) = if let Some((id, erased, count, epochs, watermark)) = existing {
            if erased || count != i32::try_from(chunks.len()).map_err(|_| Error::Invalid)? {
                return Err(Error::Denied);
            }
            let saved:Vec<(Option<String>,String,Option<String>)>=sqlx::query_as("SELECT excerpt_sha256,delivery_state,safe_failure FROM memory_document_handoffs WHERE source_id=$1 ORDER BY chunk_index")
                .bind(id).fetch_all(&mut *a.tx).await?;
            if saved.len() != chunks.len()
                || saved
                    .iter()
                    .zip(&chunks)
                    .any(|((hash, state, reason), chunk)| {
                        hash.as_ref().is_some_and(|value| {
                            value != &hex::encode(Sha256::digest(chunk.text.as_bytes()))
                        }) || hash.is_none()
                            && !(state == "failed" && reason.as_deref() == Some("policy_changed"))
                    })
            {
                return Err(Error::Conflict);
            }
            let mut changed = false;
            if epochs != fence.policy_epochs || watermark != fence.deletion_watermark {
                if previous.is_some() {
                    return Err(Error::Conflict);
                }
                sqlx::query("UPDATE memory_document_sources SET policy_epochs=$2,deletion_watermark=$3 WHERE id=$1")
                    .bind(id).bind(&fence.policy_epochs).bind(fence.deletion_watermark)
                    .execute(&mut *a.tx).await?;
                changed = true;
            }
            if previous.is_none() {
                for (index, chunk) in chunks.iter().enumerate() {
                    if saved[index].1 == "failed" {
                        let sha = hex::encode(Sha256::digest(chunk.text.as_bytes()));
                        sqlx::query("UPDATE memory_document_handoffs SET excerpt=$3,excerpt_sha256=$4,delivery_state='queued',safe_failure=NULL WHERE source_id=$1 AND chunk_index=$2 AND delivery_state='failed'")
                            .bind(id).bind(i32::try_from(index).map_err(|_|Error::Invalid)?)
                            .bind(&chunk.text).bind(sha).execute(&mut *a.tx).await?;
                        changed = true;
                    }
                }
            }
            if changed {
                a.advance().await?;
            }
            (id, true)
        } else {
            let id = Uuid::new_v4();
            let fingerprint = format!("sha256:{}", input.source_sha256);
            sqlx::query("INSERT INTO memory_document_sources(id,tenant_id,binding_id,actor_id,source_mac,version_mac,lineage,incarnation,source_kind,source_ref,media_type,title,fingerprint,policy_epochs,deletion_watermark,chunk_count) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)")
                .bind(id).bind(scope.tenant_id).bind(scope.binding_id).bind(scope.actor_id)
                .bind(source_mac).bind(version_mac).bind(lineage).bind(incarnation)
                .bind(&input.source_kind).bind(&input.source_ref).bind(&input.media_type).bind(&input.title)
                .bind(fingerprint).bind(&fence.policy_epochs).bind(fence.deletion_watermark)
                .bind(i32::try_from(chunks.len()).map_err(|_|Error::Invalid)?)
                .execute(&mut *a.tx).await?;
            for (index, chunk) in chunks.iter().enumerate() {
                let sha = hex::encode(Sha256::digest(chunk.text.as_bytes()));
                sqlx::query("INSERT INTO memory_document_handoffs(id,source_id,chunk_index,char_start,char_end,excerpt,excerpt_sha256) VALUES($1,$2,$3,$4,$5,$6,$7)")
                    .bind(Uuid::new_v4()).bind(id).bind(i32::try_from(index).map_err(|_|Error::Invalid)?)
                    .bind(chunk.start).bind(chunk.end).bind(&chunk.text).bind(sha)
                    .execute(&mut *a.tx).await?;
            }
            a.advance().await?;
            (id, false)
        };
        if previous.is_none() {
            sqlx::query("INSERT INTO memory_document_requests(binding_id,actor_id,authority_epoch,request_key,request_mac,source_id) VALUES($1,$2,$3,$4,$5,$6)")
                .bind(scope.binding_id).bind(scope.actor_id).bind(scope.authority_epoch).bind(key).bind(digest).bind(id)
                .execute(&mut *a.tx).await?;
        }
        let handoff_ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM memory_document_handoffs WHERE source_id=$1 ORDER BY chunk_index",
        )
        .bind(id)
        .fetch_all(&mut *a.tx)
        .await?;
        a.commit().await?;
        Ok(Receipt {
            id,
            chunk_count: chunks.len(),
            handoff_ids,
            review_policy: "owner_required".into(),
            replayed,
        })
    }
}
