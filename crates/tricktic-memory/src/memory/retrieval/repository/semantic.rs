//! Compare the normalized Voyage query with indexed vectors. Without an
//! admitted query embedding, use the strongest lexical matches as examples to
//! search the other sections of promising files locally. No question leaves this search.
use super::{HashMap, SqliteConnection};
use futures_util::TryStreamExt;

fn normalized(bytes: &[u8]) -> Option<Vec<f64>> {
    let norm = bytes
        .iter()
        .map(|&b| f64::from(b as i8).powi(2))
        .sum::<f64>()
        .sqrt();
    (bytes.len() == 1024 && norm > 0.0)
        .then(|| bytes.iter().map(|&b| f64::from(b as i8) / norm).collect())
}

async fn examples(
    db: &mut SqliteConnection,
    ranks: &HashMap<i64, f64>,
) -> sqlx::Result<Option<Vec<f64>>> {
    let mut best: Vec<_> = ranks.iter().map(|(&i, &s)| (i, s)).collect();
    best.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    let ids = best.iter().take(6).map(|v| v.0).collect::<Vec<_>>();
    let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT id,embedding FROM passages WHERE id IN
        (SELECT value FROM json_each(?)) AND embedding IS NOT NULL",
    )
    .bind(serde_json::json!(ids).to_string())
    .fetch_all(&mut *db)
    .await?;
    if rows.len() < 2 {
        return Ok(None);
    }
    let mut vector = vec![0.0; 1024];
    for (id, bytes) in rows {
        if let Some(unit) = normalized(&bytes) {
            for (out, d) in vector.iter_mut().zip(unit) {
                *out += d * ranks[&id];
            }
        }
    }
    let norm = vector.iter().map(|n| n * n).sum::<f64>().sqrt();
    if norm == 0.0 {
        return Ok(None);
    }
    vector.iter_mut().for_each(|x| *x /= norm);
    Ok(Some(vector))
}

