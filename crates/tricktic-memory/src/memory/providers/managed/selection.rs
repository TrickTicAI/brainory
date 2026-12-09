use super::*;
impl Manager {
    /// Recovery debits one slot per dispatched subscription invocation. An optional
    /// qualification probe is a separate invocation, so use the verified active CLI.
    pub(crate) async fn capture_recovery_effect(&self, effect: Uuid) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM memory_job_effects e JOIN memory_capture_recovery_jobs j USING(job_id) WHERE e.effect_id=$1)",
        )
        .bind(effect)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Bounded inference must not download, qualify or activate a candidate.
    /// Return only the verified active package, retaining its cleanup lease.
    pub async fn select_active(&self, tenant: Uuid, tool: Tool) -> Result<Executable> {
        let _operation = self.operation(tenant, tool).await?;
        let mut tx = self.pool.begin().await?;
        let state = Self::state(&mut tx, tenant, tool, false).await?;
        let active = state.active.as_ref().ok_or(Error::Unqualified)?;
        active.verify()?;
        let path = active.executable();
        tx.commit().await?;
        self.lease(tenant, tool, path)
    }

    /// Keep this lease alive until the queued/running call (including login) ends.
    pub async fn select<F, Fut>(
        &self,
        tenant: Uuid,
        tool: Tool,
        authenticated: bool,
        qualify: F,
    ) -> Result<Executable>
    where
        F: FnOnce(PathBuf) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        let _operation = self.operation(tenant, tool).await?;
        let path = self
            .select_path(tenant, tool, authenticated, qualify)
            .await?;
        self.lease(tenant, tool, path)
    }
    fn lease(&self, tenant: Uuid, tool: Tool, path: PathBuf) -> Result<Executable> {
        let root = self.tool_root(tenant, tool)?;
        let relative = path.strip_prefix(&root).map_err(|_| Error::Integrity)?;
        let name = relative.components().next().ok_or(Error::Integrity)?;
        if !matches!(name, std::path::Component::Normal(_)) {
            return Err(Error::Integrity);
        }
        Executable::managed(path.clone(), &root.join(name))
    }
    /// The returned absolute path is immutable for the whole caller's run.
    async fn select_path<F, Fut>(
        &self,
        tenant: Uuid,
        tool: Tool,
        authenticated: bool,
        qualify: F,
    ) -> Result<PathBuf>
    where
        F: FnOnce(PathBuf) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        self.ensure_storage()?;
        let mut tx = self.pool.begin().await?;
        let observed = Self::state(&mut tx, tenant, tool, false).await?;
        if let Some(active) = &observed.active {
            // Existing calls never wait for a release server. Checks run in
            // the scheduler and a due on-demand check is detached from this call.
            if observed.pending.is_none() || observed.refused {
                active.verify()?;
                let path = active.executable();
                tx.commit().await?;
                if observed.due(now()) {
                    let manager = self.clone();
                    tokio::spawn(async move {
                        let _ = manager.check(tenant, tool).await;
                    });
                }
                return Ok(path);
            }
            let lock: bool =
                sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1,73))")
                    .bind(format!("{tenant}:{}", tool.key()))
                    .fetch_one(&mut *tx)
                    .await?;
            if !lock {
                active.verify()?;
                return Ok(active.executable());
            }
        }
        let mut state = Self::state(&mut tx, tenant, tool, true).await?;
        if let Err(e) = self.refresh(tenant, tool, &mut state).await {
            if let Some(detail) = state.failed(&e, now()) {
                Self::record_limited(&mut tx, tenant, tool, detail).await?;
            }
        }
        if authenticated && !state.refused {
            if let Some(candidate) = state.pending.clone() {
                match candidate.verify().map(|_| candidate.executable()) {
                    Ok(path) => match qualify(path).await {
                        Ok(()) if candidate.verify().is_ok() => {
                            let detail = serde_json::json!({"version":candidate.release.version,
                                "previous":state.active.as_ref().map(|p| &p.release.version)});
                            sqlx::query("INSERT INTO memory_account_settings_history(account_id,actor_id,actor_kind,kind,subject,action,detail) VALUES($1,$2,'system','account',$3,'cli_version_qualified',$4)")
                                .bind(tenant).bind(Uuid::nil()).bind(tool.provider()).bind(detail)
                                .execute(&mut *tx).await?;
                            state.previous = state.active.replace(candidate);
                            state.pending = None;
                            state.reason = None;
                            state.candidate = None;
                        }
                        Ok(()) => {
                            state.reason = Some(Error::Integrity.to_string());
                            state.refused = true;
                        }
                        Err(e) => {
                            state.reason = Some(e.to_string());
                            state.refused = true;
                        }
                    },
                    Err(e) => {
                        state.reason = Some(e.to_string());
                        state.refused = true;
                    }
                }
            }
        }
        let selected = if authenticated {
            state.active.as_ref()
        } else {
            state
                .active
                .as_ref()
                .or(state.pending.as_ref().filter(|_| !state.refused))
        };
        let path = selected.ok_or(Error::Unqualified).and_then(|p| {
            p.verify()?;
            Ok(p.executable())
        });
        Self::save(&mut tx, tenant, tool, &state).await?;
        tx.commit().await?;
        path
    }
}
