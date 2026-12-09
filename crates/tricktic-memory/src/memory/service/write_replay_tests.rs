//! EX-160: a host save whose write-time promotion is slow (the 2026-11-13
//! case: committed just after the client's limit) is replayed, not duplicated,
//! when the client sends the same request again with the same key, both while
//! the original is still running and after it committed. Every host write
//! reports content-free stage timings.
use super::compat_tests::account;
use super::*;
use crate::memory::candidates::timing::{self, Stage, TEST_STAGE};
use crate::memory::candidates::{HostAttestation, HostPromotion};
use crate::memory::runtime_authority::RuntimeAuthority;
use std::sync::Arc;
use tokio::sync::Notify;

async fn agent_grant(pool: &sqlx::PgPool, binding: Uuid) -> Uuid {
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'agent',$4,$5,ARRAY['recall','remember','correct','forget'],ARRAY['normal','internal'],false,now()+interval '1 hour')")
        .bind(grant).bind(binding).bind(Uuid::new_v4()).bind(crate::auth::hash_secret(&Uuid::new_v4().to_string())).bind(Uuid::new_v4())
        .execute(pool).await.unwrap();
    grant
}

#[tokio::test]
async fn a_slow_write_time_save_is_replayed_once_committed_never_duplicated() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let mine = account(&pool).await;
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let grant = agent_grant(&pool, mine.project).await;
    let (scope, fence) = serving.grant_principal(grant).await.unwrap();
    let attested = HostAttestation {
        credential_id: Uuid::new_v4(),
        agent: "claude".into(),
    };
    let key = format!("host-slow-{}", Uuid::new_v4().simple());
    let args = json!({"content":"Slow save fact: the gauge bench is in room four.","title":"Slow save fact"});
    let write = {
        let (store, scope, fence, attested, key, args) = (
            serving.store.clone(),
            scope.clone(),
            fence.clone(),
            attested.clone(),
            key.clone(),
            args.clone(),
        );
        move || {
            let (store, scope, fence, attested, key, args) = (
                store.clone(),
                scope.clone(),
                fence.clone(),
                attested.clone(),
                key.clone(),
                args.clone(),
            );
            async move {
                timing::capture(async {
                    store
                        .host_write(
                            &scope,
                            &fence,
                            &key,
                            "remember",
                            &args,
                            HostPromotion::WriteTime,
                            &attested,
                        )
                        .await
                })
                .await
            }
        }
    };
    // The original request stops inside its write-time promotion, holding the
    // binding's write lock, until the test releases it.
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let hook: timing::StageHook = {
        let (entered, release) = (entered.clone(), release.clone());
        Arc::new(move |stage| {
            let (entered, release) = (entered.clone(), release.clone());
            Box::pin(async move {
                if stage == Stage::Promotion {
                    entered.notify_one();
                    release.notified().await;
                }
            })
        })
    };
    let original = tokio::spawn(TEST_STAGE.scope(hook, (write.clone())()));
    entered.notified().await;
    // The client gave up and sent the same request again while the original
    // is still promoting. Its retry must wait, not race to a second save.
    let retry = tokio::spawn((write.clone())());
    // Condition wait (no fixed sleep): some session is blocked on a lock.
    for _ in 0..2000 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type='Lock' AND state='active'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        if waiting > 0 || retry.is_finished() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(
        !retry.is_finished(),
        "the retry did not wait for the original"
    );
    release.notify_one();
    let (first, first_timing) = original.await.unwrap();
    let (second, second_timing) = retry.await.unwrap();
    let first = first.unwrap();
    let second = second.unwrap();
    assert_eq!(first["remember"]["status"], "accepted", "{first}");
    assert_eq!(
        first["remember"]["memory_item_id"], second["remember"]["memory_item_id"],
        "{second}"
    );
    assert_eq!(
        first["remember"]["candidate_id"],
        second["remember"]["candidate_id"]
    );
    // A third request after the commit (a later client retry) replays too.
    let (third, third_timing) = (write.clone())().await;
    assert_eq!(
        third.unwrap()["remember"]["memory_item_id"],
        first["remember"]["memory_item_id"]
    );
    let saved: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_write_candidates WHERE binding_id=$1 AND payload->'proposal'->'record'->>'content'=$2",
    )
    .bind(mine.project)
    .bind(args["content"].as_str().unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(saved, 1, "one save, never a duplicate");
    // Content-free stage timings attribute the slow stage.
    assert_eq!(first_timing["format_version"], "memory.write-timing/v1");
    assert_eq!(first_timing["replayed"], false);
    for stage in [
        "admission",
        "replay",
        "insert",
        "promotion",
        "receipt",
        "commit",
    ] {
        assert!(
            first_timing["stages_ms"][stage].is_number(),
            "{stage}: {first_timing}"
        );
    }
    assert_eq!(second_timing["replayed"], true, "{second_timing}");
    assert!(second_timing["stages_ms"]["promotion"].is_null());
    assert_eq!(third_timing["replayed"], true);
    let text = first_timing.to_string();
    assert!(!text.contains("gauge") && !text.contains(&key) && !text.contains("mem_"));
}

#[tokio::test]
async fn judge_saves_time_their_queueing_and_skip_promotion() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let mine = account(&pool).await;
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let grant = agent_grant(&pool, mine.global).await;
    let (scope, fence) = serving.grant_principal(grant).await.unwrap();
    let attested = HostAttestation {
        credential_id: Uuid::new_v4(),
        agent: "codex".into(),
    };
    let (reply, report) = timing::capture(serving.store.host_write(
        &scope,
        &fence,
        &format!("host-judge-{}", Uuid::new_v4().simple()),
        "remember",
        &json!({"content":"Judge timing fact: reviews prefer small diffs.","title":"Judge timing"}),
        HostPromotion::Judge,
        &attested,
    ))
    .await;
    assert_eq!(reply.unwrap()["remember"]["status"], "candidate");
    assert!(report["stages_ms"]["judge_queue"].is_number(), "{report}");
    assert!(report["stages_ms"]["promotion"].is_null(), "{report}");
    assert_eq!(
        timing::server_timing(&report)
            .rsplit(", ")
            .next()
            .map(|t| t.starts_with("total;dur=")),
        Some(true)
    );
}
