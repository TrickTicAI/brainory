//! Read-only, commit-derived libraries. A project grant can read its own repo.
//! A separately authorized global grant can search the owner's shared library.
use super::*;
use crate::memory::repository_catalog::{repository, CATALOG};
mod history;
mod lexical;
mod ranking;
pub(super) mod replay;
mod semantic;
mod task;
use sqlx::{sqlite::SqliteConnectOptions, Connection, Row, SqliteConnection};
use std::{collections::HashMap, path::PathBuf};
pub(in crate::memory) use task::current_project_revision;

fn words(s: &str) -> String {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn named_repos(query: &str) -> (Vec<&'static str>, String) {
    let mut text = format!(" {} ", words(query));
    let mut named = vec![];
    for entry in &CATALOG.repositories {
        let mut found = false;
        for alias in std::iter::once(&entry.project).chain(&entry.aliases) {
            let term = format!(" {} ", words(alias));
            if text.contains(&term) {
                found = true;
                text = text.replace(&term, " ");
            }
        }
        if found {
            named.push(entry.project.as_str());
        }
    }
    // Lowercase "memory" is a common noun. The capitalized product name may
    // also appear alongside a second repository in a cross-project question.
    if !named.contains(&"tricktic-memory")
        && query
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| w == "Memory")
    {
        named.push("tricktic-memory");
        text = text.replace(" memory ", " ");
    }
    (named, text)
}

fn selection(query: &str, current: &str, global: bool) -> (Vec<&'static str>, String) {
    let (named, text) = named_repos(query);
    let repos = CATALOG
        .repositories
        .iter()
        .map(|r| r.project.as_str())
        .filter(|r| (global || *r == current) && (named.is_empty() || named.contains(r)))
        .collect();
    (repos, text)
}

fn search_terms(query: &str) -> Vec<String> {
    super::query::tokens(query)
        .into_iter()
        .filter(|w| {
            super::query::anchored(w, w)
                && ![
                    "project",
                    "repo",
                    "repository",
                    "would",
                    "could",
                    "used",
                    "using",
                    "want",
                    "need",
                    "work",
                    "working",
                    "our",
                    "agent",
                    "should",
                    "the",
                    "does",
                    "its",
                    "what",
                    "and",
                    "how",
                    "from",
                    "this",
                    "which",
                    "who",
                    "where",
                    "when",
                    "why",
                    "explain",
                    "there",
                    "their",
                    "them",
                    "with",
                    "then",
                    "they",
                ]
                .contains(&w.as_str())
        })
        .take(32)
        .collect()
}

pub(super) fn location(
    scope: &Scope,
    fence: &Fence,
    q: &Recall,
    hook: bool,
    purpose: Purpose,
) -> Option<PathBuf> {
    let task = automatic::trigger(q, hook) == Some("task_boundary") && !q.standing_only;
    if ((hook || q.automatic) && !task)
        || q.theme.is_some()
        || q.as_of.is_some()
        || q.valid_at.is_some()
        || q.entity_id.is_some()
        || ((q.workspace_id.is_some() || q.observation_id.is_some())
            && !(task && scope.scope_type == "project"))
        || q.include_historical_workspaces
        || !matches!(purpose, Purpose::Recall)
        || fence.paused
        || fence.mode == Mode::Off
        || !matches!(scope.scope_type.as_str(), "global_user" | "project")
        || !scope.sensitivities.iter().any(|s| s == "internal")
        || (!q.allowed_sensitivities.is_empty()
            && !q.allowed_sensitivities.iter().any(|s| s == "internal"))
    {
        return None;
    }
    let directory = PathBuf::from(std::env::var_os("TRICKTIC_MEMORY_REPO_LIBRARY")?);
    directory
        .is_absolute()
        .then(|| directory.join(format!("{}.sqlite", scope.tenant_id)))
}

fn vector(embedding: Option<&provider::Embedding>) -> Option<&[f64]> {
    let e = embedding?;
    let s = &e.space;
    (s.model == "openrouter-voyage:voyageai/voyage-4-large"
        && s.revision == "voyage-4-large.openrouter-contract.v1"
        && s.normalization == "l2.v1"
        && s.document_encoding == "voyage.document.v1"
        && s.query_encoding == "voyage.query.v1"
        && s.dimensions == 1024
        && e.vector.len() == 1024)
        .then_some(&e.vector)
}

