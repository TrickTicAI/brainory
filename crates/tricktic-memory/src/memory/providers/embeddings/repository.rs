//! Operator-only document embedding. Use the ordinary project owner grant,
//! assigned read space, provider policy, custody and dispatch receipts.
use super::*;
use crate::memory::{
    jobs::reindex,
    ports::Permit,
    repository_catalog::{repository, CATALOG},
};
use memory_protocol::{
    memory::jobs::{Purpose, Reference},
    Uuid,
};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    SqlitePool,
};
use std::path::Path;

pub struct Spend(SqlitePool);
/// One committed debit per transport attempt. Dropping it (including on
/// timeout or crash) leaves the full upper bound in the durable total.
pub(super) struct Reservation<'a> {
    ledger: &'a Spend,
    micro_usd: i64,
    group_repo: Option<(&'static str, &'static str)>,
}
impl Reservation<'_> {
    pub(super) async fn settle(self, cost: &Cost) -> std::result::Result<(), adapters::Failure> {
        let Cost::Observed { microusd } = cost else {
            return Ok(());
        };
        let charged = i64::try_from(*microusd).map_err(|_| adapters::Failure::Unavailable)?;
        let mut tx = self
            .ledger
            .0
            .begin()
            .await
            .map_err(|_| adapters::Failure::Unavailable)?;
        sqlx::query("UPDATE spend SET micro_usd=micro_usd-?+? WHERE id=1")
            .bind(self.micro_usd)
            .bind(charged)
            .execute(&mut *tx)
            .await
            .map_err(|_| adapters::Failure::Unavailable)?;
        if let Some((group, repo)) = self.group_repo {
            sqlx::query("UPDATE repo_spend SET micro_usd=micro_usd-?+?, observed_microusd=observed_microusd+?, observed_calls=observed_calls+1 WHERE budget_group=? AND repo=?")
                .bind(self.micro_usd).bind(charged).bind(charged).bind(group).bind(repo)
                .execute(&mut *tx).await.map_err(|_| adapters::Failure::Unavailable)?;
        }
        tx.commit()
            .await
            .map_err(|_| adapters::Failure::Unavailable)
    }
}
impl Spend {
    /// A persistent ledger outside the derived index and disposable Postgres.
    pub async fn open(path: &Path) -> anyhow::Result<Self> {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true),
            )
            .await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS spend(id INTEGER PRIMARY KEY CHECK(id=1), calls INTEGER NOT NULL, micro_usd INTEGER NOT NULL)").execute(&pool).await?;
        sqlx::query("INSERT OR IGNORE INTO spend VALUES(1,0,0)")
            .execute(&pool)
            .await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS repo_spend(budget_group TEXT NOT NULL, repo TEXT NOT NULL, calls INTEGER NOT NULL, micro_usd INTEGER NOT NULL, observed_calls INTEGER NOT NULL DEFAULT 0, observed_microusd INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(budget_group,repo))").execute(&pool).await?;
        Ok(Self(pool))
    }
    pub(super) async fn reserve(
        &self,
        project: &str,
        tokens_upper: u64,
    ) -> std::result::Result<Reservation<'_>, adapters::Failure> {
        // OpenRouter filters the same request at $0.12 per million input
        // tokens. Reserve for every byte + protocol overhead before dispatch.
        // An unknown result retains the entire reservation, including on crash.
        let cost = (tokens_upper * 12).div_ceil(100) as i64;
        let repo = repository(project).ok_or(adapters::Failure::Unavailable)?;
        let mut tx = self
            .0
            .begin()
            .await
            .map_err(|_| adapters::Failure::Unavailable)?;
        let done = sqlx::query("UPDATE spend SET calls=calls+1,micro_usd=micro_usd+? WHERE id=1 AND micro_usd+?<=10000000")
            .bind(cost).bind(cost).execute(&mut *tx).await.map_err(|_|adapters::Failure::Unavailable)?;
        if done.rows_affected() != 1 {
            return Err(adapters::Failure::Quota);
        }
        let group_repo = if let Some(group) = repo.embedding_group.as_deref() {
            let limit = CATALOG
                .budgets_microusd
                .get(group)
                .ok_or(adapters::Failure::Unavailable)?;
            let debit = sqlx::query(
                "INSERT INTO repo_spend(budget_group,repo,calls,micro_usd)
                 SELECT ?,?,1,? WHERE (SELECT coalesce(sum(micro_usd),0) FROM repo_spend WHERE budget_group=?)+?<=?
                 ON CONFLICT(budget_group,repo) DO UPDATE SET calls=calls+1,micro_usd=micro_usd+excluded.micro_usd")
                .bind(group).bind(project).bind(cost).bind(group).bind(cost).bind(limit)
                .execute(&mut *tx).await.map_err(|_| adapters::Failure::Unavailable)?;
            if debit.rows_affected() != 1 {
                return Err(adapters::Failure::Quota);
            }
            Some((group, repo.project.as_str()))
        } else {
            None
        };
        tx.commit()
            .await
            .map_err(|_| adapters::Failure::Unavailable)?;
        Ok(Reservation {
            ledger: self,
            micro_usd: cost,
            group_repo,
        })
    }
}

