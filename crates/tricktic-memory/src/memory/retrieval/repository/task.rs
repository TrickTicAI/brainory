//! Speculative, local-only repository reading during an ordinary task start.
//! Recheck source controls before publishing. Slow or unavailable reads are optional.
use super::*;

/// Passages for a task start, not yet admitted, and the projects they may be from.
pub(in crate::memory::retrieval) struct TaskPassages {
    pub(in crate::memory::retrieval) rows: Vec<Value>,
    pub(in crate::memory::retrieval) sources: Vec<Source>,
}

impl Retrieval {
    pub(in crate::memory::retrieval) async fn task_passages(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        hook: bool,
        purpose: Purpose,
    ) -> Option<TaskPassages> {
        if automatic::trigger(q, hook) != Some("task_boundary") {
            return None;
        }
        let path = location(scope, fence, q, hook, purpose)?;
        let task = super::super::focus::task_text(&q.query);
        let mut query = q.clone();
        query.query = task.to_owned();
        query.automatic = true;
        let current = q
            .query
            .lines()
            .rev()
            .find_map(|l| l.strip_prefix("Repository: "));
        // Global automatic recall is only for explicitly named, other projects.
        // An implicit task stays inside the authenticated project leg.
        if scope.scope_type == "global_user" {
            let (named, _) = named_repos(task);
            if named.iter().all(|r| Some(*r) == current) {
                return None;
            }
        }
        let mut access = self.gate(scope, fence).await.ok()?;
        let mut sources = permitted_sources(&mut access, scope).await.ok()?;
        if sources.is_empty() {
            return None;
        }
        let votes = history::for_task(&mut access.tx, scope, &query)
            .await
            .ok()?;
        access.commit().await.ok()?;
        if scope.scope_type == "global_user" {
            sources.retain(|s| Some(s.repo.as_str()) != current);
        }
        let allowed: Vec<String> = sources.iter().map(|s| s.repo.clone()).collect();
        let hits = read_library(&path, scope, &query, None, &allowed, &votes)
            .await
            .ok()??;
        Some(TaskPassages {
            rows: displayed(hits),
            sources,
        })
    }

    pub(in crate::memory::retrieval) async fn admit_task_passages(
        &self,
        scope: &Scope,
        fence: &Fence,
        found: TaskPassages,
    ) -> Option<Vec<Value>> {
        self.admitted(scope, fence, found.rows, &found.sources, &TASK_WAITS)
            .await
            .ok()
    }
}

pub(super) fn displayed(hits: Vec<Value>) -> Vec<Value> {
    let mut files = std::collections::HashSet::new();
    let mut passages = Vec::new();
    for hit in hits {
        let (repo, path, section, body, url) = (
            hit["repo"].as_str().expect("ranked passage"),
            hit["path"].as_str().expect("ranked passage"),
            hit["section"].as_str().expect("ranked passage"),
            hit["text"].as_str().expect("ranked passage"),
            hit["url"].as_str().expect("ranked passage"),
        );
        if !files.insert((repo.to_string(), path.to_string())) {
            continue;
        }
        let flat = body.split_whitespace().collect::<Vec<_>>().join(" ");
        let excerpt = if flat.chars().count() > 175 {
            format!("{}…", flat.chars().take(174).collect::<String>().trim_end())
        } else {
            flat
        };
        let line = format!("- [{repo}] {section} — {url} — {excerpt}");
        if line.chars().count() <= 460 {
            passages.push(json!({"repo":repo,"path":path,"revision":hit["revision"],"line":line,"score":hit["score"]}));
        }
        if passages.len() == 3 {
            break;
        }
    }
    passages
}

/// A composed pack can outlive the index that supplied its excerpts. Refuse
/// its stored text once the published project revision or source access changes.
pub(in crate::memory) async fn current_project_revision(a: &mut Access, revision: &str) -> bool {
    let scope = a.scope.clone();
    if scope.scope_type != "project" || !scope.sensitivities.iter().any(|s| s == "internal") {
        return false;
    }
    let Some(path) = location(&scope, &a.fence, &Recall::default(), false, Purpose::Recall) else {
        return false;
    };
    let own = [scope.binding_id];
    if !hold_sources(a, &scope, &own)
        .await
        .is_ok_and(|(held, _)| held == own)
    {
        return false;
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .pragma("trusted_schema", "OFF");
    let Ok(mut db) = SqliteConnection::connect_with(&options).await else {
        return false;
    };
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM heads,library WHERE library.version=1
       AND library.account=? AND heads.repo=? AND heads.revision=?)",
    )
    .bind(scope.tenant_id.to_string())
    .bind(scope.upstream_project_id)
    .bind(revision)
    .fetch_one(&mut db)
    .await
    .unwrap_or(false)
}