async fn search(
    db: &mut SqliteConnection,
    current: &str,
    global: bool,
    q: &Recall,
    embedding: Option<&provider::Embedding>,
    permitted: &[String],
    votes: &history::Votes,
) -> sqlx::Result<Vec<Value>> {
    let (mut repos, text) = selection(&q.query, current, global);
    repos.retain(|repo| permitted.iter().any(|p| p == repo));
    if repos.is_empty() {
        return Ok(vec![]);
    }
    let terms = search_terms(&text);
    let matches = terms
        .iter()
        .map(|w| format!("\"{w}\""))
        .collect::<Vec<_>>()
        .join(" OR ");
    let allowed = serde_json::to_string(&repos).expect("string array");
    let mut baseline = std::collections::HashSet::new();
    let mut ranks = if matches.is_empty() {
        HashMap::new()
    } else {
        let code_question = text.split_whitespace().any(|w| {
            matches!(
                w,
                "file"
                    | "files"
                    | "path"
                    | "symbol"
                    | "class"
                    | "function"
                    | "method"
                    | "module"
                    | "type"
                    | "implementation"
                    | "implemented"
                    | "implements"
                    | "defined"
                    | "handler"
                    | "struct"
                    | "script"
                    | "source"
                    | "schema"
            )
        });
        if q.automatic {
            let (scores, original) =
                lexical::task_rank(db, &matches, &allowed, code_question, votes).await?;
            baseline = original;
            scores
        } else {
            lexical::rank(db, &matches, &allowed, code_question).await?
        }
    };
    if !q.automatic {
        semantic::blend(db, &allowed, vector(embedding), &mut ranks).await?;
    }
    let ids = serde_json::to_string(&ranks.keys().collect::<Vec<_>>()).expect("integer array");
    let rows = sqlx::query(
        "SELECT p.id,p.repo,p.path,p.section,p.line,p.body,h.revision,n.body AS continuation,b.body AS preceding,b.line AS preceding_line
         FROM passages p JOIN heads h USING(repo)
         LEFT JOIN passages n ON n.id=p.id+1 AND n.repo=p.repo AND n.path=p.path
           AND n.section=p.section AND p.section<>'Code layout' AND n.line>p.line
           AND n.line<=p.line+length(p.body)-length(replace(p.body,char(10),''))+2
         LEFT JOIN passages b ON b.id=p.id-1 AND b.repo=p.repo AND b.path=p.path
           AND b.section=p.section AND p.section<>'Code layout' AND b.line<p.line
           AND p.line<=b.line+length(b.body)-length(replace(b.body,char(10),''))+2
         WHERE p.id IN (SELECT value FROM json_each(?))",
    )
    .bind(ids)
    .fetch_all(&mut *db)
    .await?;
    let mut output = vec![];
    for row in rows {
        let id: i64 = row.try_get("id")?;
        let repo: String = row.try_get("repo")?;
        let path: String = row.try_get("path")?;
        let section: String = row.try_get("section")?;
        let revision: String = row.try_get("revision")?;
        let line: i64 = row.try_get("line")?;
        let body: String = row.try_get("body")?;
        let Some(entry) = repository(&repo) else {
            continue;
        };
        let mut url = reqwest::Url::parse("https://github.com").expect("GitHub origin");
        url.path_segments_mut()
            .expect("hierarchical URL")
            .extend([entry.owner.as_str(), &repo, "blob", &revision])
            .extend(path.split('/'));
        url.set_fragment(Some(&format!("L{line}")));
        let coverage = ranking::coverage(&terms, &format!("{path} {section}"), &body);
        if q.automatic && (coverage - 1.0) * (terms.len() as f64) < 0.60 * terms.len().min(2) as f64
        {
            continue;
        }
        let score = ranks[&id] * coverage * if repo == current { 1.20 } else { 1.0 };
        let mut hit = json!({"source_kind":"repository_passage","repo":repo,"path":path,
            "section":section,"line":line,"revision":revision,"url":url.as_str(),"text":body,"score":score});
        if let Some(next) = row.try_get::<Option<String>, _>("continuation")? {
            hit["continuation"] = json!(next);
        }
        if let Some(previous) = row.try_get::<Option<String>, _>("preceding")? {
            hit["preceding"] = json!(previous);
            hit["preceding_line"] = json!(row.try_get::<i64, _>("preceding_line")?);
        }
        output.push((score, id, hit));
    }
    if votes.values().any(|n| *n >= 2) {
        ranking::apply_file_use(&mut output, &baseline, votes);
    }
    output.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    // Several adjacent chunks can inherit the same strong heading. Show the
    // first hit per section before spending more answer slots on that section.
    let mut seen = std::collections::HashSet::new();
    let (distinct, repeated): (Vec<_>, Vec<_>) = output.into_iter().partition(|(_, _, row)| {
        seen.insert((
            row["repo"].as_str().unwrap_or_default().to_owned(),
            row["path"].as_str().unwrap_or_default().to_owned(),
            if q.automatic {
                String::new()
            } else {
                row["section"].as_str().unwrap_or_default().to_owned()
            },
        ))
    });
    Ok(distinct
        .into_iter()
        .chain(repeated)
        .take(5)
        .map(|(_, _, row)| row)
        .collect())
}

