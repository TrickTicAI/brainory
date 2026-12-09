//! Private metadata preparation while the target remains Off, paused and restore
//! closed. Runtime admission owns the independent roster pin through SQL commit.
//! This is not a production router, installation authorization or capture gate.
use super::*;
use crate::memory::{
    control_plane::cutover_roster::{Disposition, Principal, Role},
    store::items::{PreparedFleet, ServiceIdentity},
};

/// An authenticated API/ADE transaction with one exact desired native home.
/// Consuming methods cannot detach desired data from the admission transaction.
pub(in crate::memory) struct PreparedClient {
    prepared: PreparedFleet,
}

impl Fleet {
    // Available only through an explicitly selected closed preparation context.
    pub(in crate::memory) async fn prepare_client(
        &self,
        scope: &Scope,
        fence: &Fence,
        service: ServiceIdentity,
        home_component_id: Uuid,
    ) -> Result<PreparedClient> {
        Ok(PreparedClient {
            prepared: self
                .store
                .prepare_fleet(scope, fence, service, home_component_id)
                .await?,
        })
    }
}

// Every operation requires explicit preparation composition and fresh admission.
impl PreparedClient {
    fn desired(&self) -> Result<(Uuid, Uuid, Uuid, &str, &str)> {
        let c = &self.prepared.desired;
        if c.role != Role::NativeHome {
            return Err(Error::Denied);
        }
        match &c.principal {
            Principal::Client {
                id,
                host_id,
                daemon_id,
                account,
                home,
            } => Ok((*id, *host_id, *daemon_id, account, home)),
            _ => Err(Error::Denied),
        }
    }

    fn active(&self) -> Result<()> {
        if self.prepared.desired.desired != Disposition::Active {
            return Err(Error::Denied);
        }
        Ok(())
    }

    async fn enrolled(&mut self) -> Result<(Uuid, Uuid, Uuid)> {
        let (client, host, daemon, account, path) = self.desired()?;
        let account = account.to_owned();
        let path = path.to_owned();
        let a = &mut self.prepared.access;
        let row = sqlx::query("SELECT host_id,daemon_id,home,origin,erased FROM memory_clients WHERE id=$1 AND binding_id=$2 FOR UPDATE")
            .bind(client).bind(a.scope.binding_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        let home: Home = serde_json::from_value(row.try_get("home")?)?;
        if row.try_get::<Uuid, _>("host_id")? != host
            || row.try_get::<Uuid, _>("daemon_id")? != daemon
            || home.account != account
            || home.path != path
            || row.try_get::<String, _>("origin")? != self.prepared.origin
            || row.try_get::<bool, _>("erased")?
        {
            return Err(Error::Conflict);
        }
        Ok((client, host, daemon))
    }

    async fn command(&mut self, id: Uuid, effects: bool) -> Result<Uuid> {
        let (client, _, daemon) = self.enrolled().await?;
        let a = &mut self.prepared.access;
        let action: String = sqlx::query_scalar("SELECT action FROM memory_client_commands WHERE id=$1 AND client_id=$2 AND binding_id=$3 AND actor_id=$4")
            .bind(id).bind(client).bind(a.scope.binding_id).bind(a.scope.actor_id)
            .fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        if effects
            && self.prepared.desired.desired == Disposition::FencedOffline
            && action != "revoke"
        {
            return Err(Error::Denied);
        }
        Ok(daemon)
    }

    pub(in crate::memory) async fn enroll(mut self, home: AttestedHome) -> Result<Uuid> {
        self.active()?;
        let (client, host, daemon, account, path) = self.desired()?;
        if home.host != host
            || home.daemon != daemon
            || home.home.account != account
            || home.home.path != path
            || home.authority_origin != self.prepared.origin
        {
            return Err(Error::Denied);
        }
        let id = admitted::enroll_pinned(&mut self.prepared.access, home, client).await?;
        self.prepared.access.commit().await?;
        Ok(id)
    }

    /// Connection evidence is authenticated by ADE's daemon membership check.
    /// Online metadata is not an installed credential or coverage acknowledgement.
    pub(in crate::memory) async fn connection(
        mut self,
        supplied_daemon: Uuid,
        online: bool,
    ) -> Result<()> {
        if online {
            self.active()?;
        }
        let (_, host, daemon) = self.enrolled().await?;
        if daemon != supplied_daemon {
            return Err(Error::Denied);
        }
        admitted::connection(&mut self.prepared.access, host, daemon, online).await?;
        self.prepared.access.commit().await
    }

    pub(in crate::memory) async fn request(
        mut self,
        action: Action,
        revision: i64,
        key: &str,
    ) -> Result<Uuid> {
        if action != Action::Revoke {
            self.active()?;
        }
        let (client, host, _) = self.enrolled().await?;
        let a = &mut self.prepared.access;
        // A retired request cannot revoke a newer installation while replaying
        // an old cleanup receipt. Exact retries must still bind its generation.
        let prior: Option<(String, i64, i64)> = sqlx::query_as("SELECT q.action,q.generation,c.generation FROM memory_client_commands q JOIN memory_clients c ON c.id=q.client_id WHERE q.binding_id=$1 AND q.actor_id=$2 AND q.request_key=$3")
            .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(key).fetch_optional(&mut *a.tx).await?;
        if prior.is_some_and(|(old_action, generation, current)| {
            old_action != action_name(action) || generation != current
        }) {
            return Err(Error::Conflict);
        }
        if action == Action::Revoke {
            credentials::revoke_history(a, client).await?;
            // Never invalidate pending cleanup merely because the home is offline.
            sqlx::query("UPDATE memory_client_commands SET state='failed' WHERE client_id=$1 AND state='pending' AND action!='revoke'")
                .bind(client).execute(&mut *a.tx).await?;
        }
        let id = admitted::request(a, host, action, revision, key).await?;
        self.prepared.access.commit().await?;
        Ok(id)
    }

    pub(in crate::memory) async fn pending_delivery(mut self, id: Uuid) -> Result<Option<Uuid>> {
        self.command(id, true).await?;
        let result = admitted::pending_delivery(&mut self.prepared.access, id).await?;
        self.prepared.access.commit().await?;
        Ok(result)
    }

    /// Raw agent credentials are released only after final roster/Scope/Fence
    /// checks and commit. They must remain on the authenticated daemon channel.
    pub(in crate::memory) async fn delivery(
        mut self,
        id: Uuid,
        supplied_daemon: Uuid,
    ) -> Result<Command> {
        let daemon = self.command(id, true).await?;
        if daemon != supplied_daemon {
            return Err(Error::Denied);
        }
        let result = admitted::delivery(&mut self.prepared.access, id, daemon).await?;
        self.prepared.access.commit().await?;
        Ok(result)
    }

    pub(in crate::memory) async fn acknowledge(
        mut self,
        id: Uuid,
        supplied_daemon: Uuid,
        report: Report,
    ) -> Result<()> {
        let daemon = self.command(id, true).await?;
        if daemon != supplied_daemon {
            return Err(Error::Denied);
        }
        admitted::acknowledge(&mut self.prepared.access, daemon, id, report).await?;
        self.prepared.access.commit().await
    }

    pub(in crate::memory) async fn delivery_failed(
        mut self,
        id: Uuid,
        supplied_daemon: Uuid,
        reason: memory_protocol::memory::integration::DeliveryFailure,
    ) -> Result<()> {
        let daemon = self.command(id, true).await?;
        if daemon != supplied_daemon {
            return Err(Error::Denied);
        }
        admitted::delivery_failed(&mut self.prepared.access, id, daemon, reason).await?;
        self.prepared.access.commit().await
    }

    pub(in crate::memory) async fn status(mut self) -> Result<Value> {
        let (_, host, _) = self.enrolled().await?;
        let mut value = admitted::status(&mut self.prepared.access, host).await?;
        if let Some(actions) = value["allowed_actions"].as_array_mut() {
            actions.retain(|action| action != "verify");
        }
        if self.prepared.desired.desired == Disposition::FencedOffline {
            value["allowed_actions"] = json!(["revoke"]);
            value["command_ready"] = json!(false);
        }
        self.prepared.access.commit().await?;
        Ok(value)
    }

    pub(in crate::memory) async fn receipt(mut self, id: Uuid) -> Result<Value> {
        self.command(id, false).await?;
        let value = admitted::receipt(&mut self.prepared.access, id).await?;
        self.prepared.access.commit().await?;
        Ok(value)
    }
}

impl Fleet {
    pub(in crate::memory) async fn prepare_host(
        &self,
        scope: &Scope,
        fence: &Fence,
        service: ServiceIdentity,
        host: Uuid,
    ) -> Result<PreparedClient> {
        let component = self
            .store
            .context()
            .home_component(scope.binding_id, Some(host), None)
            .map_err(roster_error)?;
        self.prepare_client(scope, fence, service, component).await
    }

