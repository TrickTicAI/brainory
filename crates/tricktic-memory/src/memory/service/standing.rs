//! EX-162: the owner's standing instructions, across projects.
//!
//! `GET/PUT /standing-default` is the one account-wide switch and allowance:
//! every project without its own owner recall policy, and the global scope,
//! follow it. `GET /standing-instructions` lists this scope's designated
//! instructions and says where its delivery comes from; `POST` adds one. Edit
//! and remove stay on the existing owner item edit (`PATCH /items/{id}`), so
//! every version, receipt and review source is the one EX-129 already checks.
use super::*;
use crate::memory::store::items::{Access, Edit, Stored, VISIBLE};
use memory_protocol::memory::standing::{DurableInstruction, FIELD};

pub const VERSION: &str = "memory.standing-default/v1";
pub const LIST_VERSION: &str = "memory.standing-instructions/v1";
/// The same bound the delivery projection scans; more is reported, not cut.
const LIMIT: usize = 64;

pub(super) fn handles(path: &str) -> bool {
    path.ends_with("/standing-default") || path.ends_with("/standing-instructions")
}

fn owner(s: &Scope) -> Result<(), Error> {
    if s.actor_kind != ActorKind::Owner {
        return Err(Error::Denied);
    }
    Ok(())
}

async fn default_view(a: &mut Access) -> Result<Value, Error> {
    let row: Option<(bool, i32, i64)> = sqlx::query_as(
        "SELECT d.enabled,d.max_bytes,d.revision FROM memory_facade_bindings b JOIN memory_account_standing_defaults d ON d.account_id=b.account_id WHERE b.id=$1",
    )
    .bind(a.scope.binding_id)
    .fetch_optional(&mut *a.tx)
    .await?;
    // No row is revision 0: off, and the first save creates it.
    let (enabled, max_bytes, revision) = row.unwrap_or((false, 8000, 0));
    Ok(json!({"version":VERSION,"revision":revision,"enabled":enabled,"max_bytes":max_bytes}))
}