impl super::super::registry::Providers {
    pub fn for_repository_library(
        context: crate::memory::runtime_authority::RuntimeAuthority,
        custody: std::sync::Arc<super::super::credentials::Custody>,
        spend: Spend,
    ) -> Self {
        let adapter: std::sync::Arc<dyn adapters::Adapter> =
            std::sync::Arc::new(ApiEmbedding::repository(spend));
        let mut providers = Self::with_context(
            context,
            custody,
            std::collections::BTreeMap::from([(OPENROUTER_VOYAGE.into(), adapter)]),
        )
        .with_shipped_search();
        providers.repository_batches = true;
        providers
    }

    pub async fn repository_embeddings(
        &self,
        account: Uuid,
        repo: &str,
        texts: Vec<String>,
    ) -> anyhow::Result<Value> {
        anyhow::ensure!(
            self.repository_batches
                && repository(repo).is_some()
                && !texts.is_empty()
                && texts.len() <= 8
                && texts.iter().all(|s| !s.trim().is_empty()
                    && s.len() <= 8192
                    && crate::memory::domain::raw_secret_signal(s).is_none()),
            "repository batch rejected"
        );
        let binding = sqlx::query_scalar("SELECT id FROM memory_facade_bindings WHERE account_id=$1 AND scope_type='project' AND upstream_project_id=$2 AND revoked_at IS NULL")
            .bind(account).bind(repo).fetch_one(&self.pool).await?;
        let (scope, fence) =
            reindex::owner_principal(&self.pool, binding, self.context().fixture())
                .await?
                .ok_or_else(|| anyhow::anyhow!("repository owner grant unavailable"))?;
        anyhow::ensure!(
            fence.mode == memory_protocol::memory::Mode::Learn
                && !fence.paused
                && scope.sensitivities.iter().any(|s| s == "internal"),
            "repository indexing disabled"
        );
        let mut a = self
            .store
            .access(&scope, &fence, "memory.manage_models", false)
            .await?;
        let (revision, model) = self.embedding_selection(&mut a, None).await?;
        let space = space::validate(&model, revision)?;
        anyhow::ensure!(
            model.provider == OPENROUTER_VOYAGE && space.dimensions == 1024,
            "existing Voyage assignment required"
        );
        self.embedding_admission(&mut a, &model, &["internal".into()])
            .await?;
        let egress_revision:i64=sqlx::query_scalar("SELECT revision FROM memory_retrieval_config WHERE binding_id=$1 AND provider_allowed AND cloud_allowed AND model_space=$2")
            .bind(binding).bind(serde_json::to_value(space)?).fetch_one(&mut *a.tx).await?;
        a.commit().await?;
        let reference = Reference {
            scope,
            fence,
            purpose: Purpose::Replay,
            workspace_id: None,
            observation_id: None,
            sources: vec![],
            egress_revision,
        };
        let effect = Uuid::new_v4();
        let permit = Permit {
            reference: &reference,
            effect_id: effect,
            internal: true,
        };
        let result = self
            .invoke(
                &permit,
                Surface::Embedding,
                revision,
                false,
                false,
                &json!({"texts":texts,"dimensions":1024,"purpose":"document"}),
            )
            .await?;
        let cost: Value = sqlx::query_scalar("SELECT cost FROM memory_provider_usage WHERE id=$1")
            .bind(effect)
            .fetch_one(&self.pool)
            .await?;
        Ok(json!({"vectors":result["vectors"],"cost":cost}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn repository_group_cap_covers_each_repo_and_survives_restart() {
        let dir = std::env::temp_dir().join(format!("repo-group-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("ledger.sqlite");
        let spend = Spend::open(&path).await.unwrap();
        spend
            .reserve("tricktic-games", 25_000_000)
            .await
            .unwrap()
            .settle(&Cost::Observed {
                microusd: 2_999_999,
            })
            .await
            .unwrap();
        // Losing the reply still consumes the full reservation.
        let _lost = spend.reserve("tricktic-courses", 1).await.unwrap();
        spend.0.close().await;
        let spend = Spend::open(&path).await.unwrap();
        assert!(matches!(
            spend.reserve("landing-page-foundation-", 1).await,
            Err(adapters::Failure::Quota)
        ));
        // A rejected group attempt consumes no part of the original budget.
        let total: (i64, i64) = sqlx::query_as("SELECT calls,micro_usd FROM spend")
            .fetch_one(&spend.0)
            .await
            .unwrap();
        assert_eq!(total, (2, 3_000_000));
        // Writer has its own $0.50 ceiling, even with room in the shared ledger.
        spend.reserve("metrix-writer", 4_166_666).await.unwrap();
        spend.0.close().await;
        let spend = Spend::open(&path).await.unwrap();
        assert!(matches!(
            spend.reserve("metrix-writer", 1).await,
            Err(adapters::Failure::Quota)
        ));
        spend.reserve("tricktic-crm", 1).await.unwrap();
        spend.0.close().await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn repository_spend_persists_unknown_calls_and_refuses_over_ten_dollars() {
        let root = std::env::temp_dir().join(format!("repo-spend-{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("ledger.sqlite");
        let budget = Spend::open(&path).await.unwrap();
        sqlx::query("UPDATE spend SET micro_usd=9999998")
            .execute(&budget.0)
            .await
            .unwrap();
        // A settled call frees exactly the unused part, so the next attempt fits.
        budget
            .reserve("tricktic-memory", 10)
            .await
            .unwrap()
            .settle(&Cost::Observed { microusd: 1 })
            .await
            .unwrap();
        // An estimate cannot release any of the reservation.
        budget
            .reserve("tricktic-memory", 1)
            .await
            .unwrap()
            .settle(&Cost::Estimated { microusd: 0 })
            .await
            .unwrap();
        budget.0.close().await;
        let budget = Spend::open(&path).await.unwrap();
        assert!(matches!(
            budget.reserve("tricktic-memory", 1).await,
            Err(adapters::Failure::Quota)
        ));
        let row: (i64, i64) = sqlx::query_as("SELECT calls,micro_usd FROM spend")
            .fetch_one(&budget.0)
            .await
            .unwrap();
        assert_eq!(row, (2, 10_000_000));
        sqlx::query("UPDATE spend SET micro_usd=9999996")
            .execute(&budget.0)
            .await
            .unwrap();
        let pending = budget.reserve("tricktic-memory", 10).await.unwrap();
        budget
            .reserve("tricktic-memory", 10)
            .await
            .unwrap()
            .settle(&Cost::Observed { microusd: 0 })
            .await
            .unwrap();
        pending.settle(&Cost::Unknown).await.unwrap();
        // The previous unknown and this interrupted attempt both remain debited.
        let _interrupted = budget.reserve("tricktic-memory", 10).await.unwrap();
        assert!(matches!(
            budget.reserve("tricktic-memory", 1).await,
            Err(adapters::Failure::Quota)
        ));
        budget.0.close().await;
        std::fs::remove_dir_all(root).unwrap();
    }
}