    pub(in crate::memory) async fn prepare_command(
        &self,
        scope: &Scope,
        fence: &Fence,
        service: ServiceIdentity,
        command: Uuid,
    ) -> Result<PreparedClient> {
        // This is only a selector hint, never admission. The exact command and
        // client are checked again inside the independently pinned transaction.
        let client: Uuid = sqlx::query_scalar("SELECT client_id FROM memory_client_commands WHERE id=$1 AND binding_id=$2 AND actor_id=$3")
            .bind(command).bind(scope.binding_id).bind(scope.actor_id)
            .fetch_optional(self.store.context().pool()).await?.ok_or(Error::NotFound)?;
        let component = self
            .store
            .context()
            .home_component(scope.binding_id, None, Some(client))
            .map_err(roster_error)?;
        self.prepare_client(scope, fence, service, component).await
    }
}

fn roster_error(error: crate::memory::control_plane::cutover_roster::Error) -> Error {
    use crate::memory::control_plane::cutover_roster::Error as R;
    match error {
        R::Invalid => Error::Invalid,
        R::Denied => Error::Denied,
        R::Changed => Error::Conflict,
        R::Unavailable => Error::Unavailable,
    }
}

impl PreparedClient {
    pub(in crate::memory) async fn bind_workspace(
        mut self,
        client: Uuid,
        daemon: Uuid,
        w: workspaces::AttestedWorkspace,
    ) -> Result<Uuid> {
        self.active()?;
        let (expected, _, expected_daemon) = self.enrolled().await?;
        if client != expected || daemon != expected_daemon {
            return Err(Error::Denied);
        }
        let source =
            workspaces::bind_admitted(&mut self.prepared.access, client, daemon, w).await?;
        self.prepared.access.commit().await?;
        Ok(source)
    }
    pub(in crate::memory) async fn observe_workspace(
        mut self,
        client: Uuid,
        daemon: Uuid,
        source: Uuid,
        o: memory_protocol::memory::integration::Observation,
    ) -> Result<()> {
        self.active()?;
        let (expected, _, expected_daemon) = self.enrolled().await?;
        if client != expected || daemon != expected_daemon {
            return Err(Error::Denied);
        }
        crate::memory::capture::attested::observe_client(
            &mut self.prepared.access,
            client,
            daemon,
            source,
            o,
        )
        .await?;
        self.prepared.access.commit().await
    }
}
