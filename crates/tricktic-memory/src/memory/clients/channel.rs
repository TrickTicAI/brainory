//! Bounded ephemeral delivery. Durable command metadata stays in the fleet DB.
use super::*;
use crate::AppState;
use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::sync::{oneshot, Mutex};
struct Pending {
    user: Uuid,
    daemon: Uuid,
    reply: oneshot::Sender<Reply>,
}
type PendingMap = Arc<Mutex<HashMap<Uuid, Pending>>>;
fn pending() -> &'static PendingMap {
    static MAP: OnceLock<PendingMap> = OnceLock::new();
    MAP.get_or_init(Default::default)
}
/// Invoked only after the WebSocket has authenticated the enrolled daemon.
pub(crate) async fn complete(user: Uuid, daemon: Uuid, reply: Reply) {
    let mut map = pending().lock().await;
    if map
        .get(&reply.request_id)
        .is_some_and(|p| p.user == user && p.daemon == daemon)
    {
        if let Some(p) = map.remove(&reply.request_id) {
            let _ = p.reply.send(reply);
        }
    }
}
impl Fleet {
    /// Setup selects an enrolled daemon ID, never an arbitrary home or account.
    pub async fn enroll_daemon(
        &self,
        app: &AppState,
        s: &Scope,
        f: &Fence,
        daemon: Uuid,
    ) -> Result<Uuid> {
        self.store
            .access(s, f, "memory.manage_clients", true)
            .await?
            .commit()
            .await?;
        let owned:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_facade_accounts a JOIN daemons d ON d.user_id=a.user_id WHERE a.id=$1 AND d.id=$2 AND a.revoked_at IS NULL)")
            .bind(s.tenant_id).bind(daemon).fetch_one(&app.db).await?;
        if !owned || !app.broker.is_daemon_live(daemon).await {
            return Err(Error::Denied);
        }
        let info = app
            .broker
            .daemon_capabilities(daemon)
            .await
            .and_then(|c| c.memory_client)
            .ok_or(Error::Unavailable)?;
        if info.version != VERSION {
            return Err(Error::Unavailable);
        }
        let id = self
            .enroll(
                s,
                f,
                AttestedHome {
                    host: daemon,
                    daemon,
                    home: info.home,
                    authority_origin: app.config.public_base_url.clone(),
                },
            )
            .await?;
        self.connection(s, f, daemon, daemon, true).await?;
        Ok(id)
    }
    pub async fn send(
        &self,
        app: &AppState,
        s: &Scope,
        f: &Fence,
        id: Uuid,
        daemon: Uuid,
    ) -> Result<()> {
        let user:Option<Uuid>=sqlx::query_scalar("SELECT a.user_id FROM memory_facade_accounts a JOIN daemons d ON d.user_id=a.user_id WHERE a.id=$1 AND d.id=$2 AND a.revoked_at IS NULL")
            .bind(s.tenant_id).bind(daemon).fetch_optional(&app.db).await?;
        let user = user.ok_or(Error::Denied)?;
        let command = self.delivery(s, f, id, daemon).await?;
        let (sender, receiver) = oneshot::channel();
        {
            let mut map = pending().lock().await;
            map.retain(|_, p| !p.reply.is_closed());
            if map.len() >= 8 || map.contains_key(&id) {
                return Err(Error::Unavailable);
            }
            map.insert(
                id,
                Pending {
                    user,
                    daemon,
                    reply: sender,
                },
            );
        }
        let result = async {
            app.broker
                .send_server_command(
                    daemon,
                    memory_protocol::CommandType::MemoryClientCommand,
                    format!("memory-client-{id}"),
                    command,
                )
                .await
                .map_err(|_| Error::Unavailable)?;
            let response = tokio::time::timeout(Duration::from_secs(40), receiver)
                .await
                .map_err(|_| Error::Unavailable)?
                .map_err(|_| Error::Unavailable)?;
            if let Some(report) = response.report {
                self.acknowledge(s, f, daemon, id, report).await
            } else {
                if response.error.as_deref() != Some("busy") {
                    let mut a = self.store.access(s, f, "memory.manage_clients", true).await?;
                    sqlx::query("UPDATE memory_client_commands SET state='failed' WHERE id=$1 AND binding_id=$2 AND actor_id=$3 AND state='pending'")
                        .bind(id).bind(s.binding_id).bind(s.actor_id).execute(&mut *a.tx).await?;
                    a.commit().await?;
                }
                Err(Error::Unavailable)
            }
        }
        .await;
        pending().lock().await.remove(&id);
        result
    }
}
