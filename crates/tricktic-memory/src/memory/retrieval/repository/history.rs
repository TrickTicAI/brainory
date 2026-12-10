//! Only an indexed repository-relative path can modify a passage score.
use super::*;
use memory_protocol::Uuid;
use sqlx::{PgConnection, Postgres, Transaction};

pub(super) type Votes = HashMap<String, i64>;

pub(super) fn relative<'a>(repo: &str, path: &'a str) -> Option<&'a str> {
    let checkout = repository(repo).and_then(|entry| entry.checkout.as_deref());
    let matches_checkout = |name: &str| {
        name == repo
            || Some(name) == checkout
            || matches!(
                (repo, name),
                ("example-project", "rs") | ("landing-page-foundation-", "lpf")
            )
    };
    if path.split('/').any(|p| p == "..") {
        return None;
    }
    if !path.starts_with('/') {
        return Some(path.trim_start_matches("./"));
    }
    let mut remaining = path.trim_start_matches('/');
    while let Some((dir, mut rest)) = remaining.split_once('/') {
        remaining = rest;
        if matches_checkout(dir) {
            if let Some(worktree) = rest.strip_prefix(".worktrees/") {
                rest = worktree.split_once('/')?.1;
            }
            return Some(rest);
        }
        if dir
            .strip_suffix("-wt")
            .or_else(|| dir.strip_suffix("-worktrees"))
            .is_some_and(matches_checkout)
        {
            return Some(rest.split_once('/')?.1);
        }
    }
    None
}

pub(super) struct PriorTask {
    pub binding: Uuid,
    pub actor: Uuid,
    pub session: Option<Uuid>,
    pub repository: Option<Uuid>,
    pub workspace: Option<Uuid>,
    pub observation: Option<Uuid>,
    pub before: OffsetDateTime,
}

impl PriorTask {
    pub(super) async fn votes(
        &self,
        connection: &mut PgConnection,
        repo: &str,
        query: &str,
    ) -> sqlx::Result<Votes> {
        let terms = search_terms(&words(query));
        if terms.is_empty() {
            return Ok(Votes::new());
        }
        let rows: Vec<(String, Uuid)> = sqlx::query_as(include_str!("history.sql"))
            .bind(self.binding)
            .bind(self.actor)
            .bind(self.before)
            .bind(self.session)
            .bind(terms)
            .bind(self.repository)
            .bind(self.workspace)
            .bind(self.observation.map(|v| v.to_string()))
            .fetch_all(connection)
            .await?;
        let mut sessions = HashMap::<String, std::collections::HashSet<Uuid>>::new();
        for (path, session) in rows {
            if let Some(relative) = relative(repo, &path) {
                sessions
                    .entry(relative.to_owned())
                    .or_default()
                    .insert(session);
            }
        }
        Ok(sessions
            .into_iter()
            .map(|(path, sessions)| (path, sessions.len() as i64))
            .collect())
    }
}

pub(super) async fn for_task(
    tx: &mut Transaction<'_, Postgres>,
    scope: &Scope,
    q: &Recall,
) -> sqlx::Result<Votes> {
    if scope.scope_type != "project"
        || !scope.sensitivities.iter().any(|v| v == "normal")
        || !(q.allowed_sensitivities.is_empty()
            || q.allowed_sensitivities.iter().any(|v| v == "normal"))
    {
        return Ok(Votes::new());
    }
    PriorTask {
        binding: scope.binding_id,
        actor: scope.actor_id,
        session: q.session_id,
        repository: scope.repository_id,
        workspace: q.workspace_id,
        observation: q.observation_id,
        before: OffsetDateTime::now_utc(),
    }
    .votes(tx, &scope.upstream_project_id, &q.query)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn earlier_similar_sessions_vote_once_only_on_admitted_repository_paths() {
        let f = crate::memory::retrieval::tests::empty_fixture_with_pool(
            crate::db::test_support::test_pool().await.unwrap(),
        )
        .await;
        let id = Uuid::new_v4();
        let earlier = OffsetDateTime::now_utc() - time::Duration::days(1);
        sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,query_text,session_id,automatic_trigger,created_at) VALUES($1,$2,$3,'recall',1,'[]','Work on board card T-1: Database restore',$1,'task_boundary',$4)")
            .bind(id).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(earlier)
            .execute(&f.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage,binding_wide) VALUES($1,$2,$3,$1,$1,$1,$4,'{}','claude',$1,$1,true)")
            .bind(id).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(f.scope.repository_id)
            .execute(&f.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_capture_admissions(id,source_id,generation,start_offset,end_offset,fence,scope,credential_id,observation,expires_at) VALUES($1,$1,$1,0,10,'{}','{}',$1,'{}',now())")
            .bind(id).execute(&f.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_capture_handoffs(id,source_id,admission_id,generation,start_offset,end_offset,phase,payload,created_at) VALUES($1,$1,$1,$1,0,10,'final',$2,$3)")
            .bind(id).bind(json!({"applicability":"workspace","handoff":{"files_touched":[
                "/dev/demo-wt/unit/src/db.rs","/dev/demo/src/db.rs","/dev/other/src/db.rs","../outside"]}}))
            .bind(earlier+time::Duration::hours(1)).execute(&f.pool).await.unwrap();

        let mut task = PriorTask {
            binding: f.scope.binding_id,
            actor: f.scope.actor_id,
            session: Some(Uuid::new_v4()),
            repository: f.scope.repository_id,
            workspace: None,
            observation: None,
            before: OffsetDateTime::now_utc(),
        };
        let mut db = f.pool.acquire().await.unwrap();
        let query = "Database restore";
        assert_eq!(
            task.votes(&mut db, "demo", query).await.unwrap(),
            Votes::from([("src/db.rs".into(), 1)])
        );
        assert!(task
            .votes(&mut db, "demo", "compile shaders")
            .await
            .unwrap()
            .is_empty());
        task.before = earlier + time::Duration::minutes(1);
        assert!(task.votes(&mut db, "demo", query).await.unwrap().is_empty());
        task.before = OffsetDateTime::now_utc();
        task.session = Some(id);
        assert!(task.votes(&mut db, "demo", query).await.unwrap().is_empty());
        task.session = None;
        sqlx::query("UPDATE memory_capture_sources SET excluded=true WHERE id=$1")
            .bind(id)
            .execute(&mut *db)
            .await
            .unwrap();
        assert!(task.votes(&mut db, "demo", query).await.unwrap().is_empty());
    }
}
