//! Shared client metadata/delivery operations inside one admitted transaction.
use super::reports::bundle_revision;
use super::*;
use crate::memory::store::items::Access;

pub(in crate::memory) async fn pending_delivery(a: &mut Access, id: Uuid) -> Result<Option<Uuid>> {
    let scope = a.scope.clone();
    let s = &scope;
    let fence = a.fence.clone();
    let f = &fence;
    let daemon = sqlx::query_scalar("SELECT c.daemon_id FROM memory_client_commands q JOIN memory_clients c ON c.id=q.client_id WHERE q.id=$1 AND q.binding_id=$2 AND q.actor_id=$3 AND q.state='pending' AND q.generation=c.generation AND (q.action='revoke' OR (q.created_at>clock_timestamp()-interval '15 minutes' AND q.fence=$4)) AND (NOT c.erased OR q.action='revoke')")
            .bind(id).bind(s.binding_id).bind(s.actor_id).bind(serde_json::to_value(f)?).fetch_optional(&mut *a.tx).await?;
    Ok(daemon)
}

pub(in crate::memory) async fn delivery_failed(
    a: &mut Access,
    id: Uuid,
    daemon: Uuid,
    reason: memory_protocol::memory::integration::DeliveryFailure,
) -> Result<()> {
    let scope = a.scope.clone();
    let s = &scope;
    let state: String = sqlx::query_scalar("SELECT q.state FROM memory_client_commands q JOIN memory_clients c ON c.id=q.client_id WHERE q.id=$1 AND q.binding_id=$2 AND q.actor_id=$3 AND c.daemon_id=$4 AND q.generation=c.generation AND (NOT c.erased OR q.action='revoke') FOR UPDATE OF q")
            .bind(id).bind(s.binding_id).bind(s.actor_id).bind(daemon).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
    if state == "pending"
        && matches!(
            reason,
            memory_protocol::memory::integration::DeliveryFailure::Rejected
        )
    {
        sqlx::query("UPDATE memory_client_commands SET state='failed' WHERE id=$1")
            .bind(id)
            .execute(&mut *a.tx)
            .await?;
    }
    Ok(())
}

pub(in crate::memory) async fn delivery(a: &mut Access, id: Uuid, daemon: Uuid) -> Result<Command> {
    let scope = a.scope.clone();
    let s = &scope;
    let fence = a.fence.clone();
    let f = &fence;
    let r=sqlx::query("SELECT q.*,c.home,c.origin,c.credential_id,c.workspaces,c.transcript_roots FROM memory_client_commands q JOIN memory_clients c ON c.id=q.client_id WHERE q.id=$1 AND q.binding_id=$2 AND q.actor_id=$3 AND c.daemon_id=$4 AND q.state='pending' AND q.generation=c.generation AND (q.action='revoke' OR q.created_at>clock_timestamp()-interval '15 minutes') AND (NOT c.erased OR q.action='revoke')")
            .bind(id).bind(s.binding_id).bind(s.actor_id).bind(daemon).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
    if r.try_get::<String, _>("action")? != "revoke"
        && r.try_get::<Value, _>("fence")? != serde_json::to_value(f)?
    {
        return Err(Error::Conflict);
    }
    let action: Action = serde_json::from_value(json!(r.try_get::<String, _>("action")?))?;
    let credential = if matches!(action, Action::Install | Action::Repair | Action::Rotate) {
        let id: Uuid = r.try_get("credential_id")?;
        let expiry:OffsetDateTime=sqlx::query_scalar("SELECT expires_at FROM memory_facade_grants WHERE id=$1 AND revoked_at IS NULL AND expires_at>clock_timestamp() AND security_authority_current(security_generation) FOR SHARE")
                .bind(id).fetch_optional(&mut *a.tx).await?.ok_or(Error::Denied)?;
        a.constrain_deadline(expiry);
        // ADE may reach Memory over loopback. That control-plane origin stays
        // pinned to the enrollment, but remote agents need the HTTPS address
        // the owner configured for agent installs (also used by first-run).
        let agent_origin: Option<String> = sqlx::query_scalar(
            "SELECT agent_origin FROM memory_site_address WHERE mode IN ('address','certificate')",
        )
        .fetch_optional(&mut *a.tx)
        .await?
        .flatten();
        Some(Credential {
            id,
            token: credentials::material(a.secret, id)?,
            origin: agent_origin.unwrap_or(r.try_get("origin")?),
            expires_at: expiry.unix_timestamp(),
        })
    } else {
        None
    };
    let result = Command {
        version: VERSION,
        request_id: id,
        client_id: r.try_get("client_id")?,
        binding_id: s.binding_id,
        action,
        home: serde_json::from_value(r.try_get("home")?)?,
        generation: r.try_get("generation")?,
        fence: f.clone(),
        credential,
        workspaces: serde_json::from_value(r.try_get("workspaces")?)?,
        transcript_roots: serde_json::from_value(r.try_get("transcript_roots")?)?,
    };
    Ok(result)
}

