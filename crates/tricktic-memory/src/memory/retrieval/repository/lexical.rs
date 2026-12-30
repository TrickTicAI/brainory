//! Rank both passages and complete files. A question can name a subsystem
//! from the document title and an operation described under a shorter heading.
use super::{HashMap, SqliteConnection};

pub(super) async fn rank(
    db: &mut SqliteConnection,
    expression: &str,
    repositories: &str,
    code_question: bool,
) -> sqlx::Result<HashMap<i64, f64>> {
    // Ordering on the FTS5 rank column lets it serve these limited shortlists
    // directly, with the same field weights used for file and section matches.
    let files: Vec<(String, String)> = sqlx::query_as(
        "SELECT repo,path FROM documents WHERE documents MATCH ? AND rank MATCH 'bm25(0,4,2,1)' AND repo IN
         (SELECT value FROM json_each(?)) ORDER BY rank LIMIT 20",
    )
    .bind(expression)
    .bind(repositories)
    .fetch_all(&mut *db)
    .await?;
    let file_ranks: HashMap<_, _> = files
        .into_iter()
        .enumerate()
        .map(|(rank, file)| (file, rank))
        .collect();
    let sections: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT repo,path,section FROM sections WHERE sections MATCH ? AND rank MATCH 'bm25(0,3,6,1)' AND repo IN
         (SELECT value FROM json_each(?)) ORDER BY rank LIMIT 32",
    )
    .bind(expression)
    .bind(repositories)
    .fetch_all(&mut *db)
    .await?;
    let selected = serde_json::json!(sections).to_string();
    let section_ranks: HashMap<_, _> = sections
        .into_iter()
        .enumerate()
        .map(|(i, key)| (key, i))
        .collect();
    // Both shortlists use the same FTS score. Materialize only the row ID and
    // score. Resolve the shortlisted sections through the file index once.
    let mut hits: Vec<(i64, String, String, String, f64)> = sqlx::query_as(
        "WITH matched AS MATERIALIZED (
             SELECT p.id,bm25(terms,3,6,1) AS cost FROM terms
             JOIN passages p ON p.id=terms.rowid WHERE terms MATCH ?
             AND p.repo IN (SELECT value FROM json_each(?))
         ), strongest AS (
             SELECT id,cost FROM matched ORDER BY cost,id LIMIT 256
         ), section_hits AS (
             SELECT id,cost FROM matched WHERE id IN (
                 SELECT p.id FROM json_each(?) s JOIN passages p
                   ON p.repo=s.value->>0 AND p.path=s.value->>1 AND p.section=s.value->>2
             ) ORDER BY cost,id LIMIT 128
         ), shortlist AS (
             SELECT id,cost FROM strongest UNION ALL SELECT id,cost FROM section_hits
         ) SELECT p.id,p.repo,p.path,p.section,s.cost FROM shortlist s JOIN passages p ON p.id=s.id",
    )
    .bind(expression)
    .bind(repositories)
    .bind(selected)
    .fetch_all(&mut *db)
    .await?;
    hits.sort_unstable_by(|a, b| a.4.total_cmp(&b.4).then(a.0.cmp(&b.0)));
    hits.dedup_by_key(|r| r.0);
    let best_cost = hits.first().map_or(1.0, |r| r.4.abs().max(1e-9));
    let mut scores = HashMap::new();
    for (rank, (id, repo, path, heading, cost)) in hits.into_iter().enumerate() {
        let section = section_ranks
            .get(&(repo.clone(), path.clone(), heading.clone()))
            .map_or(0.0, |rank| 0.85 / (12 + rank) as f64);
        let doc = file_ranks
            .get(&(repo, path))
            .map_or(0.0, |rank| 0.48 / (16 + rank) as f64);
        // A list of declarations locates implementation but cannot explain a
        // procedure. Keep it available when documentation is thin or the user
        // asks for a symbol, path or implementation.
        let kind_weight = if heading == "Code layout" && !code_question {
            0.55
        } else {
            1.0
        };
        let weight = 0.85 / (16 + rank) as f64 + 0.015 * cost.abs() / best_cost + doc + section;
        scores.insert(id, kind_weight * weight);
    }
    Ok(scores)
}

