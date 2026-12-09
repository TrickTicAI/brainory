//! EX-13: the ADE item routes in the facade shapes the ADE pages read (the
//! source API's), over the native store. The Metrix front door keeps reading the
//! native shapes through `execute_native`.
use super::*;

/// The item routes this module answers; staleness signals stay native.
pub(super) fn handles(r: &Dispatch) -> bool {
    let Some(rest) = r.path.strip_prefix("/api/v1/memory/items") else {
        return false;
    };
    match (r.method.as_str(), rest.strip_prefix('/')) {
        ("GET", None) => rest.is_empty(),
        ("GET", Some(rest)) => !rest.contains('/') || rest.ends_with("/history"),
        ("PATCH", Some(rest)) => !rest.contains('/'),
        _ => false,
    }
}

/// EX-65: `POST /items/{id}/scope-preview` and `/scope-promotions`.
pub(super) fn scope_route(r: &Dispatch) -> bool {
    r.method == "POST"
        && r.path
            .strip_prefix("/api/memory/v1/items/")
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(id, kind)| {
                !id.is_empty() && matches!(kind, "scope-preview" | "scope-promotions")
            })
}

pub(super) async fn dispatch(a: &Authority, r: Dispatch) -> Result<DispatchReply, Failure> {
    if r.method == "PATCH" {
        return edit(a, r).await;
    }
    let scope = r.scope.clone();
    let history = r.path.ends_with("/history");
    let list = r.path == "/api/v1/memory/items";
    let mut reply = a.store.dispatch(r).await.map_err(failure)?;
    let native = std::mem::take(&mut reply.body);
    reply.body = if list || history {
        let items: Vec<Value> = native["items"]
            .as_array()
            .ok_or_else(Failure::upstream)?
            .iter()
            .map(|v| project(&scope, v))
            .collect();
        let mut page = json!({
            "next_cursor": native["next_cursor"],
            "snapshot_revision": native["snapshot_revision"],
        });
        if list {
            page["items"] = json!(items);
        } else {
            page["write_decisions"] = write_decisions(a, &scope, &native).await?;
            page["chain"] = json!(items);
        }
        page
    } else {
        let reviews = reviews(a, &scope, &native).await?;
        json!({
            "item": project(&scope, &native),
            "sources": sources(&native),
            "reviews": reviews,
        })
    };
    Ok(reply)
}

/// A native Version as the facade item: the front door's projection plus the
/// revision and the owner actions this grant may take on it.
pub(super) fn project(scope: &Scope, version: &Value) -> Value {
    let mut item = compat::metrix_item(version);
    item["allowed_actions"] = json!(allowed_actions(scope, &item));
    item["durable_instruction"] = version["record"]["durable_instruction"].clone();
    item
}

fn allowed_actions(scope: &Scope, item: &Value) -> Vec<&'static str> {
    let manage = scope
        .capabilities
        .iter()
        .any(|c| c == "memory.manage_content");
    // History is immutable, and typed operational memories have their own
    // edit routes (pointers, procedures).
    if !manage
        || scope.read_only
        || item["is_latest"] != true
        || matches!(item["kind"].as_str(), Some("pointer" | "procedural"))
    {
        return vec![];
    }
    match item["status"].as_str() {
        Some("deleted") | None => vec![],
        // EX-65: a project memory can be used in every project.
        Some("active") if item["scope"]["type"] == "project" => {
            vec!["edit", "pin", "archive", "delete", "scope_promote"]
        }
        Some("active") => vec!["edit", "pin", "archive", "delete"],
        Some(_) => vec!["edit", "pin", "restore", "delete"],
    }
}

