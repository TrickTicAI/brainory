use super::*;
use memory_protocol::memory::{capture, CoverageState};
use sqlx::Row;

const SOURCE_LIMIT: i64 = 512;

impl Controls {
    /// Owner-scoped observed membership, never an attestation that every host
    /// or producer has enrolled. Inspecting does not refresh a source heartbeat.
    pub async fn inspect(&self, scope: &Scope, fence: &Fence) -> Result<Inspection> {
        owner(scope)?;
        let mut a = self
            .store
            .access(scope, fence, "memory.inspect", false)
            .await?;
        let known_source_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM memory_capture_sources WHERE binding_id=$1 AND NOT erased",
        )
        .bind(scope.binding_id)
        .fetch_one(&mut *a.tx)
        .await?;
        let active_client_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM memory_clients WHERE binding_id=$1 AND NOT erased AND NOT revoked",
        )
        .bind(scope.binding_id)
        .fetch_one(&mut *a.tx)
        .await?;
        let rows = sqlx::query(
            "SELECT s.id,s.client_version,s.fence,s.last_seen,\
             s.last_seen BETWEEN clock_timestamp()-interval '60 seconds' AND clock_timestamp()+interval '1 second' AS fresh,\
             EXISTS(SELECT 1 FROM memory_clients c JOIN memory_facade_grants g ON g.id=c.credential_id \
             WHERE c.binding_id=s.binding_id AND c.host_id=s.host_id AND NOT c.erased AND NOT c.revoked \
             AND g.actor_kind='agent' AND g.actor_id=s.actor_id AND g.binding_id=s.binding_id \
             AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() \
             AND security_authority_current(g.security_generation) \
             AND EXISTS(SELECT 1 FROM jsonb_each(c.workspaces) w WHERE w.value->>'source_id'=s.id::text)) AS enrolled \
             FROM memory_capture_sources s WHERE s.binding_id=$1 AND NOT s.erased ORDER BY s.id LIMIT $2",
        )
        .bind(scope.binding_id)
        .bind(SOURCE_LIMIT)
        .fetch_all(&mut *a.tx)
        .await?;
        let expected = serde_json::to_value(fence)?;
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let mut sources = Vec::with_capacity(rows.len());
        for row in rows {
            let seen: Option<time::OffsetDateTime> = row.try_get("last_seen")?;
            let observed: Option<serde_json::Value> = row.try_get("fence")?;
            let parsed = observed
                .as_ref()
                .and_then(|value| serde_json::from_value::<Fence>(value.clone()).ok());
            let state = if row.try_get::<i32, _>("client_version")? != capture::VERSION as i32 {
                CoverageState::Unsupported
            } else if !row.try_get::<bool, _>("enrolled")? {
                CoverageState::Pending
            } else if row.try_get::<Option<bool>, _>("fresh")?.unwrap_or(false)
                && observed.as_ref() == Some(&expected)
            {
                CoverageState::Verified
            } else {
                CoverageState::Stale
            };
            sources.push(Coverage {
                component_id: row.try_get("id")?,
                state,
                observed_policy_epochs: parsed.map(|f| f.policy_epochs).unwrap_or_default(),
                expires_at: seen
                    .map(|t| (t.unix_timestamp() + 60).min(now + 60))
                    .unwrap_or(now),
            });
        }
        let result = Inspection {
            contract: VERSION.into(),
            fence: fence.clone(),
            known_source_count,
            active_client_count,
            sources,
            truncated: known_source_count > SOURCE_LIMIT,
            inventory_complete: false,
            activation_blockers: vec![
                "complete_authority_inventory_unqualified",
                "independent_deletion_ledger_unqualified",
                "all_family_restore_unqualified",
                "production_authority_unqualified",
            ],
        };
        a.commit().await?;
        Ok(result)
    }
}
