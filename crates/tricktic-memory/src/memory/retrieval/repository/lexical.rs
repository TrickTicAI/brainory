//! Rank both passages and complete files. A question can name a subsystem
//! from the document title and an operation described under a shorter heading.
use super::{HashMap, SqliteConnection};

pub(super) async fn rank(
    db: &mut SqliteConnection,
    expression: &str,
    repositories: &str,
    code_question: bool,
) -> sqlx::Result<HashMap<i64, f64>> {
    let files: Vec<(String, String)> = sqlx::query_as(
        "SELECT repo,path FROM documents WHERE documents MATCH ? AND repo IN
         (SELECT value FROM json_each(?)) ORDER BY bm25(documents,0,4,2,1) LIMIT 20",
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
        "SELECT repo,path,section FROM sections WHERE sections MATCH ? AND repo IN
         (SELECT value FROM json_each(?)) ORDER BY bm25(sections,0,3,6,1) LIMIT 32",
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
    let mut hits: Vec<(i64, String, String, String, f64)> = sqlx::query_as(
        "SELECT p.id,p.repo,p.path,p.section,bm25(terms,3,6,1) AS cost FROM terms
         JOIN passages p ON p.id=terms.rowid WHERE terms MATCH ?
         AND p.repo IN (SELECT value FROM json_each(?)) ORDER BY cost,p.id LIMIT 256",
    )
    .bind(expression)
    .bind(repositories)
    .fetch_all(&mut *db)
    .await?;
    // A whole section may answer a question using words spread across several
    // chunks. Include its strongest individual passages even when they did
    // not make the global passage shortlist.
    let extra: Vec<(i64, String, String, String, f64)> = sqlx::query_as(
        "SELECT p.id,p.repo,p.path,p.section,bm25(terms,3,6,1) AS cost FROM terms
         JOIN passages p ON p.id=terms.rowid WHERE terms MATCH ? AND (p.repo,p.path,p.section) IN
         (SELECT value->>0,value->>1,value->>2 FROM json_each(?)) ORDER BY cost,p.id LIMIT 128",
    )
    .bind(expression)
    .bind(selected)
    .fetch_all(&mut *db)
    .await?;
    hits.extend(extra);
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

/// One passage-index scan on the automatic path. The ordinary lookup's
/// deadline also bounds this optional work; no embedding or reranking call.
pub(super) async fn task_rank(
    db: &mut SqliteConnection,
    expression: &str,
    repositories: &str,
    code_question: bool,
) -> sqlx::Result<HashMap<i64, f64>> {
    let hits: Vec<(i64, f64, String)> = sqlx::query_as(
        "SELECT p.id,bm25(terms,3,6,1) AS cost,p.section FROM terms
         JOIN passages p ON p.id=terms.rowid WHERE terms MATCH ?
         AND p.repo IN (SELECT value FROM json_each(?)) ORDER BY cost,p.id LIMIT 60",
    )
    .bind(expression)
    .bind(repositories)
    .fetch_all(&mut *db)
    .await?;
    Ok(hits
        .into_iter()
        .map(|(id, cost, section)| {
            let weight = if section == "Code layout" && !code_question {
                0.55
            } else {
                1.0
            };
            (id, -cost * weight)
        })
        .collect())
}
