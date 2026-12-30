//! Read-only, commit-derived libraries. A project grant can read its own repo.
//! A separately authorized global grant can search the owner's shared library.
use super::*;
use crate::memory::repository_catalog::{repository, CATALOG};
use memory_protocol::Uuid;
mod history;
mod lexical;
mod ranking;
pub(super) mod replay;
mod semantic;
pub(super) mod task;
use sqlx::{sqlite::SqliteConnectOptions, Connection, Row, SqliteConnection};
use std::{collections::HashMap, future::Future, path::PathBuf};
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

/// Unigrams keep partial matches eligible. A bounded number of adjacent
/// pairs give FTS additional evidence when a file uses the same terminology.
fn match_expression(text: &str, terms: &[String], asked: bool) -> String {
    let mut clauses: Vec<_> = terms.iter().map(|w| format!("\"{w}\"")).collect();
    if asked {
        let anchors: std::collections::HashSet<_> = terms.iter().map(String::as_str).collect();
        let mut seen = std::collections::HashSet::new();
        let words = text.split_whitespace();
        let pairs = words.clone().zip(words.skip(1)).filter(|&(left, right)| {
            left != right
                && anchors.contains(left)
                && anchors.contains(right)
                && seen.insert((left, right))
        });
        clauses.extend(pairs.take(12).map(|(a, b)| format!("\"{a} {b}\"")));
    }
    clauses.join(" OR ")
}

pub(super) fn location(
    scope: &Scope,
    fence: &Fence,
    q: &Recall,
    hook: bool,
    purpose: Purpose,
) -> Option<PathBuf> {
    if fence.paused || fence.mode == Mode::Off || excludes_library(scope, q, hook, purpose) {
        return None;
    }
    let directory = PathBuf::from(std::env::var_os("TRICKTIC_MEMORY_REPO_LIBRARY")?);
    directory
        .is_absolute()
        .then(|| directory.join(format!("{}.sqlite", scope.tenant_id)))
}

