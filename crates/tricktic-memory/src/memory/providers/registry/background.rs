//! Durable account circuit for background calls only. Interactive calls retain
//! their own admission behavior. No source content is stored in this circuit.
use super::*;
use sqlx::{Postgres, Transaction};

impl Providers {
    pub(super) async fn background_admit(
        tx: &mut Transaction<'static, Postgres>,
        tenant: Uuid,
        provider: &str,
        revision: i64,
        effect: Uuid,
        adapters: &[String],
    ) -> Result<()> {
        sqlx::query("INSERT INTO memory_background_accounts(tenant_id,provider,credential_revision,adapters) VALUES($1,$2,$3,$4) ON CONFLICT(tenant_id,provider,credential_revision) DO UPDATE SET adapters=ARRAY(SELECT DISTINCT unnest(memory_background_accounts.adapters||excluded.adapters))")
            .bind(tenant).bind(provider).bind(revision).bind(adapters).execute(&mut **tx).await?;
        let (paused, due, probe_free): (bool, bool, bool) = sqlx::query_as("SELECT paused_until IS NOT NULL,coalesce(paused_until<=clock_timestamp(),true),coalesce(probe_until<=clock_timestamp(),true) FROM memory_background_accounts WHERE tenant_id=$1 AND provider=$2 AND credential_revision=$3 FOR UPDATE")
            .bind(tenant).bind(provider).bind(revision).fetch_one(&mut **tx).await?;
        if paused {
            if !due || !probe_free {
                return Err(Error::Quota);
            }
            // Longer than the maximum call deadline. A crashed probe expires;
            // another process can never concurrently probe this account.
            sqlx::query("UPDATE memory_background_accounts SET probe_effect=$4,probe_until=clock_timestamp()+interval '4 minutes' WHERE tenant_id=$1 AND provider=$2 AND credential_revision=$3")
                .bind(tenant).bind(provider).bind(revision).bind(effect).execute(&mut **tx).await?;
        }
        Ok(())
    }

    pub(super) async fn confirmed_outage(&self, effect: Uuid) -> Result<bool> {
        Ok(sqlx::query_scalar("SELECT coalesce(failure->>'class'='unavailable' AND (failure->>'subtype'='not_sent' OR failure->>'terminal_reason'='turn_setup_failed' OR (failure->>'api_status')::integer BETWEEN 500 AND 599),false) FROM memory_provider_usage WHERE id=$1")
            .bind(effect).fetch_optional(&self.pool).await?.unwrap_or(false))
    }
    pub(super) async fn background_result(
        &self,
        tenant: Uuid,
        provider: &str,
        revision: i64,
        effect: Uuid,
        result: &Result<Value>,
    ) -> Result<()> {
        let outage =
            matches!(result, Err(Error::Unavailable)) && self.confirmed_outage(effect).await?;
        if matches!(result, Err(Error::Quota)) || outage {
            // Reset timestamps are parsed by transports from typed metadata,
            // never arbitrary model output. Unknown reset: 1m .. 1h backoff.
            sqlx::query("UPDATE memory_background_accounts SET reason=$5,paused_until=greatest(coalesce(paused_until,clock_timestamp()),coalesce((SELECT to_timestamp((failure->>'reset_at')::double precision) FROM memory_provider_usage WHERE id=$4 AND (failure->>'reset_at')::bigint>extract(epoch FROM clock_timestamp())),clock_timestamp()+make_interval(secs=>least(3600,60*power(2,least(failures,6)))::double precision))),reset_known=EXISTS(SELECT 1 FROM memory_provider_usage WHERE id=$4 AND (failure->>'reset_at')::bigint>extract(epoch FROM clock_timestamp())),failures=least(failures+1,7),probe_effect=NULL,probe_until=NULL,updated_at=clock_timestamp() WHERE tenant_id=$1 AND provider=$2 AND credential_revision=$3")
                .bind(tenant).bind(provider).bind(revision).bind(effect).bind(if outage { "provider_outage" } else { "quota" }).execute(&self.pool).await?;
        } else if result.is_ok() {
            // A late concurrent success cannot clear a pause reported by another
            // call. Only its elected recovery probe may reopen a paused circuit.
            sqlx::query("UPDATE memory_background_accounts SET last_success_at=clock_timestamp(),paused_until=CASE WHEN probe_effect=$4 THEN NULL ELSE paused_until END,failures=CASE WHEN probe_effect=$4 OR paused_until IS NULL THEN 0 ELSE failures END,probe_until=CASE WHEN probe_effect=$4 THEN NULL ELSE probe_until END,probe_effect=CASE WHEN probe_effect=$4 THEN NULL ELSE probe_effect END,updated_at=clock_timestamp() WHERE tenant_id=$1 AND provider=$2 AND credential_revision=$3")
                .bind(tenant).bind(provider).bind(revision).bind(effect).execute(&self.pool).await?;
        } else {
            // An inconclusive recovery probe must not create a call storm.
            sqlx::query("UPDATE memory_background_accounts SET paused_until=greatest(paused_until,clock_timestamp()+interval '1 minute'),probe_effect=NULL,probe_until=NULL,updated_at=clock_timestamp() WHERE tenant_id=$1 AND provider=$2 AND credential_revision=$3 AND probe_effect=$4")
                .bind(tenant).bind(provider).bind(revision).bind(effect).execute(&self.pool).await?;
        }
        Ok(())
    }
}
