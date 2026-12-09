use super::*;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub path: String,
    pub expected_type: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pointer {
    pub host_id: Uuid,
    pub repository_id: Uuid,
    pub workspace_id: Uuid,
    pub observation_id: Uuid,
    pub targets: Vec<Target>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub host_id: Uuid,
    pub repository_id: Uuid,
    pub workspace_id: Uuid,
    pub observation_id: Uuid,
    pub resolver_actor_id: Uuid,
    pub root: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationResult {
    pub path: String,
    pub state: String,
}
impl Pointer {
    pub fn validate(&self) -> Result<()> {
        if self.targets.is_empty() || self.targets.len() > 64 {
            return Err(Error::Invalid);
        }
        let mut seen = std::collections::HashSet::new();
        for t in &self.targets {
            if t.path.is_empty()
                || t.path.len() > 500
                || t.path.starts_with('/')
                || t.path.contains(['\\', '\0'])
                || t.path
                    .split('/')
                    .any(|v| v.is_empty() || v == "." || v == "..")
                || !["file", "directory"].contains(&t.expected_type.as_str())
                || !seen.insert(&t.path)
            {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }
    pub(super) async fn host(&self, a: &mut Access) -> Result<(i64, String, Uuid)> {
        if Some(self.repository_id) != a.scope.repository_id {
            return Err(Error::Denied);
        }
        // Benchmark replay keeps admission locks separately and reads one
        // consistent READ ONLY snapshot. Ordinary delivery retains row locks.
        let read_only: String = sqlx::query_scalar("SHOW transaction_read_only")
            .fetch_one(&mut *a.tx)
            .await?;
        let lock = if read_only == "on" { "" } else { " FOR SHARE" };
        sqlx::query_as(&format!("SELECT revision,root,resolver_actor_id FROM memory_operational_hosts WHERE binding_id=$1 AND host_id=$2 AND repository_id=$3 AND workspace_id=$4 AND observation_id=$5 AND enabled{lock}"))
   .bind(a.scope.binding_id).bind(self.host_id).bind(self.repository_id).bind(self.workspace_id).bind(self.observation_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::Denied)
    }
    pub(super) fn applicability(&self, r: &Record) -> Result<()> {
        if let Applicability::Workspace { observation } = &r.applicability {
            if observation.host_id != self.host_id
                || observation.workspace_id != self.workspace_id
                || observation.id != self.observation_id
            {
                return Err(Error::Denied);
            }
        }
        Ok(())
    }
}
impl Operational {
    pub async fn allow_host(&self, s: &Scope, f: &Fence, h: Host) -> Result<()> {
        if Some(h.repository_id) != s.repository_id
            || !h.root.starts_with('/')
            || h.root.len() > 1000
            || h.root.contains(['\0', '\n'])
        {
            return Err(Error::Invalid);
        }
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", true)
            .await?;
        sqlx::query("INSERT INTO memory_operational_hosts(binding_id,host_id,repository_id,workspace_id,observation_id,resolver_actor_id,root) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(binding_id,host_id,workspace_id) DO UPDATE SET repository_id=excluded.repository_id,observation_id=excluded.observation_id,resolver_actor_id=excluded.resolver_actor_id,root=excluded.root,revision=memory_operational_hosts.revision+1,enabled=true WHERE (memory_operational_hosts.repository_id,memory_operational_hosts.observation_id,memory_operational_hosts.resolver_actor_id,memory_operational_hosts.root,memory_operational_hosts.enabled) IS DISTINCT FROM (excluded.repository_id,excluded.observation_id,excluded.resolver_actor_id,excluded.root,true)")
   .bind(s.binding_id).bind(h.host_id).bind(h.repository_id).bind(h.workspace_id).bind(h.observation_id).bind(h.resolver_actor_id).bind(h.root).execute(&mut *a.tx).await?;
        a.advance().await?;
        a.commit().await
    }
    pub async fn validate_pointer(
        &self,
        s: &Scope,
        f: &Fence,
        id: &str,
        key: &str,
        revision: i64,
    ) -> Result<Value> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        if a.fence.paused || a.effective_mode() == memory_protocol::memory::Mode::Off {
            return Err(Error::Denied);
        }
        let mac =
            a.request_mac(&json!({"operation":"pointer_validate","id":id,"revision":revision}))?;
        if let Some(v) = a.replay_effect(key, &mac).await? {
            a.commit().await?;
            return Ok(v);
        }
        let row = a.stored(id).await?;
        if row.revision != revision || row.recorded_until.is_some() {
            return Err(Error::Conflict);
        }
        let r: Record = serde_json::from_value(row.payload)?;
        a.authorize_record(&r)?;
        if r.kind != "pointer" {
            return Err(Error::Invalid);
        }
        let p: Pointer = serde_json::from_value(r.metadata["operational"].clone())?;
        p.validate()?;
        p.applicability(&r)?;
        let (host_revision, root, actor) = p.host(&mut a).await?;
        let command = Uuid::new_v4();
        let request = json!({"version":1,"command_id":command,"item_id":id,"item_revision":revision,"pointer":p,"root":root});
        sqlx::query("INSERT INTO memory_pointer_commands(id,binding_id,tenant_id,item_id,item_revision,host_id,workspace_id,observation_id,resolver_actor_id,host_revision,request,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,clock_timestamp()+interval '5 minutes')")
   .bind(command).bind(s.binding_id).bind(s.tenant_id).bind(id).bind(revision).bind(p.host_id).bind(p.workspace_id).bind(p.observation_id).bind(actor).bind(host_revision).bind(request).execute(&mut *a.tx).await?;
        let result = a
            .save_effect(
                key,
                &mac,
                vec![id.into()],
                json!({"command_id":command,"state":"pending","item_revision":revision}),
            )
            .await?;
        a.commit().await?;
        Ok(result)
    }
    /// Authenticated resolver credentials see only their configured host's work.
    pub async fn commands(&self, s: &Scope, f: &Fence) -> Result<Value> {
        let mut a = self
            .store
            .access(s, f, "memory.resolve_pointer", false)
            .await?;
        if a.fence.paused || a.effective_mode() == memory_protocol::memory::Mode::Off {
            return Err(Error::Denied);
        }
        let rows:Vec<Value>=sqlx::query_scalar("SELECT c.request FROM memory_pointer_commands c JOIN memory_operational_hosts h ON h.binding_id=c.binding_id AND h.host_id=c.host_id AND h.workspace_id=c.workspace_id JOIN memory_item_versions v ON v.tenant_id=c.tenant_id AND v.id=c.item_id WHERE c.binding_id=$1 AND c.resolver_actor_id=$2 AND c.state='pending' AND c.expires_at>clock_timestamp() AND c.request IS NOT NULL AND h.enabled AND h.revision=c.host_revision AND h.observation_id=c.observation_id AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL AND v.sensitivity=ANY($3) ORDER BY c.created_at,c.id LIMIT 20")
   .bind(s.binding_id).bind(s.actor_id).bind(&s.sensitivities).fetch_all(&mut *a.tx).await?;
        a.commit().await?;
        Ok(json!({"commands":rows}))
    }
    pub async fn complete(
        &self,
        s: &Scope,
        f: &Fence,
        command: Uuid,
        observations: Vec<ObservationResult>,
    ) -> Result<Value> {
        let mut a = self
            .store
            .access(s, f, "memory.resolve_pointer", true)
            .await?;
        if a.fence.paused || a.effective_mode() == memory_protocol::memory::Mode::Off {
            return Err(Error::Denied);
        }
        let row=sqlx::query("SELECT * FROM memory_pointer_commands WHERE id=$1 AND binding_id=$2 AND resolver_actor_id=$3 AND request IS NOT NULL AND expires_at>clock_timestamp() FOR UPDATE")
   .bind(command).bind(s.binding_id).bind(s.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        let id: String = row.try_get("item_id")?;
        let revision: i64 = row.try_get("item_revision")?;
        let current = a.stored(&id).await?;
        if current.revision != revision || current.recorded_until.is_some() {
            return Err(Error::Conflict);
        }
        let r: Record = serde_json::from_value(current.payload)?;
        a.authorize_record(&r)?;
        let p: Pointer = serde_json::from_value(r.metadata["operational"].clone())?;
        p.applicability(&r)?;
        let (host_revision, _, actor) = p.host(&mut a).await?;
        if actor != s.actor_id || host_revision != row.try_get::<i64, _>("host_revision")? {
            return Err(Error::Conflict);
        }
        if observations.len() != p.targets.len()
            || observations.iter().zip(&p.targets).any(|(o, t)| {
                o.path != t.path
                    || !["matched", "missing", "wrong_type", "offline", "failed"]
                        .contains(&o.state.as_str())
            })
        {
            return Err(Error::Invalid);
        }
        let state = observations
            .iter()
            .find(|o| o.state != "matched")
            .map(|o| o.state.as_str())
            .unwrap_or("matched");
        let result = json!({"observations":observations,"state":state,"item_revision":revision});
        if row.try_get::<String, _>("state")? != "pending" {
            if row.try_get::<Option<Value>, _>("result")?.as_ref() != Some(&result) {
                return Err(Error::Conflict);
            }
        } else {
            sqlx::query("UPDATE memory_pointer_commands SET state=$2,result=$3,completed_at=clock_timestamp() WHERE id=$1").bind(command).bind(state).bind(&result).execute(&mut *a.tx).await?;
            a.advance().await?;
        }
        a.commit().await?;
        Ok(result)
    }
}
pub(super) async fn details(a: &mut Access, r: &Record) -> Result<Value> {
    let p: Pointer = match serde_json::from_value(r.metadata["operational"].clone()) {
        Ok(p) => p,
        Err(_) => return Ok(json!({"recallable":false,"state":"definition_missing"})),
    };
    if p.validate().is_err() || p.applicability(r).is_err() {
        return Ok(json!({"recallable":false,"state":"invalid"}));
    }
    let host = p.host(a).await;
    let Ok((revision, _, _)) = host else {
        return Ok(json!({"recallable":false,"state":"host_unavailable"}));
    };
    let state:Option<String>=sqlx::query_scalar("SELECT state FROM memory_pointer_commands WHERE binding_id=$1 AND item_id=$2 AND item_revision=$3 AND host_revision=$4 AND observation_id=$5 AND request IS NOT NULL AND completed_at>clock_timestamp()-interval '24 hours' ORDER BY completed_at DESC,id DESC LIMIT 1")
  .bind(a.scope.binding_id).bind(&r.id).bind(r.revision).bind(revision).bind(p.observation_id).fetch_optional(&mut *a.tx).await?;
    Ok(
        json!({"pointer":p,"revision":r.revision,"recallable":state.as_deref()==Some("matched"),"state":state.unwrap_or("unvalidated".into())}),
    )
}