pub(in crate::memory) async fn connection(
    a: &mut Access,
    host: Uuid,
    daemon: Uuid,
    online: bool,
) -> Result<()> {
    let scope = a.scope.clone();
    let s = &scope;
    let changed=sqlx::query("UPDATE memory_clients SET online=$4 WHERE binding_id=$1 AND host_id=$2 AND daemon_id=$3 AND NOT erased")
            .bind(s.binding_id).bind(host).bind(daemon).bind(online).execute(&mut *a.tx).await?.rows_affected();
    if changed != 1 {
        return Err(Error::NotFound);
    }
    Ok(())
}

pub(in crate::memory) async fn acknowledge(
    a: &mut Access,
    daemon: Uuid,
    request: Uuid,
    mut report: Report,
) -> Result<()> {
    let scope = a.scope.clone();
    let s = &scope;
    let row=sqlx::query("SELECT c.*,q.action,q.state AS command_state FROM memory_clients c JOIN memory_client_commands q ON q.client_id=c.id AND q.generation=c.generation WHERE q.id=$1 AND c.binding_id=$2 AND c.daemon_id=$3 AND q.actor_id=$4 FOR UPDATE OF c")
            .bind(request).bind(s.binding_id).bind(daemon).bind(s.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
    if row.try_get::<String, _>("command_state")? == "complete" {
        return Ok(());
    }
    let home: Home = serde_json::from_value(row.try_get("home")?)?;
    let client: Uuid = row.try_get("id")?;
    if report.client_id != client
        || report.binding_id != s.binding_id
        || report.generation != row.try_get::<i64, _>("generation")?
        || report.client_home != home.path
        || report.client_account != home.account
        || !report.fresh(OffsetDateTime::now_utc().unix_timestamp())
        || report.components.len() > 32
    {
        return Err(Error::Denied);
    }
    if row.try_get::<String, _>("command_state")? == "failed" {
        return Err(Error::Conflict);
    }
    let revoked: bool = row.try_get("revoked")?;
    if !revoked && report.credential_id != row.try_get::<Option<Uuid>, _>("credential_id")? {
        report.overall_state = State::Misconfigured;
        if let Some(c) = report.components.get_mut("credential") {
            c.state = State::Misconfigured;
            c.working = Some(false);
        }
    }
    let cleanup = revoked
        && report.cleanup_complete
        && report.credential_id.is_none()
        && report.overall_state == State::Revoked;
    sqlx::query("UPDATE memory_clients SET report=$2,reported_at=clock_timestamp(),revision=revision+1,cleanup_complete=$3 WHERE id=$1")
            .bind(client).bind(serde_json::to_value(report)?).bind(cleanup).execute(&mut *a.tx).await?;
    sqlx::query("UPDATE memory_client_commands SET state='complete' WHERE id=$1")
        .bind(request)
        .execute(&mut *a.tx)
        .await?;
    Ok(())
}

pub(in crate::memory) async fn status(a: &mut Access, host: Uuid) -> Result<Value> {
    let scope = a.scope.clone();
    let s = &scope;
    let fence = a.fence.clone();
    let f = &fence;
    let row = sqlx::query(
            "SELECT c.*,EXISTS(SELECT 1 FROM memory_facade_grants g WHERE g.id=c.credential_id AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() AND security_authority_current(g.security_generation)) AS credential_live FROM memory_clients c WHERE binding_id=$1 AND host_id=$2 AND NOT erased",
        )
        .bind(s.binding_id)
        .bind(host)
        .fetch_optional(&mut *a.tx)
        .await?
        .ok_or(Error::NotFound)?;
    let report: Option<Report> = row
        .try_get::<Option<Value>, _>("report")?
        .map(serde_json::from_value)
        .transpose()?;
    let home: Home = serde_json::from_value(row.try_get("home")?)?;
    let online: bool = row.try_get("online")?;
    let revoked: bool = row.try_get("revoked")?;
    let fresh = report
        .as_ref()
        .is_some_and(|r| r.fresh(OffsetDateTime::now_utc().unix_timestamp()));
    let current = report.as_ref().is_some_and(|r| {
        r.version == VERSION
            && r.bundle_revision.as_deref() == Some(bundle_revision())
            && r.policy.as_ref() == Some(f)
            && r.generation == row.get::<i64, _>("generation")
    });
    let working = report.as_ref().is_some_and(|r| {
        row.get::<bool, _>("credential_live")
            && r.credential_id == row.get::<Option<Uuid>, _>("credential_id")
            && r.overall_state == State::Healthy
            && r.components
                .get("credential")
                .is_some_and(|c| c.working == Some(true))
    });
    let coverage = if revoked {
        "revoked"
    } else if !fresh {
        "stale"
    } else if !current {
        "unsupported"
    } else if !online {
        "pending"
    } else if !working {
        "failed"
    } else {
        "verified"
    };
    let mut actions = vec!["revoke"];
    if online {
        actions.extend(["install", "repair", "refresh", "rotate", "verify"]);
    }
    let status=report.map(|r|json!({"host_id":host,"overall_state":r.overall_state,"client_home":r.client_home,
            "client_account":r.client_account,"checked_at":crate::memory::store::items::formatted(OffsetDateTime::from_unix_timestamp(r.checked_at).unwrap_or(OffsetDateTime::UNIX_EPOCH)),
            "reported_at":row.try_get::<Option<OffsetDateTime>,_>("reported_at").ok().flatten().map(crate::memory::store::items::formatted),"components":r.components,
            "workspaces":r.workspaces,"bundle_revision":r.bundle_revision,"policy":r.policy,"capability_revision":r.version}));
    let verification:Option<Value>=sqlx::query_scalar("SELECT jsonb_build_object('status',CASE WHEN client_revision=$3 AND fence=$4 THEN status ELSE 'invalidated' END,'result',CASE WHEN client_revision=$3 AND fence=$4 THEN result ELSE NULL END,'expires_at',expires_at) FROM memory_client_probes WHERE client_id=$1 AND binding_id=$2 ORDER BY expires_at DESC LIMIT 1")
            .bind(row.try_get::<Uuid,_>("id")?).bind(s.binding_id).bind(row.try_get::<i64,_>("revision")?).bind(serde_json::to_value(f)?).fetch_optional(&mut *a.tx).await?;
    let native: Option<Value> = if s.scope_type == "business_context" {
        sqlx::query_scalar("SELECT e.native_coverage FROM memory_business_enrollments e JOIN memory_facade_grants g ON g.binding_id=e.binding_id AND g.actor_id=e.actor_id WHERE g.id=$1 AND g.revoked_at IS NULL")
                .bind(row.try_get::<Option<Uuid>,_>("credential_id")?).fetch_optional(&mut *a.tx).await?
    } else {
        None
    };
    let value = json!({"host_id":host,"client_id":row.try_get::<Uuid,_>("id")?,"status":status,
            "native_memory_coverage":native,"memory_scope":s.scope_type,
            "revision":row.try_get::<i64,_>("revision")?.to_string(),"allowed_actions":actions,
            "host_state":if online {"online"}else{"offline"},"command_ready":online,
            "target_home":home.path,"target_account":home.account,"supported_clients":["claude","codex","muse","cli","mcp"],
            "verification":verification,"coverage_state":coverage,"cleanup_complete":row.try_get::<bool,_>("cleanup_complete")?,
            "requested_workspaces":row.try_get::<Value,_>("workspaces")?.as_object().map(|m|m.values().cloned().collect::<Vec<_>>()).unwrap_or_default(),"server_revoked":revoked,"inventory_complete":false});
    Ok(value)
}

pub(in crate::memory) async fn receipt(a: &mut Access, id: Uuid) -> Result<Value> {
    let scope = a.scope.clone();
    let s = &scope;
    let fence = a.fence.clone();
    let f = &fence;
    let command: Option<Value> = sqlx::query_scalar("SELECT jsonb_build_object('id',q.id,'status',CASE WHEN q.state='complete' THEN 'completed' WHEN q.state='pending' AND q.action!='revoke' AND q.created_at<clock_timestamp()-interval '15 minutes' THEN 'failed' ELSE q.state END,'action',q.action) FROM memory_client_commands q WHERE q.id=$1 AND q.binding_id=$2 AND q.actor_id=$3")
            .bind(id).bind(s.binding_id).bind(s.actor_id).fetch_optional(&mut *a.tx).await?;
    let value = if let Some(v) = command {
        json!({"command":v})
    } else {
        sqlx::query_scalar("SELECT jsonb_build_object('id',p.id,'status',CASE WHEN p.client_revision!=c.revision OR p.fence!=$4 OR p.expires_at<clock_timestamp() THEN 'failed' WHEN p.status='complete' THEN 'completed' ELSE p.status END) FROM memory_client_probes p JOIN memory_clients c ON c.id=p.client_id WHERE p.id=$1 AND p.binding_id=$2 AND p.actor_id=$3")
                .bind(id).bind(s.binding_id).bind(s.actor_id).bind(serde_json::to_value(f)?).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?
    };
    Ok(value)
}