/// Lexical candidates plus matching passages from earlier tasks’ working sets. The ordinary lookup's
/// deadline also bounds this optional work; no embedding or reranking call.
pub(super) async fn task_rank(
    db: &mut SqliteConnection,
    expression: &str,
    repositories: &str,
    code_question: bool,
    votes: &super::history::Votes,
) -> sqlx::Result<(HashMap<i64, f64>, std::collections::HashSet<i64>)> {
    let mut hits: Vec<(i64, f64, String, String)> = sqlx::query_as(
        "SELECT p.id,bm25(terms,3,6,1) AS cost,p.section,p.path FROM terms
         JOIN passages p ON p.id=terms.rowid WHERE terms MATCH ?
         AND p.repo IN (SELECT value FROM json_each(?)) ORDER BY cost,p.id LIMIT 60",
    )
    .bind(expression)
    .bind(repositories)
    .fetch_all(&mut *db)
    .await?;
    let baseline = hits.iter().map(|(id, _, _, _)| *id).collect();
    if votes.values().any(|n| *n >= 2) {
        // Read only files supported by the nearest tasks, through the same
        // repository grant, term index and coverage floor as ordinary candidates.
        let mut paths: Vec<_> = votes.iter().filter(|(_, n)| **n >= 2).collect();
        paths.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        let paths = paths
            .into_iter()
            .take(32)
            .map(|(p, _)| p)
            .collect::<Vec<_>>();
        let extra: Vec<(i64, f64, String, String)> = sqlx::query_as(
            "SELECT p.id,bm25(terms,3,6,1) AS cost,p.section,p.path FROM terms
             JOIN passages p ON p.id=terms.rowid WHERE terms MATCH ?
             AND p.repo IN (SELECT value FROM json_each(?)) AND p.path IN (SELECT value FROM json_each(?))
             ORDER BY cost,p.id LIMIT 60",
        ).bind(expression).bind(repositories).bind(serde_json::json!(paths).to_string())
          .fetch_all(&mut *db).await?;
        hits.extend(extra);
    }
    let scores = hits
        .into_iter()
        .map(|(id, cost, section, _)| {
            let weight = if section == "Code layout" && !code_question {
                0.55
            } else {
                1.0
            };
            (id, -cost * weight)
        })
        .collect();
    Ok((scores, baseline))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Connection;

    #[tokio::test]
    async fn repeated_file_use_can_expand_the_shortlist_within_one_repository() {
        let mut db = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql("CREATE TABLE passages(id INTEGER PRIMARY KEY,repo TEXT,path TEXT,section TEXT,body TEXT);
            CREATE VIRTUAL TABLE terms USING fts5(path,section,body,content='passages',content_rowid='id');
            WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<62)
            INSERT INTO passages SELECT i,CASE WHEN i=62 THEN 'other' ELSE 'repo' END,
            'src/module'||i||'.rs','Code layout','database restore' FROM n;
            INSERT INTO terms(terms) VALUES('rebuild');").execute(&mut db).await.unwrap();
        let repos = r#"["repo"]"#;
        let (baseline, _) = task_rank(&mut db, "restore", repos, true, &HashMap::new())
            .await
            .unwrap();
        assert_eq!(baseline.len(), 60);
        assert!(!baseline.contains_key(&61));
        let votes = HashMap::from([("src/module61.rs".into(), 2), ("src/module62.rs".into(), 6)]);
        let (ranked, original) = task_rank(&mut db, "restore", repos, true, &votes)
            .await
            .unwrap();
        assert!(ranked.contains_key(&61));
        assert!(!original.contains(&61));
        assert!(!ranked.contains_key(&62));
    }
}