async fn delivery(a: &mut Access) -> Result<Value, Error> {
    let (enabled, policy): (bool, Option<Value>) = sqlx::query_as(
        "SELECT standing_brief_enabled,recall_composition_policy FROM memory_item_store_state WHERE binding_id=$1",
    )
    .bind(a.scope.binding_id)
    .fetch_one(&mut *a.tx)
    .await?;
    let (source, _) =
        crate::memory::context::standing::delivery_source(a, enabled, &policy).await?;
    Ok(json!({"enabled":matches!(source, "project_policy" | "account_default"),"source":source}))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Default {
    enabled: bool,
    max_bytes: i32,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Add {
    content: String,
    #[serde(default)]
    title: Option<String>,
    durable_instruction: DurableInstruction,
}
impl Add {
    /// EX-184: an accepted owner-rules section is added the same way.
    pub(super) fn new(content: String, title: Option<String>, d: DurableInstruction) -> Self {
        Self {
            content,
            title,
            durable_instruction: d,
        }
    }
}

impl Authority {
    pub(super) async fn standing_default(&self, s: &Scope, f: &Fence) -> Result<Value, Error> {
        owner(s)?;
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", false)
            .await?;
        let result = default_view(&mut a).await?;
        a.commit().await?;
        Ok(result)
    }

    /// The account-wide switch is saved on the account's own (global) memory,
    /// with the revision the owner last read.
    pub(super) async fn configure_standing_default(
        &self,
        s: &Scope,
        f: &Fence,
        revision: i64,
        key: &str,
        config: Default,
    ) -> Result<Value, Error> {
        owner(s)?;
        if s.scope_type != "global_user" {
            return Err(Error::Denied);
        }
        if revision < 0 || !(512..=8000).contains(&config.max_bytes) {
            return Err(Error::Invalid);
        }
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", true)
            .await?;
        let digest = a.request_mac(&json!({"operation":"configure_standing_default",
            "revision":revision,"enabled":config.enabled,"max_bytes":config.max_bytes}))?;
        if let Some(saved) = a.replay_effect(key, &digest).await? {
            a.commit().await?;
            return Ok(saved);
        }
        let changed = if revision == 0 {
            sqlx::query("INSERT INTO memory_account_standing_defaults(account_id,enabled,max_bytes) SELECT b.account_id,$2,$3 FROM memory_facade_bindings b WHERE b.id=$1 ON CONFLICT DO NOTHING")
                .bind(s.binding_id).bind(config.enabled).bind(config.max_bytes)
                .execute(&mut *a.tx).await?.rows_affected()
        } else {
            sqlx::query("UPDATE memory_account_standing_defaults d SET enabled=$2,max_bytes=$3,revision=d.revision+1,updated_at=clock_timestamp() FROM memory_facade_bindings b WHERE b.id=$1 AND d.account_id=b.account_id AND d.revision=$4")
                .bind(s.binding_id).bind(config.enabled).bind(config.max_bytes).bind(revision)
                .execute(&mut *a.tx).await?.rows_affected()
        };
        if changed != 1 {
            return Err(Error::Conflict);
        }
        let result = default_view(&mut a).await?;
        let result = a.save_effect(key, &digest, vec![], result).await?;
        a.commit().await?;
        Ok(result)
    }

    /// This scope's current designated instructions, whether or not delivery
    /// is on, so the owner sees what a switch would start sending.
    pub(super) async fn standing_instructions(&self, s: &Scope, f: &Fence) -> Result<Value, Error> {
        owner(s)?;
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", false)
            .await?;
        let rows: Vec<Stored> = sqlx::query_as(&format!(
            "{VISIBLE} AND v.is_latest AND v.status='active' AND v.payload ? 'durable_instruction' ORDER BY v.id LIMIT {}",
            LIMIT + 1
        ))
        .bind(a.scope.tenant_id)
        .bind(a.scope.binding_id)
        .bind(&a.scope.sensitivities)
        .fetch_all(&mut *a.tx)
        .await?;
        let truncated = rows.len() > LIMIT;
        let mut items = vec![];
        for row in rows.into_iter().take(LIMIT) {
            let version = a.hydrate(row).await?;
            if a.authorize_record(&version.record).is_err()
                || !version.record.extensions.contains_key(FIELD)
            {
                continue;
            }
            items.push(items::project(s, &json!(version)));
        }
        let delivery = delivery(&mut a).await?;
        a.commit().await?;
        Ok(
            json!({"version":LIST_VERSION,"scope":{"type":s.scope_type,"id":s.upstream_project_id},
            "delivery":delivery,"items":items,"truncated":truncated}),
        )
    }

    /// Add one instruction as the owner: the owner's own save, its approval and
    /// the designation, each through the route that already certifies it. The
    /// three steps share the caller's idempotency key, so a retry resumes.
    pub(super) async fn add_standing_instruction(
        &self,
        r: &Dispatch,
        key: &str,
        add: Add,
    ) -> Result<Value, Error> {
        let (s, f) = (&r.scope, &r.fence);
        owner(s)?;
        if key.is_empty()
            || key.len() > 120
            || !add.durable_instruction.valid()
            || add.content.trim().is_empty()
            || add.content.len() > 4000
        {
            return Err(Error::Invalid);
        }
        let title = add
            .title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| add.durable_instruction.key.clone());
        let created = self
            .store
            .dispatch_writes(Dispatch {
                method: "POST".into(),
                path: "/api/v1/memory/candidates".into(),
                query: None,
                body: json!({"title":title,"content":add.content,"kind":"note",
                    "scope":{"type":s.scope_type,"id":s.upstream_project_id},
                    "sources":[{"type":"manual","id":format!("standing:{key}")}]}),
                idempotency_key: Some(format!("{key}:save")),
                expected_revision: None,
                ..r.clone()
            })
            .await?
            .body;
        let candidate = &created["candidate"];
        let id = candidate["id"].as_str().ok_or(Error::Invalid)?;
        let item = match candidate["result_id"].as_str() {
            Some(item) => item.to_owned(),
            None => self
                .store
                .review_candidate(
                    s,
                    f,
                    id,
                    &format!("{key}:keep"),
                    serde_json::from_value(json!({
                        "expected_revision":candidate["revision"],"action":"promote"}))?,
                )
                .await?["memory_item_id"]
                .as_str()
                .ok_or(Error::Invalid)?
                .to_owned(),
        };
        // An identical live memory absorbs the save; designate its current version.
        let current = self.store.detail(s, f, &item).await?;
        let mut replacement = current.record.clone();
        replacement.content = add.content;
        replacement
            .extensions
            .insert(FIELD.into(), json!(add.durable_instruction));
        let receipt = self
            .store
            .edit(
                s,
                f,
                &item,
                r.request_id,
                &format!("{key}:mark"),
                Edit {
                    expected_revision: current.record.revision,
                    replacement,
                    applicability_confirmation: None,
                },
            )
            .await?;
        let version = self.store.detail(s, f, &receipt.item_id).await?;
        Ok(json!({"item":items::project(s, &json!(version)),"receipt_id":receipt.receipt_id}))
    }
}

pub(super) async fn dispatch(a: &Authority, r: &Dispatch, part: &str) -> Result<Value, Error> {
    let key = r.idempotency_key.as_deref().unwrap_or("");
    match (r.method.as_str(), part) {
        ("GET", "standing-default") => a.standing_default(&r.scope, &r.fence).await,
        ("PUT", "standing-default") => {
            let revision = r
                .expected_revision
                .as_deref()
                .and_then(|v| v.trim_matches('"').parse().ok())
                .ok_or(Error::Invalid)?;
            let config = serde_json::from_value(r.body.clone()).map_err(|_| Error::Invalid)?;
            a.configure_standing_default(&r.scope, &r.fence, revision, key, config)
                .await
        }
        ("GET", "standing-instructions") => a.standing_instructions(&r.scope, &r.fence).await,
        ("POST", "standing-instructions") => {
            let add = serde_json::from_value(r.body.clone()).map_err(|_| Error::Invalid)?;
            a.add_standing_instruction(r, key, add).await
        }
        _ => Err(Error::Unavailable),
    }
}