/// The owner decisions recorded for this lineage in this binding (edits and
/// scope promotions), oldest first; agent writes are listed by Review.
async fn write_decisions(a: &Authority, scope: &Scope, native: &Value) -> Result<Value, Failure> {
    let Some(lineage) = native["items"]
        .as_array()
        .and_then(|items| items.first())
        .and_then(|v| v["record"]["lineage_id"].as_str())
        .and_then(|v| Uuid::parse_str(v).ok())
    else {
        return Ok(json!([]));
    };
    let rows: Vec<(Uuid, String, Option<String>, time::OffsetDateTime)> = sqlx::query_as("SELECT receipt_id,operation,result_id,created_at FROM memory_item_receipts WHERE binding_id=$1 AND lineage_id=$2 UNION ALL SELECT p.id,'scope_promotion',p.result_item_id,p.created_at FROM memory_scope_promotions p WHERE p.tenant_id=$3 AND p.target_binding_id=$1 AND p.source_binding_id<>$1 AND p.lineage_id=$2 ORDER BY 4,1 LIMIT 100")
        .bind(scope.binding_id).bind(lineage).bind(scope.tenant_id).fetch_all(&a.pool).await.map_err(|_| Failure::unavailable())?;
    Ok(json!(rows
        .into_iter()
        .map(|(id, operation, result, at)| json!({
            "id": id,
            "operation": operation,
            "reason": if operation == "scope_promotion" { "Used in every project by its owner" } else { "Changed by its owner" },
            "result_id": result,
            "created_at": crate::memory::store::items::formatted(at),
        }))
        .collect::<Vec<_>>()))
}

/// The target of a scope change: the owner's own memory (every project), or
/// the item's own project for a workspace fact.
async fn scope_target(
    a: &Authority,
    r: &Dispatch,
    target: &Value,
) -> Result<(Scope, Fence), Failure> {
    let kind = target["type"].as_str().ok_or_else(Failure::invalid)?;
    let id = target["id"].as_str().ok_or_else(Failure::invalid)?;
    match kind {
        "global_user" if id == r.scope.upstream_owner_id => {
            let grant: Option<Uuid> = sqlx::query_scalar("SELECT g.id FROM memory_facade_grants g JOIN memory_facade_bindings b ON b.id=g.binding_id WHERE b.account_id=$1 AND b.scope_type='global_user' AND b.upstream_project_id=$2 AND b.revoked_at IS NULL AND g.actor_kind='owner' AND g.actor_id=$3 AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() ORDER BY g.read_only,g.expires_at DESC,g.id LIMIT 1")
                .bind(r.scope.tenant_id).bind(id).bind(r.scope.actor_id)
                .fetch_optional(&a.pool).await.map_err(|_| Failure::unavailable())?;
            let grant = grant.ok_or_else(|| Failure::new(StatusCode::NOT_FOUND, "not_found"))?;
            a.grant_principal(grant).await
        }
        "project" if id == r.scope.upstream_project_id => Ok((r.scope.clone(), r.fence.clone())),
        "global_user" | "project" => Err(Failure::new(StatusCode::NOT_FOUND, "not_found")),
        _ => Err(Failure::invalid()),
    }
}

