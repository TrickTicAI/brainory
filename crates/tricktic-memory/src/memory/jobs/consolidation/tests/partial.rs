//! EX-183: one fact of the Writer's answer that fails a check is dropped and
//! counted; the session's other facts are still judged and saved. Before, the
//! whole answer was refused and the capture job failed permanently.
use super::*;

/// Within the provider schema (20,000 characters) but over the worker's
/// 8,192-byte content bound.
fn oversized(title: &str) -> Value {
    fact_with(title, &"synthetic oversized content ".repeat(400))
}

async fn run(f: &Fixture) -> (Uuid, i32, i32) {
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await, ("succeeded".to_string(), None));
    let (kept, dropped): (i32, i32) =
        sqlx::query_as("SELECT fact_count,dropped FROM memory_consolidation_runs WHERE job_id=$1")
            .bind(job)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    (job, kept, dropped)
}

#[tokio::test]
async fn one_failing_fact_no_longer_discards_the_sessions_other_facts() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    *f.fake.facts.lock().unwrap() = json!({"facts":[
        oversized("Oversized synthetic note"),
        fact_with("Synthetic deploy port lesson", "Deploy the synthetic service on port 8443, not 8080."),
        oversized("Second oversized synthetic note"),
    ]});
    *f.fake.quality.lock().unwrap() = json!({"score":0.95,"reason":"Specific synthetic lesson."});
    let (_, kept, dropped) = run(&f).await;
    assert_eq!((kept, dropped), (1, 2));
    assert_eq!(f.count("memory_write_candidates").await, 1);
    let kept_lesson: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_write_candidates WHERE payload::text LIKE '%Synthetic deploy port lesson%'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(kept_lesson, 1);
}

#[tokio::test]
async fn an_answer_whose_every_fact_fails_ends_as_an_empty_distillation() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    *f.fake.facts.lock().unwrap() =
        json!({"facts":[oversized("One"), oversized("Two"), oversized("Three")]});
    let (_, kept, dropped) = run(&f).await;
    assert_eq!((kept, dropped), (0, 3));
    assert_eq!(f.count("memory_write_candidates").await, 0);
}
