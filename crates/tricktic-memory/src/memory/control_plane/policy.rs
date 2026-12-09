use super::*;

#[derive(sqlx::FromRow)]
struct Saved {
    authority_epoch: i64,
    grant_revision: i64,
    binding_revision: i64,
    request: serde_json::Value,
    receipt: serde_json::Value,
}

fn restricts(before: &Fence, after: &Restriction) -> bool {
    let rank = |mode: &Mode| match mode {
        Mode::Off => 0,
        Mode::ReadOnly => 1,
        Mode::Learn => 2,
    };
    rank(&after.mode) <= rank(&before.mode) && (!before.paused || after.paused)
}

impl Controls {
    /// The transport supplies authenticated scope and a freshly negotiated
    /// fence. A lost-response retry uses that current fence and the original
    /// request ID/body, and returns the original admission/result pair. It does
    /// not repeat a transition or undo a later restriction. Changed bodies,
    /// actor grants, binding revisions and authority epochs cannot reuse a key.
    /// A caller must negotiate again before its next ordinary operation.
    pub async fn restrict(
        &self,
        scope: &Scope,
        current: &Fence,
        request_id: Uuid,
        desired: Restriction,
    ) -> Result<Receipt> {
        owner(scope)?;
        if request_id.is_nil() || scope.scope_type == "business_context" {
            return Err(Error::Invalid);
        }
        let mut a = self
            .store
            .access(scope, current, "memory.manage_policy", true)
            .await?;
        let previous: Option<Saved> = sqlx::query_as(
            "SELECT authority_epoch,grant_revision,binding_revision,request,receipt FROM memory_control_restrictions WHERE binding_id=$1 AND actor_id=$2 AND request_id=$3",
        )
        .bind(scope.binding_id)
        .bind(scope.actor_id)
        .bind(request_id)
        .fetch_optional(&mut *a.tx)
        .await?;
        let request = serde_json::to_value(&desired)?;
        if let Some(saved) = previous {
            if saved.request != request
                || saved.authority_epoch != scope.authority_epoch
                || saved.grant_revision != scope.grant_revision
                || saved.binding_revision != scope.binding_revision
            {
                return Err(Error::Conflict);
            }
            let receipt = serde_json::from_value(saved.receipt)?;
            a.commit().await?;
            return Ok(receipt);
        }
        if !restricts(current, &desired) {
            return Err(Error::Denied);
        }
        let mut resulting = current.clone();
        if current.mode != desired.mode || current.paused != desired.paused {
            let epoch = resulting.policy_epochs.first_mut().ok_or(Error::Invalid)?;
            *epoch = epoch.checked_add(1).ok_or(Error::Invalid)?;
            resulting.mode = desired.mode.clone();
            resulting.paused = desired.paused;
            // Existing state triggers revoke capture admissions, invalidate
            // source boundaries and cancel jobs/provider work at the new epoch.
            // No inventory, credential or restore fact is manufactured here.
            sqlx::query("UPDATE memory_item_store_state SET mode=$2,paused=$3,policy_epochs=$4 WHERE binding_id=$1")
                .bind(scope.binding_id)
                .bind(match desired.mode { Mode::Off => "off", Mode::ReadOnly => "read_only", Mode::Learn => "learn" })
                .bind(desired.paused)
                .bind(&resulting.policy_epochs)
                .execute(&mut *a.tx)
                .await?;
            a.advance().await?;
        }
        let receipt = Receipt {
            contract: VERSION.into(),
            request_id,
            admission_fence: current.clone(),
            resulting_fence: resulting,
        };
        sqlx::query("INSERT INTO memory_control_restrictions(binding_id,actor_id,authority_epoch,grant_revision,binding_revision,request_id,request,receipt) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(scope.binding_id)
            .bind(scope.actor_id)
            .bind(scope.authority_epoch)
            .bind(scope.grant_revision)
            .bind(scope.binding_revision)
            .bind(request_id)
            .bind(request)
            .bind(serde_json::to_value(&receipt)?)
            .execute(&mut *a.tx)
            .await?;
        a.commit().await?;
        Ok(receipt)
    }
}