pub(super) async fn scope(a: &Authority, r: Dispatch) -> Result<DispatchReply, Failure> {
    if r.query.as_deref().is_some_and(|q| !q.is_empty()) {
        return Err(Failure::invalid());
    }
    let (id, kind) = r
        .path
        .strip_prefix("/api/memory/v1/items/")
        .and_then(|rest| rest.split_once('/'))
        .ok_or_else(Failure::invalid)?;
    let body = r.body.as_object().ok_or_else(Failure::invalid)?;
    let expected = body
        .get("expected_revision")
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .ok_or_else(Failure::invalid)?;
    if r.expected_revision
        .as_deref()
        .is_some_and(|h| h.trim_matches('"') != expected.to_string())
    {
        return Err(Failure::changed());
    }
    let promote = kind == "scope-promotions";
    let allowed: &[&str] = if promote {
        &["expected_revision", "target_scope", "preview_id", "digest"]
    } else {
        &["expected_revision", "target_scope"]
    };
    if body.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(Failure::invalid());
    }
    let target = body.get("target_scope").ok_or_else(Failure::invalid)?;
    // A sensitive memory stays in its project unless the owner's policy says
    // otherwise; say so as a policy refusal, not a missing capability.
    let current = a
        .store
        .detail(&r.scope, &r.fence, id)
        .await
        .map_err(failure)?;
    if current.record.sensitivity == "sensitive" {
        let mut tx = a.pool.begin().await.map_err(|_| Failure::unavailable())?;
        let allowed = super::sensitive_promotion_allowed(&mut tx, &r.scope)
            .await
            .map_err(failure)?;
        tx.rollback().await.map_err(|_| Failure::unavailable())?;
        if !allowed {
            return Err(Failure::new(StatusCode::FORBIDDEN, "policy_denied"));
        }
    }
    let (target_scope, target_fence) = scope_target(a, &r, target).await?;
    let target_json =
        json!({"type": target_scope.scope_type, "id": target_scope.upstream_project_id});
    let body = if promote {
        let key = r
            .idempotency_key
            .as_deref()
            .filter(|k| !k.is_empty() && k.len() <= 128)
            .ok_or_else(Failure::invalid)?;
        let confirmation: crate::memory::store::items::Confirmation = serde_json::from_value(
            json!({"preview_id": body.get("preview_id"), "digest": body.get("digest")}),
        )
        .map_err(|_| Failure::invalid())?;
        let receipt = a
            .store
            .scope_promote(
                &r.scope,
                &r.fence,
                id,
                expected,
                (&target_scope, &target_fence),
                confirmation,
                r.request_id,
                key,
            )
            .await
            .map_err(failure)?;
        let version = a
            .store
            .detail(&target_scope, &target_fence, &receipt.item_id)
            .await
            .map_err(failure)?;
        json!({
            "item": project(&target_scope, &json!(version)),
            "receipt_id": receipt.receipt_id,
            "promotion_id": receipt.promotion_id,
            "target_scope": target_json,
            "replayed": receipt.replayed,
        })
    } else {
        let preview = a
            .store
            .scope_preview(
                &r.scope,
                &r.fence,
                id,
                expected,
                (&target_scope, &target_fence),
            )
            .await
            .map_err(failure)?;
        let conflicts = preview.impact["conflicts"].clone();
        let impact = if target_scope.scope_type == "global_user" {
            "Agents in every project will be able to recall this memory. Its history, sources and trust stay with it; this project keeps the earlier version as history."
        } else {
            "Agents in every workspace of this project will be able to recall this memory. Its history, sources and trust stay with it."
        };
        json!({
            "id": preview.id,
            "digest": preview.digest.to_string(),
            "expected_revision": expected,
            "expires_at": preview.expires_at,
            "target_scope": target_json,
            "affected_ids": [id],
            "impact": impact,
            "conflicts": conflicts,
            "snapshot_revision": preview.snapshot_revision,
        })
    };
    Ok(DispatchReply {
        contract_version: ADAPTER_VERSION.into(),
        request_id: r.request_id,
        scope: r.scope.clone(),
        fence: r.fence,
        status: 200,
        body,
        retry_after_seconds: None,
        receipt_id: None,
        download: None,
    })
}