fn excludes_library(scope: &Scope, q: &Recall, hook: bool, purpose: Purpose) -> bool {
    let task = automatic::trigger(q, hook) == Some("task_boundary") && !q.standing_only;
    ((hook || q.automatic) && !task)
        || q.theme.is_some()
        || q.as_of.is_some()
        || q.valid_at.is_some()
        || q.entity_id.is_some()
        || ((q.workspace_id.is_some() || q.observation_id.is_some())
            && !(task && scope.scope_type == "project"))
        || q.include_historical_workspaces
        || !matches!(purpose, Purpose::Recall)
        || !matches!(scope.scope_type.as_str(), "global_user" | "project")
        || !scope.sensitivities.iter().any(|s| s == "internal")
        || (!q.allowed_sensitivities.is_empty()
            && !q.allowed_sensitivities.iter().any(|s| s == "internal"))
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
    let matches = match_expression(&text, &terms, !q.automatic);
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
    let asked_terms = terms.iter().map(String::as_str).collect();
    let historical = ranking::asks_for_history(&terms);
    let prefer_guides = ranking::prefers_current_guides(&terms);
    let mut document_weights = HashMap::new();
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
        let preceding_line: Option<i64> = row.try_get("preceding_line")?;
        let evidence = if q.automatic {
            let coverage = ranking::coverage(&terms, &format!("{path} {section}"), &body);
            if (coverage - 1.0) * (terms.len() as f64) < 0.60 * terms.len().min(2) as f64 {
                continue;
            }
            coverage
        } else {
            let file_weight = *document_weights
                .entry(path.clone())
                .or_insert_with(|| ranking::document_weight(&path, historical, prefer_guides));
            ranking::asked_evidence(
                &asked_terms,
                &path,
                &section,
                &body,
                preceding_line.is_none(),
                file_weight,
            )
        };
        let score = ranks[&id] * evidence * if repo == current { 1.20 } else { 1.0 };
        let mut hit = json!({"source_kind":"repository_passage","repo":repo,"path":path,
            "section":section,"line":line,"revision":revision,"url":url.as_str(),"text":body,"score":score});
        if let Some(next) = row.try_get::<Option<String>, _>("continuation")? {
            hit["continuation"] = json!(next);
        }
        if let Some(previous) = row.try_get::<Option<String>, _>("preceding")? {
            hit["preceding"] = json!(previous);
            hit["preceding_line"] = json!(preceding_line);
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
    let (mut distinct, mut repeated): (Vec<_>, Vec<_>) =
        output.into_iter().partition(|(_, _, row)| {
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
    if !q.automatic {
        ranking::prefer_section_openings(&mut distinct, &mut repeated);
        ranking::consider_second_passage(&mut distinct, &mut repeated, &asked_terms);
    }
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
        self.attach_read(scope, fence, reply, |permitted| async move {
            let votes = history::Votes::new();
            let read = read_library(path, scope, q, embedding, &permitted, &votes);
            tokio::time::timeout(Duration::from_secs(6), read)
                .await
                .ok()?
                .ok()?
        })
        .await
    }

    /// `read` gets the projects this reader may see passages of. No lock is held
    /// meanwhile: a save would wait for it. Whatever was found is admitted again
    /// before it is delivered.
    pub(super) async fn attach_read<F: Future<Output = Option<Vec<Value>>>>(
        &self,
        scope: &Scope,
        fence: &Fence,
        reply: &mut Value,
        read: impl FnOnce(Vec<String>) -> F,
    ) -> Result<()> {
        let mut a = self.gate(scope, fence).await?;
        let sources = permitted_sources(&mut a, scope).await?;
        a.commit().await?;
        let found = read(sources.iter().map(|s| s.repo.clone()).collect()).await;
        // Also without passages: the reply already holds memories, which a
        // pause, revocation or erasure during the read must still hold back.
        let missing = found.is_none();
        let rows = found.unwrap_or_default();
        let passages = self
            .admitted(scope, fence, rows, &sources, &LIBRARY_WAITS)
            .await?;
        if missing {
            reply["repo_status"] = json!("unavailable");
        } else {
            reply["repo_passages"] = json!(passages);
        }
        Ok(())
    }

    /// The passages whose reader and source projects are allowed right now. A
    /// project that somebody is changing is asked again after each of `waits`,
    /// then its passages are left out.
    async fn admitted(
        &self,
        scope: &Scope,
        fence: &Fence,
        rows: Vec<Value>,
        sources: &[Source],
        waits: &[Duration],
    ) -> Result<Vec<Value>> {
        let wait = |n: usize| tokio::time::sleep(waits[n]);
        self.admitted_between(scope, fence, rows, sources, waits.len(), wait)
            .await
    }

    /// `wait` runs between two tries, when no transaction is open.
    pub(super) async fn admitted_between<F: Future<Output = ()>>(
        &self,
        scope: &Scope,
        fence: &Fence,
        mut rows: Vec<Value>,
        sources: &[Source],
        waits: usize,
        mut wait: impl FnMut(usize) -> F,
    ) -> Result<Vec<Value>> {
        let shown = |s: &&Source| rows.iter().any(|r| r["repo"] == s.repo);
        let sources: Vec<&Source> = sources.iter().filter(shown).collect();
        let ids: Vec<Uuid> = sources.iter().map(|s| s.binding).collect();
        for n in 0.. {
            let mut a = self.gate(scope, fence).await?;
            let (held, busy) = hold_sources(&mut a, scope, &ids).await?;
            a.commit().await?;
            if busy > 0 && n < waits {
                wait(n).await;
                continue;
            }
            if busy > 0 {
                tracing::info!(
                    projects = busy,
                    "passages left out: their projects were being changed"
                );
            }
            rows.retain(|r| {
                let of = |s: &&Source| r["repo"] == s.repo && held.contains(&s.binding);
                sources.iter().any(of)
            });
            break;
        }
        Ok(rows)
    }
}

/// How long a lookup waits for projects that are being saved to. A task start
/// has 50 ms for the whole check; the library of a lookup has more time.
const TASK_WAITS: [Duration; 2] = [Duration::from_millis(5), Duration::from_millis(10)];
const LIBRARY_WAITS: [Duration; 3] = [
    Duration::from_millis(10),
    Duration::from_millis(30),
    Duration::from_millis(60),
];

/// A project whose passages a reader may see. Its name alone is not enough: it
/// can be closed and registered again under the same name during a lookup.
#[derive(Clone, sqlx::FromRow)]
pub(in crate::memory::retrieval) struct Source {
    #[sqlx(rename = "upstream_project_id")]
    pub(in crate::memory::retrieval) repo: String,
    #[sqlx(rename = "id")]
    pub(in crate::memory::retrieval) binding: Uuid,
}

const SOURCES: &str = "SELECT b.id,b.upstream_project_id FROM memory_facade_bindings b JOIN memory_item_store_state s ON s.binding_id=b.id
 WHERE b.account_id=$1 AND b.scope_type='project' AND b.revoked_at IS NULL AND s.restore_ready
 AND s.mode <> 'off' AND NOT s.paused AND b.upstream_project_id=ANY($2)
 AND ($3 OR b.id=$4) AND ($5::uuid[] IS NULL OR b.id=ANY($5)) ORDER BY b.id";

async fn sources(
    a: &mut Access,
    scope: &Scope,
    only: Option<&[Uuid]>,
    lock: &str,
) -> Result<Vec<Source>> {
    let names: Vec<&str> = CATALOG
        .repositories
        .iter()
        .map(|r| r.project.as_str())
        .collect();
    Ok(sqlx::query_as(&format!("{SOURCES}{lock}"))
        .bind(scope.tenant_id)
        .bind(names)
        .bind(scope.scope_type == "global_user")
        .bind(scope.binding_id)
        .bind(only)
        .fetch_all(&mut *a.tx)
        .await?)
}

/// The projects this reader may see passages of, as saved at this moment. This
/// only chooses what to read. It locks none of them, so every caller asks again
/// right before it delivers (`admitted`).
async fn permitted_sources(a: &mut Access, scope: &Scope) -> Result<Vec<Source>> {
    sources(a, scope, None, "").await
}

/// Which of these projects may still be shown, and how many others are being
/// changed right now. The first stay as they are until the caller's commit.
///
/// EX-309: it never waits for a lock, and a lookup takes no other one after
/// these. The caller holds its own memory's row, and a save in a project holds
/// that project's row when it asks for the owner's global memory: waiting for
/// the project here was a deadlock. A change that is not committed yet may be a
/// pause, so its project counts as not allowed.
pub(super) async fn hold_sources(
    a: &mut Access,
    scope: &Scope,
    ids: &[Uuid],
) -> Result<(Vec<Uuid>, usize)> {
    if ids.is_empty() {
        return Ok((vec![], 0));
    }
    let locked = " FOR SHARE OF b,s SKIP LOCKED";
    let held = sources(a, scope, Some(ids), locked).await?;
    let held: Vec<Uuid> = held.iter().map(|s| s.binding).collect();
    let left: Vec<Uuid> = ids
        .iter()
        .copied()
        .filter(|id| !held.contains(id))
        .collect();
    let busy = if left.is_empty() {
        0
    } else {
        sources(a, scope, Some(&left), "").await?.len()
    };
    Ok((held, busy))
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
    fn asked_phrases_use_adjacent_original_anchors_once() {
        let (_, text) = selection("audit log and retention; audit log", "", true);
        let terms = search_terms(&text);
        let clauses = match_expression(&text, &terms, true);
        assert_eq!(clauses.matches("\"audit log\"").count(), 1);
        assert!(!clauses.contains("\"log retention\""));
        assert!(!match_expression(&text, &terms, false).contains("\"audit log\""));
    }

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

    async fn example_library(db: &mut SqliteConnection) {
        sqlx::raw_sql("CREATE TABLE heads(repo TEXT,revision TEXT);
          CREATE TABLE passages(id INTEGER PRIMARY KEY,repo TEXT,path TEXT,section TEXT,line INTEGER,body TEXT,embedding BLOB);
          CREATE VIRTUAL TABLE documents USING fts5(repo UNINDEXED,path,headings,body,tokenize='porter unicode61');
          CREATE VIRTUAL TABLE sections USING fts5(repo UNINDEXED,path,section,body,tokenize='porter unicode61');
          CREATE VIRTUAL TABLE terms USING fts5(path,section,body,content='passages',content_rowid='id', tokenize='porter unicode61');
          INSERT INTO heads VALUES('example-project','abcd');
          INSERT INTO passages VALUES(1,'example-project','docs/build notes.md','Running builds',3,'Reserve a build runner.',NULL);
          INSERT INTO passages VALUES(2,'example-project','docs/build notes.md','Running builds',5,'Wait for its reservation receipt.',NULL);
          INSERT INTO passages VALUES(3,'example-project','docs/build notes.md','Cleanup',6,'Release it.',NULL);
          INSERT INTO terms(terms) VALUES('rebuild');").execute(db).await.unwrap();
    }

    #[tokio::test]
    async fn asked_replay_matches_the_live_library_with_a_nonlexical_query() {
        let account = memory_protocol::Uuid::new_v4();
        let path = std::env::temp_dir().join(format!("repository-replay-{account}.sqlite"));
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let mut db = SqliteConnection::connect_with(&options).await.unwrap();
        example_library(&mut db).await;
        sqlx::query("CREATE TABLE library(version INTEGER,account TEXT)")
            .execute(&mut db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO library VALUES(1,?)")
            .bind(account.to_string())
            .execute(&mut db)
            .await
            .unwrap();
        let mut document = vec![0_u8; 1024];
        document[0] = 127;
        sqlx::query("UPDATE passages SET embedding=? WHERE id=3")
            .bind(&document)
            .execute(&mut db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO heads VALUES('tricktic-memory','abcd')")
            .execute(&mut db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO passages VALUES(4,'tricktic-memory','extra','Hidden',1,'Private.',?)",
        )
        .bind(document)
        .execute(&mut db)
        .await
        .unwrap();
        db.close().await.unwrap();

        let scope: Scope = serde_json::from_value(json!({
            "tenant_id":account,"actor_id":account,"installation_id":account,"authority_id":account,
            "binding_id":account,"binding_revision":1,"authority_epoch":1,"scope_type":"global_user",
            "upstream_owner_id":"test","upstream_project_id":"","actor_kind":"agent","grant_revision":1,
            "capabilities":["recall"],"sensitivities":["internal"],"read_only":true
        })).unwrap();
        let request = Recall {
            query: "Disjoint vocabulary".into(),
            project_context: Some("example-project".into()),
            ..Default::default()
        };
        let space: ModelSpace = serde_json::from_value(json!({
            "model":"openrouter-voyage:voyageai/voyage-4-large","revision":"voyage-4-large.openrouter-contract.v1",
            "normalization":"l2.v1","document_encoding":"voyage.document.v1","query_encoding":"voyage.query.v1",
            "dimensions":1024,"assignment_revision":1
        })).unwrap();
        let mut vector = vec![0.0; 1024];
        vector[0] = 1.0;
        let permitted = vec!["example-project".to_owned()];
        let leg = json!({"scope":scope,"request":request,"permitted":permitted,
                         "embedding":{"state":"available","space":space,"vector":vector}});
        let live = read_library(
            &path,
            &scope,
            &request,
            Some(&provider::Embedding { space, vector }),
            &permitted,
            &history::Votes::new(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0]["section"], "Cleanup");
        let run = |input| replay::replay_asked_leg(&path, serde_json::from_value(input).unwrap());
        assert_eq!(run(leg.clone()).await.unwrap(), live);
        let mut fallback = leg;
        fallback["embedding"] = json!({"state":"unavailable"});
        assert!(run(fallback).await.unwrap().is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn scoped_search_returns_section_body_and_immutable_link() {
        let votes = history::Votes::new();
        let mut db = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        example_library(&mut db).await;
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
