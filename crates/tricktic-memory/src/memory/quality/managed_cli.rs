//! Content-free maintenance health, independent of provider-backed quality runs.
use super::*;

impl Quality {
    pub async fn refresh_managed_cli_alarms(
        context: &crate::memory::runtime_authority::RuntimeAuthority,
    ) -> Result<()> {
        if !context.enabled() {
            return Err(Error::Unavailable);
        }
        sqlx::query(include_str!("managed_cli_alarms.sql"))
            .bind(context.fixture())
            .execute(context.pool())
            .await?;
        Ok(())
    }
}