fn sources(version: &Value) -> Value {
    version["sources"]
        .as_array()
        .map(|sources| {
            sources
                .iter()
                .map(|s| {
                    json!({
                        "id": s["id"],
                        "type": s["source_type"],
                        "source_id": s["source_id"],
                        "evidence_note": s["evidence_note"],
                        "excerpt_ref": s["excerpt_ref"],
                        "created_at": s["created_at"],
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Review decisions on the candidate this item was promoted from, in the same
/// binding. Review notes stay out of the projection.
async fn reviews(a: &Authority, scope: &Scope, version: &Value) -> Result<Value, Failure> {
    let Some(candidate) = version["record"]["originating_candidate_id"].as_str() else {
        return Ok(json!([]));
    };
    let rows: Vec<(Uuid, String, time::OffsetDateTime)> = sqlx::query_as("SELECT r.id,r.action,r.created_at FROM memory_write_reviews r JOIN memory_write_candidates c ON c.id=r.candidate_id WHERE r.candidate_id=$1 AND c.binding_id=$2 AND c.tenant_id=$3 ORDER BY r.created_at,r.id LIMIT 50")
        .bind(candidate).bind(scope.binding_id).bind(scope.tenant_id).fetch_all(&a.pool).await.map_err(|_| Failure::unavailable())?;
    Ok(json!(rows
        .into_iter()
        .map(|(id, decision, at)| json!({
            "id": id,
            "decision": decision,
            "notes": null,
            "created_at": crate::memory::store::items::formatted(at),
        }))
        .collect::<Vec<_>>()))
}

/// The ADE's `{operation, expected_revision, …changed fields}` as a native
/// owner edit of the current version, as the front door's `edit_item` does.
async fn edit(a: &Authority, r: Dispatch) -> Result<DispatchReply, Failure> {
    if r.query.as_deref().is_some_and(|q| !q.is_empty()) {
        return Err(Failure::invalid());
    }
    let id = r
        .path
        .strip_prefix("/api/v1/memory/items/")
        .ok_or_else(Failure::invalid)?;
    let key = r
        .idempotency_key
        .as_deref()
        .filter(|k| !k.is_empty() && k.len() <= 128)
        .ok_or_else(Failure::invalid)?;
    let body = r.body.as_object().ok_or_else(Failure::invalid)?;
    let expected = body
        .get("expected_revision")
        .and_then(Value::as_i64)
        .ok_or_else(Failure::invalid)?;
    if r.expected_revision
        .as_deref()
        .is_some_and(|h| h.trim_matches('"') != expected.to_string())
    {
        return Err(Failure::changed());
    }
    let operation = body
        .get("operation")
        .and_then(Value::as_str)
        .ok_or_else(Failure::invalid)?;
    let current = a
        .store
        .detail(&r.scope, &r.fence, id)
        .await
        .map_err(failure)?;
    if !allowed_actions(&r.scope, &project(&r.scope, &json!(current))).contains(&operation) {
        return Err(Failure::denied());
    }
    let mut replacement = serde_json::to_value(&current.record).map_err(|_| Failure::invalid())?;
    // The status each confirmable operation sets; the page also sends it.
    let status = match operation {
        "archive" => Some("archived"),
        "delete" => Some("deleted"),
        "restore" => Some("active"),
        _ => None,
    };
    for (field, value) in body {
        match (operation, field.as_str()) {
            (_, "operation" | "expected_revision") => {}
            ("edit", "title" | "content" | "summary" | "confidence" | "sensitivity") => {
                replacement[field] = json!(value.as_str().ok_or_else(Failure::invalid)?);
            }
            ("edit", "durable_instruction") => {
                // Explicit owner designation only; the native immutable edit
                // validates the schema and records the authenticated provenance.
                if value.is_null() {
                    replacement
                        .as_object_mut()
                        .ok_or_else(Failure::invalid)?
                        .remove("durable_instruction");
                } else {
                    replacement[field] = value.clone();
                }
            }
            ("edit", "tags") => {
                let tags = value.as_array().ok_or_else(Failure::invalid)?;
                if tags.len() > 64 || !tags.iter().all(Value::is_string) {
                    return Err(Failure::invalid());
                }
                replacement["tags"] = value.clone();
            }
            ("pin", "pinned") => {
                replacement["pinned"] = json!(value.as_bool().ok_or_else(Failure::invalid)?);
            }
            ("archive" | "delete" | "restore", "status") if value.as_str() == status => {}
            _ => return Err(Failure::invalid()),
        }
    }
    if operation == "pin" && !body.contains_key("pinned") {
        return Err(Failure::invalid());
    }
    if let Some(status) = status {
        replacement["status"] = json!(status);
        // Forgetting is a soft delete: history stays, ordinary reads stop.
        replacement["deleted_at"] = if status == "deleted" {
            json!(crate::memory::store::items::formatted(
                time::OffsetDateTime::now_utc()
            ))
        } else {
            Value::Null
        };
    }
    let edit: crate::memory::store::items::Edit = serde_json::from_value(json!({
        "expected_revision": expected,
        "replacement": replacement.clone(),
        "applicability_confirmation": null,
    }))
    .map_err(|_| Failure::invalid())?;
    let receipt = a
        .store
        .edit(&r.scope, &r.fence, id, r.request_id, key, edit)
        .await
        .map_err(failure)?;
    // A forgotten item is no longer readable; report the version it became.
    let version = if operation == "delete" {
        let mut record = replacement;
        record["id"] = json!(receipt.item_id);
        record["revision"] = json!(expected + 1);
        json!({"record": record, "recorded_until": null, "successor_id": null})
    } else {
        json!(a
            .store
            .detail(&r.scope, &r.fence, &receipt.item_id)
            .await
            .map_err(failure)?)
    };
    Ok(DispatchReply {
        contract_version: ADAPTER_VERSION.into(),
        request_id: r.request_id,
        scope: r.scope.clone(),
        fence: r.fence,
        status: 200,
        body: json!({
            "item": project(&r.scope, &version),
            "receipt_id": receipt.receipt_id,
        }),
        retry_after_seconds: None,
        receipt_id: Some(receipt.receipt_id),
        download: None,
    })
}
