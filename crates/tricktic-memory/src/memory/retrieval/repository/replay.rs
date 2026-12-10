//! Evaluate the same two task shortlists against observed later opens. The
//! operator supplies private rows over stdin; only aggregate counts come back.
use super::*;
use memory_protocol::Uuid;
use sqlx::PgConnection;
use std::collections::HashSet;

#[derive(Deserialize)]
pub struct FileUseCase {
    repo: String,
    account: Uuid,
    binding: Uuid,
    actor: Uuid,
    session: Uuid,
    repository: Uuid,
    workspace: Option<Uuid>,
    observation: Option<Uuid>,
    before: i64,
    query: String,
    opened: HashSet<String>,
}

pub async fn replay_file_use(
    pg: &mut PgConnection,
    directory: &std::path::Path,
    cases: Vec<FileUseCase>,
) -> anyhow::Result<Value> {
    let mut pg = pg.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *pg)
        .await?;
    let mut dbs = HashMap::new();
    let mut arms = [(0, 0); 2];
    let mut with_history = 0;
    let mut changed_files = 0;
    for case in &cases {
        let db = match dbs.entry(case.account) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let options = SqliteConnectOptions::new()
                    .filename(directory.join(format!("{}.sqlite", case.account)))
                    .read_only(true)
                    .pragma("query_only", "ON")
                    .pragma("trusted_schema", "OFF");
                let mut db = SqliteConnection::connect_with(&options).await?;
                sqlx::query("BEGIN").execute(&mut db).await?;
                let account: String =
                    sqlx::query_scalar("SELECT account FROM library WHERE version=1")
                        .fetch_one(&mut db)
                        .await?;
                anyhow::ensure!(account == case.account.to_string(), "library mismatch");
                entry.insert(db)
            }
        };
        let query = Recall {
            query: super::super::focus::task_text(&case.query).to_owned(),
            automatic: true,
            ..Default::default()
        };
        let prior = history::PriorTask {
            binding: case.binding,
            actor: case.actor,
            session: Some(case.session),
            repository: Some(case.repository),
            workspace: case.workspace,
            observation: case.observation,
            before: OffsetDateTime::from_unix_timestamp_nanos(i128::from(case.before) * 1000)?,
        };
        let votes = prior.votes(&mut pg, &case.repo, &query.query).await?;
        with_history += usize::from(!votes.is_empty());
        let mut baseline_files = None;
        for (arm, votes) in arms.iter_mut().zip([&history::Votes::new(), &votes]) {
            let hits = search(
                db,
                &case.repo,
                false,
                &query,
                None,
                std::slice::from_ref(&case.repo),
                votes,
            )
            .await?;
            let mut shown = HashSet::new();
            for hit in task::displayed(hits) {
                let path = hit["path"].as_str().expect("ranked path");
                shown.insert(path.to_owned());
                arm.0 += 1;
                arm.1 += usize::from(case.opened.contains(path));
            }
            if let Some(first) = baseline_files.replace(shown.clone()) {
                changed_files += usize::from(first != shown);
            }
        }
    }
    pg.rollback().await?;
    let stats = |(shown, opened)| json!({"shown":shown,"later_opened":opened});
    Ok(
        json!({"sessions":cases.len(),"with_history":with_history,"changed_file_sets":changed_files,"before":stats(arms[0]),"after":stats(arms[1])}),
    )
}
