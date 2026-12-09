//! Explicit, owner-only estimand transitions; never upgrade a running study.
use super::*;
pub const LEGACY: &str = "all-memory/v1";
pub const STANDING: &str = "standing-only-vs-task/v2";

pub(in crate::memory) async fn version(a: &mut Access) -> Result<String> {
    Ok(sqlx::query_scalar::<_, String>(
        "SELECT policy_version FROM memory_causal_ab_settings WHERE binding_id=$1",
    )
    .bind(a.scope.binding_id)
    .fetch_optional(&mut *a.tx)
    .await?
    .unwrap_or_else(|| LEGACY.into()))
}

pub(in crate::memory) async fn standing_allowed(
    a: &mut Access,
    session: Option<Uuid>,
) -> Result<bool> {
    let Some(session) = session else {
        return Ok(false);
    };
    // Assignment identity is immutable. Legacy controls remain legacy controls,
    // even if a later study opts into the new baseline.
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_causal_ab_sessions c JOIN memory_causal_ab_settings s USING(binding_id) WHERE c.binding_id=$1 AND c.actor_id=$2 AND c.session_id=$3 AND c.policy_version=$4 AND s.policy_version=$4 AND c.revision=s.revision)")
        .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(session).bind(STANDING).fetch_one(&mut *a.tx).await?)
}

pub(super) async fn archive(a: &mut Access) -> Result<()> {
    sqlx::query("INSERT INTO memory_causal_ab_report_history(binding_id,revision,day,report) SELECT binding_id,(report->>'experiment_revision')::bigint,day,report FROM memory_quality_runs WHERE binding_id=$1 AND kind='causal_ab' AND report ? 'experiment_revision' ON CONFLICT DO NOTHING")
        .bind(a.scope.binding_id).execute(&mut *a.tx).await?;
    Ok(())
}

pub fn estimand(version: &str) -> &'static str {
    if version == STANDING {
        "standing-only vs standing-plus-task-recall"
    } else {
        "no-automatic-memory vs automatic-memory"
    }
}

impl Quality {
    pub async fn causal_ab_policy(
        &self,
        s: &Scope,
        f: &Fence,
        expected: i64,
        policy: &str,
    ) -> Result<Value> {
        if s.actor_kind != ActorKind::Owner || s.scope_type != "project" {
            return Err(Error::Denied);
        }
        if ![LEGACY, STANDING].contains(&policy) {
            return Err(Error::Invalid);
        }
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        let row: Option<(bool,i64,String)> = sqlx::query_as("SELECT enabled,revision,policy_version FROM memory_causal_ab_settings WHERE binding_id=$1 FOR UPDATE")
            .bind(s.binding_id).fetch_optional(&mut *a.tx).await?;
        let (enabled, revision, old) = row.ok_or(Error::NotFound)?;
        if revision != expected || enabled {
            return Err(Error::Conflict);
        }
        if policy != old {
            archive(&mut a).await?;
            sqlx::query("UPDATE memory_causal_ab_settings SET policy_version=$2,revision=revision+1,generation=generation+1 WHERE binding_id=$1")
                .bind(s.binding_id).bind(policy).execute(&mut *a.tx).await?;
        }
        a.commit().await?;
        Ok(
            json!({"policy_version":policy,"estimand":estimand(policy),"enabled":false,"revision":revision+i64::from(policy!=old)}),
        )
    }
}