pub(super) async fn blend(
    db: &mut SqliteConnection,
    allowed: &str,
    query: Option<&[f64]>,
    ranks: &mut HashMap<i64, f64>,
) -> sqlx::Result<()> {
    // Put vector evidence on the same scale as this lookup's combined file,
    // section and passage ranks. A strong paraphrase may share no rare words.
    let lexical_peak = ranks.values().copied().fold(1.0_f64 / 16.0, f64::max);
    let estimate;
    let (query, candidates) = match query {
        Some(q) => (q, None),
        None => {
            estimate = examples(db, ranks).await?;
            let Some(q) = estimate.as_deref() else {
                return Ok(());
            };
            // A heading may describe a mechanism while its answer is under
            // another heading in the same file with different vocabulary.
            let mut top: Vec<_> = ranks.iter().map(|(&id, &score)| (id, score)).collect();
            top.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            let ids = top.iter().take(80).map(|x| x.0).collect::<Vec<_>>();
            (q, Some(serde_json::json!(ids).to_string()))
        }
    };
    let mut semantic = vec![];
    // Every allowed vector contributes independently. Sorting is only needed
    // once, for the final scores below. A single cursor also bounds the rows
    // in transit without rebuilding SQLite's sorted set for each page.
    let mut rows = sqlx::query_as::<_, (i64, Vec<u8>)>(
        "SELECT id,embedding FROM passages
         WHERE id>0 AND embedding IS NOT NULL AND repo IN (SELECT value FROM json_each(?))
         AND (? IS NULL OR (repo,path) IN (SELECT repo,path FROM passages
             WHERE id IN (SELECT value FROM json_each(?))))",
    )
    .bind(allowed)
    .bind(candidates.as_deref())
    .bind(candidates.as_deref())
    .fetch(&mut *db);
    while let Some((id, bytes)) = rows.try_next().await? {
        if bytes.len() != query.len() {
            continue;
        }
        let (dot, norm) = bytes
            .iter()
            .zip(query)
            .fold((0.0, 0.0), |(d, n), (&b, &q)| {
                let v = f64::from(b as i8);
                (d + v * q, n + v * v)
            });
        let score = dot / norm.sqrt();
        if !score.is_finite() {
            continue;
        }
        if candidates.is_none() {
            if let Some(lexical) = ranks.get_mut(&id) {
                // Keep lexical evidence even for an orthogonal embedding.
                *lexical *= (1.0 + score.clamp(0.0, 1.0)) / 2.0;
            }
        }
        if score >= 0.2 {
            semantic.push((id, score));
        }
    }
    semantic.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    for (rank, (id, cosine)) in semantic.into_iter().take(96).enumerate() {
        let weight = if candidates.is_some() {
            0.85
        } else {
            16.0 * lexical_peak * cosine.min(1.0)
        };
        *ranks.entry(id).or_default() += weight / (16 + rank) as f64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Connection;

    #[tokio::test]
    async fn vector_cursor_scores_late_rows_and_breaks_ties_by_id_in_one_scan() {
        let mut db = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        // The repository index can return rows in path order. Higher IDs
        // arrive first within a tie, and the best scores lie beyond row 512.
        sqlx::raw_sql(
            "CREATE TABLE passages(id INTEGER PRIMARY KEY, repo TEXT, path TEXT, embedding BLOB);
             CREATE INDEX passage_files ON passages(repo,path);
             WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<8192)
             INSERT INTO passages SELECT i,CASE WHEN i%7=0 THEN 'hidden' ELSE 'allowed' END,
                 printf('%04d',8192-i),CASE WHEN i>8000 THEN x'7f' ELSE x'80' END FROM n;
             INSERT INTO passages VALUES(-1,'allowed','first',x'7f');",
        )
        .execute(&mut db)
        .await
        .unwrap();
        // Bound SQLite VM work independently of host speed. One cursor has
        // ample room; repeatedly sorting the remaining rows for 512-ID pages
        // exhausts the budget before reaching the best matches.
        let mut thousands_of_ops = 0;
        db.lock_handle()
            .await
            .unwrap()
            .set_progress_handler(1000, move || {
                thousands_of_ops += 1;
                thousands_of_ops <= 350
            });
        let mut ranks = HashMap::new();
        blend(&mut db, r#"["allowed"]"#, Some(&[1.0]), &mut ranks)
            .await
            .unwrap();
        let mut ranked: Vec<_> = ranks.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        let expected: Vec<_> = (8001..=8192).filter(|id| id % 7 != 0).take(96).collect();
        assert_eq!(ranked.len(), expected.len());
        for ((id, score), (rank, expected_id)) in
            ranked.into_iter().zip(expected.into_iter().enumerate())
        {
            assert_eq!(id, expected_id);
            assert_eq!(score, 1.0 / (16 + rank) as f64);
        }
    }

    #[tokio::test]
    async fn real_query_space_can_find_nonlexical_hits_only_in_permitted_repositories() {
        let mut db = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        sqlx::query(
            "CREATE TABLE passages(id INTEGER PRIMARY KEY, repo TEXT, path TEXT, embedding BLOB)",
        )
        .execute(&mut db)
        .await
        .unwrap();
        for (id, repo, first) in [
            (1, "allowed", 127_i8),
            (2, "allowed", -127_i8),
            (3, "hidden", 127_i8),
        ] {
            let mut bytes = vec![0_u8; 1024];
            bytes[0] = first as u8;
            sqlx::query("INSERT INTO passages VALUES(?,?,'docs/test.md',?)")
                .bind(id)
                .bind(repo)
                .bind(bytes)
                .execute(&mut db)
                .await
                .unwrap();
        }
        let mut query = vec![0.0; 1024];
        query[0] = 1.0;
        let mut ranks = HashMap::new();
        blend(&mut db, r#"["allowed"]"#, Some(&query), &mut ranks)
            .await
            .unwrap();
        assert_eq!(ranks.len(), 1);
        assert!(ranks.contains_key(&1));

        // A sole lexical match with a contrary embedding must not always
        // outrank a perfect semantic match solely because of score units.
        let mut misleading = HashMap::from([(2, 0.19)]);
        blend(&mut db, r#"["allowed"]"#, Some(&query), &mut misleading)
            .await
            .unwrap();
        assert!(misleading[&1] > misleading[&2]);
        assert!(misleading[&2] > 0.0);

        // Two lexical examples in one document can identify a third section
        // that describes the same mechanism in different words.
        for id in [4, 5] {
            sqlx::query(
                "INSERT INTO passages SELECT ?,repo,path,embedding FROM passages WHERE id=1",
            )
            .bind(id)
            .execute(&mut db)
            .await
            .unwrap();
        }
        let mut examples = HashMap::from([(1, 1.0), (4, 0.8)]);
        blend(&mut db, r#"["allowed"]"#, None, &mut examples)
            .await
            .unwrap();
        assert!(examples.contains_key(&5));
        assert!(!examples.contains_key(&2));
        assert!(!examples.contains_key(&3));
    }
}