impl Retrieval {
    pub(super) async fn attach_library(
        &self,
        path: &std::path::Path,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        embedding: Option<&provider::Embedding>,
        reply: &mut Value,
    ) -> Result<()> {
        // Hold the authenticated reader and source controls through the snapshot.
        let mut a = self.gate(scope, fence).await?;
        let permitted = permitted_repos(&mut a, scope).await?;
        match tokio::time::timeout(
            Duration::from_secs(6),
            read_library(
                path,
                scope,
                q,
                embedding,
                &permitted,
                &history::Votes::new(),
            ),
        )
        .await
        {
            Ok(Ok(Some(passages))) => reply["repo_passages"] = json!(passages),
            _ => reply["repo_status"] = json!("unavailable"),
        }
        a.commit().await
    }
}

async fn permitted_repos(a: &mut Access, scope: &Scope) -> Result<Vec<String>> {
    let sources: Vec<&str> = CATALOG
        .repositories
        .iter()
        .map(|r| r.project.as_str())
        .collect();
    let permitted = sqlx::query_scalar(
            "SELECT b.upstream_project_id FROM memory_facade_bindings b JOIN memory_item_store_state s ON s.binding_id=b.id
             WHERE b.account_id=$1 AND b.scope_type='project' AND b.revoked_at IS NULL AND s.restore_ready
             AND s.mode <> 'off' AND NOT s.paused AND b.upstream_project_id=ANY($2)
             AND ($3 OR b.id=$4) ORDER BY b.id FOR SHARE OF b,s")
            .bind(scope.tenant_id).bind(sources).bind(scope.scope_type=="global_user").bind(scope.binding_id)
            .fetch_all(&mut *a.tx).await?;
    Ok(permitted)
}

async fn read_library(
    path: &std::path::Path,
    scope: &Scope,
    q: &Recall,
    embedding: Option<&provider::Embedding>,
    permitted: &[String],
    votes: &history::Votes,
) -> sqlx::Result<Option<Vec<Value>>> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .pragma("query_only", "ON")
        .pragma("trusted_schema", "OFF");
    let mut db = SqliteConnection::connect_with(&options).await?;
    let mut tx = db.begin().await?;
    let account: String = sqlx::query_scalar("SELECT account FROM library WHERE version=1")
        .fetch_one(&mut *tx)
        .await?;
    if account != scope.tenant_id.to_string() {
        return Ok(None);
    }
    let global = scope.scope_type == "global_user";
    let current = if global {
        q.project_context.as_deref().unwrap_or("")
    } else {
        &scope.upstream_project_id
    };
    let passages = search(&mut tx, current, global, q, embedding, permitted, votes).await?;
    tx.commit().await?;
    Ok(Some(passages))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_respects_repo_boundaries_and_names() {
        assert_eq!(
            selection("How does CRM deploy?", "example-project", true).0,
            ["tricktic-crm"]
        );
        assert!(selection("How does CRM deploy?", "example-project", false)
            .0
            .is_empty());
        assert_eq!(
            selection("studio and the ADE", "", true).0,
            ["example-project", "tricktic-studio"]
        );
        assert_eq!(
            selection("How do I deploy?", "tricktic-memory", false).0,
            ["tricktic-memory"]
        );
        assert_eq!(
            selection("studioish", "", true).0.len(),
            CATALOG.repositories.len()
        );
        assert_eq!(
            selection("Games and Courses", "", true).0,
            ["tricktic-games", "tricktic-courses"]
        );
        assert_eq!(
            selection("Landing Page Foundation", "landing-page-foundation-", false).0,
            ["landing-page-foundation-"]
        );
        assert!(
            selection("Landing Page Foundation", "landing-page-foundation", false)
                .0
                .is_empty()
        );
        assert_eq!(
            selection("How do CRM and Memory share settings?", "", true).0,
            ["tricktic-memory", "tricktic-crm"]
        );
    }

    #[tokio::test]
    async fn scoped_search_returns_section_body_and_immutable_link() {
        let votes = history::Votes::new();
        let mut db = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql("CREATE TABLE heads(repo TEXT,revision TEXT);
          CREATE TABLE passages(id INTEGER PRIMARY KEY,repo TEXT,path TEXT,section TEXT,line INTEGER,body TEXT,embedding BLOB);
          CREATE VIRTUAL TABLE documents USING fts5(repo UNINDEXED,path,headings,body,tokenize='porter unicode61');
          CREATE VIRTUAL TABLE sections USING fts5(repo UNINDEXED,path,section,body,tokenize='porter unicode61');
          CREATE VIRTUAL TABLE terms USING fts5(path,section,body,content='passages',content_rowid='id', tokenize='porter unicode61');
          INSERT INTO heads VALUES('example-project','abcd');
          INSERT INTO passages VALUES(1,'example-project','docs/build notes.md','Running builds',3,'Reserve a build runner.',NULL);
          INSERT INTO passages VALUES(2,'example-project','docs/build notes.md','Running builds',5,'Wait for its reservation receipt.',NULL);
          INSERT INTO passages VALUES(3,'example-project','docs/build notes.md','Cleanup',6,'Release it.',NULL);
          INSERT INTO terms(terms) VALUES('rebuild');").execute(&mut db).await.unwrap();
        let q = Recall {
            query: "Where does the ADE reserve a build runner?".into(),
            ..Default::default()
        };
        assert!(search(
            &mut db,
            "other",
            false,
            &q,
            None,
            &["example-project".into()],
            &votes
        )
        .await
        .unwrap()
        .is_empty());

        assert!(search(&mut db, "", true, &q, None, &[], &votes)
            .await
            .unwrap()
            .is_empty());
        let rows = search(
            &mut db,
            "",
            true,
            &q,
            None,
            &["example-project".into()],
            &votes,
        )
        .await
        .unwrap();
        assert_eq!(
            rows[0]["url"],
            "https://github.com/trickticai/example-project/blob/abcd/docs/build%20notes.md#L3"
        );
        assert_eq!(rows[0]["text"], "Reserve a build runner.");
        assert_eq!(rows[0]["section"], "Running builds");
        assert_eq!(rows[0]["continuation"], "Wait for its reservation receipt.");
        assert!(rows.iter().all(|hit| hit["continuation"] != "Release it."));
        let q = Recall {
            query: "ADE reservation receipt".into(),
            ..Default::default()
        };
        let later = search(
            &mut db,
            "",
            true,
            &q,
            None,
            &["example-project".into()],
            &votes,
        )
        .await
        .unwrap();
        assert_eq!(later[0]["preceding"], "Reserve a build runner.");
        assert_eq!(later[0]["preceding_line"], 3);
        let task = Recall {
            query: "Reserve the build runner".into(),
            automatic: true,
            ..Default::default()
        };
        let task_hits = search(
            &mut db,
            "",
            true,
            &task,
            None,
            &["example-project".into()],
            &votes,
        )
        .await
        .unwrap();
        assert_eq!(task_hits[0]["url"], rows[0]["url"]);
        assert!(search(
            &mut db,
            "",
            true,
            &Recall {
                query: "tropical mangoes".into(),
                ..task
            },
            None,
            &["example-project".into()],
            &votes
        )
        .await
        .unwrap()
        .is_empty());
    }
}
