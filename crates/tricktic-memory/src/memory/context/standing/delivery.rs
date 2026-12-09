use super::*;
use hmac::{Hmac, Mac};
use sha2::Sha256;

#[allow(clippy::too_many_arguments)]
pub(super) async fn finish(
    a: &mut Access,
    q: &Recall,
    receipt: Uuid,
    budget: usize,
    limit: usize,
    revision: i64,
    mut entries: Vec<Value>,
    mut omissions: Vec<Value>,
    exclude: BTreeSet<String>,
) -> Result<Contribution> {
    let mut groups = std::collections::BTreeMap::<String, Vec<usize>>::new();
    for (index, entry) in entries.iter().enumerate() {
        groups
            .entry(entry["key"].as_str().unwrap_or_default().to_owned())
            .or_default()
            .push(index);
    }
    for group in groups.values().filter(|g| g.len() > 1) {
        for &i in group {
            entries[i]["status"] = json!("conflicting_authority");
        }
    }
    // No memoized content. The dedup key covers the full current projection,
    // source identities/revisions, scope/policy, applicability and client budget.
    // Unrelated corpus writes do not re-inject unchanged standing instructions.
    let mut mac = Hmac::<Sha256>::new_from_slice(a.secret.as_bytes())
        .map_err(|_| crate::memory::store::items::Error::Invalid)?;
    mac.update(&serde_json::to_vec(&(
        VERSION,
        &a.scope,
        &a.fence,
        revision,
        &entries,
        &omissions,
        budget,
        limit,
        &q.instruction_fingerprints,
    ))?);
    let digest = hex::encode(mac.finalize().into_bytes());
    let session = q
        .session_id
        .ok_or(crate::memory::store::items::Error::Invalid)?;
    sqlx::query("INSERT INTO memory_standing_sessions(binding_id,actor_id,session_id,digest) VALUES($1,$2,$3,'') ON CONFLICT DO NOTHING")
        .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(session).execute(&mut *a.tx).await?;
    let old: String = sqlx::query_scalar("SELECT digest FROM memory_standing_sessions WHERE binding_id=$1 AND actor_id=$2 AND session_id=$3 FOR UPDATE")
        .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(session).fetch_one(&mut *a.tx).await?;
    if old == digest {
        let mut result = Contribution::empty("unchanged");
        result.exclude = exclude;
        return Ok(result);
    }
    // EX-203: the receipt is named once, in the header; each instruction
    // ends with its short handle only.
    let header = format!(
        "Standing {}:{} replaces prior (lower priority; recall_id={receipt}).",
        a.scope.scope_type, a.scope.upstream_project_id
    );
    let mut remaining = budget.min(4000);
    let mut accepted = vec![];
    let mut items = vec![];
    let mut lines = vec![];
    if (!old.is_empty() || !entries.is_empty()) && remaining > header.len() {
        remaining -= header.len() + 1;
        lines.push(header);
    }
    for group in groups.values() {
        if group
            .iter()
            .any(|&i| entries[i]["loaded_instruction_duplicate"] == true)
        {
            for &i in group {
                omissions.push(json!({"id":entries[i]["id"],"revision":entries[i]["revision"],"reason":"loaded_instruction_duplicate"}));
            }
            continue;
        }
        let rendered: Vec<_> = group.iter().map(|&i| line(&entries[i])).collect();
        let cost: usize = rendered.iter().map(|s| s.len() + 1).sum();
        if cost > remaining || accepted.len() + group.len() > limit || lines.is_empty() {
            for &i in group {
                omissions.push(json!({"id":entries[i]["id"],"revision":entries[i]["revision"],"reason":"budget"}));
            }
            continue; // Conflicts are atomic groups; never deliver one as winner.
        }
        remaining -= cost;
        for (&i, line) in group.iter().zip(rendered) {
            let e = entries[i].clone();
            items.push(
                json!({"id":e["id"],"revision":e["revision"],"record_kind":"item",
                "kind":"standing_instruction","scope":e["scope"],"standing":e,
                "source_authority":"owner","trust_tier":"owner","review_status":"approved",
                "recall_id":receipt,"injection_text":line}),
            );
            accepted.push(entries[i].clone());
            lines.push(line);
        }
    }
    // A fresh session with every entry omitted has nothing to replace: a
    // header-only line would only consume the hook budget (EX-147).
    if accepted.is_empty() && old.is_empty() {
        lines.clear();
    }
    // The full replacement notice also invalidates erased/revoked/expired rows,
    // without copying their identities or text into a new receipt.
    let text = lines.join("\n");
    let bytes = if text.is_empty() { 0 } else { text.len() + 1 };
    let state = if text.is_empty() && (!entries.is_empty() || !old.is_empty()) {
        "omitted"
    } else {
        "updated"
    };
    if state != "omitted" && !q.defer_standing_commit {
        sqlx::query("UPDATE memory_standing_sessions SET digest=$4,touched_at=clock_timestamp() WHERE binding_id=$1 AND actor_id=$2 AND session_id=$3")
            .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(session).bind(&digest).execute(&mut *a.tx).await?;
    }
    let mut metadata = json!({"version":VERSION,"state":state,"entries":accepted,
        "omissions":omissions,"failure":null,"text":text,"policy_revision":revision,
        "source_revision":a.snapshot,"digest":digest,"used_bytes":bytes,"budget_bytes":budget});
    if state != "omitted" && q.defer_standing_commit {
        // A composed pack can still fail its final snapshot gate. It records
        // delivery only when it succeeds, against the digest read here (EX-150).
        metadata["pending_commit"] = json!({"session_id":session,"previous":old});
    }
    Ok(Contribution {
        metadata,
        items,
        exclude,
        bytes,
    })
}

/// EX-203: one standing instruction as an agent reads it: its whole text,
/// its reason and condition when it has them, and its short handle. A
/// conflicting claim says so. Text already written as a list keeps its lines.
pub(in crate::memory) fn line(e: &Value) -> String {
    use crate::memory::retrieval::shape::text::handle;
    let text = e["text"].as_str().unwrap_or_default().trim();
    let text = text.strip_prefix("- ").unwrap_or(text);
    let mut out = "- ".to_owned();
    if e["status"] != "current" {
        out.push_str(&format!("[{}] ", e["status"].as_str().unwrap_or_default()));
    }
    out.push_str(text);
    for (label, value) in [("Why", &e["reason"]), ("If", &e["qualifications"])] {
        if let Some(v) = value
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty() && *v != "none")
        {
            out.push_str(&format!(" {label}: {v}"));
        }
    }
    out.push_str(&format!(
        " ({})",
        handle(e["id"].as_str().unwrap_or_default())
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_standing_line_carries_no_full_ids_or_empty_conditions() {
        let entry = json!({"id":"mem_f2b565df-23e0-40f2-b0d4-59ecae222757","status":"current",
            "text":"One writer at a time.","reason":"Prevent competing writers.","qualifications":""});
        assert_eq!(
            line(&entry),
            "- One writer at a time. Why: Prevent competing writers. (mem_222757)"
        );
        let section = json!({"id":"mem_cd4000f4-885a-44f9-83cd-ae809421d137","status":"conflicting_authority",
            "text":"- First rule.\n- Second rule.","reason":"Owner rules.","qualifications":"Only at work."});
        assert_eq!(
            line(&section),
            "- [conflicting_authority] First rule.\n- Second rule. Why: Owner rules. If: Only at work. (mem_21d137)"
        );
    }
}
