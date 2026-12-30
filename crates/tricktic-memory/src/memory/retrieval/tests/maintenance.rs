//! EX-311: the daily check decides as before, reads without holding the project
//! and decides again under the lock.
use super::*;
use crate::db::scratch::ScratchDatabase;
use crate::memory::feedback::Feedback;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use time::{Duration, OffsetDateTime};

async fn learning(mut f: Fixture) -> Fixture {
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    f
}
/// A memory an agent saved: nothing protects it from the archive.
fn plain(f: &Fixture, name: &str, days: i64) -> Record {
    let mut r = f.record.clone();
    let at = OffsetDateTime::now_utc() - Duration::days(days);
    r.id = format!("mem_{name}_{}", f.scope.binding_id.simple());
    r.lineage_id = Uuid::new_v4();
    r.aliases.clear();
    r.entity_id = None;
    r.attribute_key = None;
    r.read_only = false;
    r.pinned = false;
    r.trust_tier = "derived_trusted".into();
    r.source_authority = "agent".into();
    r.created_by_actor_type = "agent".into();
    r.confidence = "likely".into();
    r.recorded_from = crate::memory::store::items::formatted(at.replace_nanosecond(0).unwrap());
    r.created_at = r.recorded_from.clone();
    r
}
/// The project a recall and this check would wait for is free this very moment.
async fn free(f: &Fixture) -> bool {
    sqlx::query("SELECT 1 FROM memory_item_store_state WHERE binding_id=$1 FOR UPDATE NOWAIT")
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .is_ok()
}

#[derive(Clone, Copy, PartialEq)]
enum Use {
    Asked,
    Invalidated,
    Withheld,
    NotLearned,
    Test,
    Excluded,
    Internal,
    Erased,
    /// Automatic lookups: confirmed with this memory, without it, not at all,
    /// diagnostic, and by a grant that has changed since.
    Shown,
    LeftOut,
    Unconfirmed,
    Diagnostic,
    Unsafe,
    OtherVersion,
}
async fn delivered(f: &Fixture, item: &str, age: Duration, kind: Use) -> Uuid {
    let id = Uuid::new_v4();
    let at = OffsetDateTime::now_utc() - age;
    let (b, a, t) = (f.scope.binding_id, f.scope.actor_id, f.scope.tenant_id);
    if matches!(kind, Use::Excluded | Use::Internal | Use::Erased) {
        sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage,excluded,internal,erased) VALUES($1,$2,$3,$1,$1,$1,$1,'{}','claude',$1,$1,$4,$5,$6)")
            .bind(id).bind(b).bind(a).bind(kind==Use::Excluded).bind(kind==Use::Internal).bind(kind==Use::Erased).execute(&f.pool).await.unwrap();
    }
    let hook = matches!(
        kind,
        Use::Shown | Use::LeftOut | Use::Unconfirmed | Use::Diagnostic | Use::Unsafe
    );
    if hook {
        sqlx::query("INSERT INTO memory_recall_events(id,ticket_hash,account_id,binding_id,actor_id,client_event_id,automatic,diagnostic,expected_legs) VALUES($1,'x',$2,$3,$4,$1,true,$5,1)")
            .bind(id).bind(t).bind(b).bind(a).bind(kind==Use::Diagnostic).execute(&f.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_recall_event_legs(event_id,binding_id,actor_id,session_id,grant_revision,binding_revision,fence) VALUES($1,$2,$3,$1,$4,1,$5)")
            .bind(id).bind(b).bind(a).bind(if kind==Use::Unsafe {2_i64} else {1})
            .bind(json!({"policy_epochs":f.fence.policy_epochs,"permission_revision":f.fence.permission_revision,"deletion_watermark":f.fence.deletion_watermark}))
            .execute(&f.pool).await.unwrap();
    }
    let version = if kind == Use::OtherVersion { 7 } else { 1 };
    let positions = match kind {
        Use::LeftOut => Some(vec![1]),
        Use::Shown | Use::Diagnostic | Use::Unsafe => Some(vec![1, 2]),
        _ => None,
    };
    sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,invalidated,withheld,learning_allowed,created_at,hook,session_id,composition_id,emitted_positions,confirmed_at) VALUES($1,$2,$3,$4,1,$5,$6,$7,$8,$9,$10,$1,$11,$12,$13)")
        .bind(id).bind(b).bind(a).bind(if kind==Use::Test {"recall_test"} else {"recall"})
        .bind(json!([{"id":"mem_other","revision":1},{"id":item,"revision":version}]))
        .bind(kind==Use::Invalidated).bind(kind==Use::Withheld).bind(kind!=Use::NotLearned).bind(at).bind(hook)
        .bind(hook.then_some(id)).bind(&positions).bind(positions.is_some().then_some(at)).execute(&f.pool).await.unwrap();
    id
}
async fn vote(f: &Fixture, item: &str, receipt: Uuid, source: &str, signal: &str) {
    sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id) VALUES(gen_random_uuid(),$1,$2,$3,$4,1,$5,$6,$7,$8)")
        .bind(f.scope.binding_id).bind(f.scope.tenant_id).bind(receipt).bind(item).bind(source).bind(signal)
        .bind(if signal=="positive" {1.0} else {-1.0}).bind(f.scope.actor_id).execute(&f.pool).await.unwrap();
}
/// `n` deliveries an independent judge called unhelpful.
async fn misses(f: &Fixture, item: &str, age: Duration, n: i64) -> Vec<Uuid> {
    let mut receipts = vec![];
    for i in 0..n {
        let at = age + Duration::hours(i);
        let receipt = delivered(f, item, at, Use::Asked).await;
        vote(f, item, receipt, "judged.v1", "negative").await;
        receipts.push(receipt);
    }
    receipts
}

/// Everything a check wrote, with names instead of random IDs.
async fn outcome(f: &Fixture) -> BTreeMap<String, Value> {
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT replace(v.id,'_'||$2,''),jsonb_build_object('status',v.status,'latest',v.is_latest,
          'successor',(SELECT jsonb_build_object('status',n.status,'archive',n.payload->'metadata'->'evidence_archive','revision',n.revision,
             'changed_fields',(SELECT count(*) FROM jsonb_each(n.payload) x WHERE x.value IS DISTINCT FROM v.payload->x.key))
            FROM memory_item_versions n WHERE n.id=v.successor_id),
          'written',(SELECT jsonb_object_agg(e.action,e.evidence) FROM memory_maintenance_evidence e WHERE e.binding_id=v.binding_id AND e.item_id=v.id AND e.item_revision=v.revision),
          'demotions',(SELECT jsonb_agg(jsonb_build_array(d.score,d.signal,d.item_revision,
             (SELECT count(*) FROM memory_retrieval_receipts later WHERE later.binding_id=v.binding_id AND later.created_at>r.created_at)) ORDER BY r.created_at)
            FROM memory_feedback d JOIN memory_retrieval_receipts r ON r.id=d.receipt_id WHERE d.item_id=v.id AND d.source='unused_demotion.v1'))
         FROM memory_item_versions v WHERE v.binding_id=$1 AND v.revision=1",
    )
    .bind(f.scope.binding_id)
    .bind(f.scope.binding_id.simple().to_string())
    .fetch_all(&f.pool)
    .await
    .unwrap();
    rows.into_iter().collect()
}
async fn snapshot(f: &Fixture) -> i64 {
    sqlx::query_scalar("SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

/// The next queue by name.
async fn queue(f: &Fixture) -> Vec<String> {
    let suffix = format!("_{}", f.scope.binding_id.simple());
    let queue = Feedback::new(f.store.clone())
        .maintenance_queue(&f.scope, &f.fence)
        .await
        .unwrap();
    queue
        .iter()
        .map(|(id, _)| id.replace(&suffix, ""))
        .collect()
}
/// Earlier checks, a minute apart, in an order that is not that of the IDs.
async fn checked_before(f: &Fixture) {
    sqlx::query("INSERT INTO memory_maintenance_evidence(id,binding_id,item_id,item_revision,action,evidence,created_at)
         SELECT gen_random_uuid(),$1,id,revision,'checked','{}',now()-interval '1 day'-row_number() OVER (ORDER BY md5(replace(id,$2,'')))*interval '1 minute'
         FROM memory_item_versions WHERE binding_id=$1 AND is_latest")
        .bind(f.scope.binding_id).bind(f.scope.binding_id.simple().to_string()).execute(&f.pool).await.unwrap();
}
/// Both checks kept the order of the queue they started from.
async fn same_order(old: &Fixture, new: &Fixture, start: &[String]) {
    let left = queue(new).await;
    let kept: Vec<_> = start.iter().filter(|n| left.contains(n)).cloned().collect();
    assert_eq!(queue(old).await, kept);
    assert_eq!(left, kept);
    let times: BTreeSet<_> = marks(new).await.into_values().collect();
    assert_eq!(
        times.len(),
        start.len(),
        "each memory has a time of its own"
    );
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Expect {
    Nothing,
    Stale,
    Archive,
    Demotion,
}
use Expect::*;

/// One memory per rule, each with what must happen to it.
async fn rules(f: &Fixture) -> Vec<(&'static str, Expect)> {
    let (day, hour) = (Duration::days, Duration::hours);
    let mut items = vec![];
    let mut cases = vec![];
    let mut add = |name: &'static str, days: i64, expect, change: &dyn Fn(&mut Record)| {
        let mut r = plain(f, name, days);
        change(&mut r);
        cases.push((name, expect));
        items.push(version(r.clone()));
        r.id
    };
    let same = |_: &mut Record| {};
    // Five judged misses, idle for a month, unless `use` in between counts.
    let mut missed = vec![(add("idle", 60, Archive, &same), None)];
    for (name, expect, kind) in [
        ("asked", Stale, Use::Asked),
        ("shown", Stale, Use::Shown),
        ("other_version", Stale, Use::OtherVersion),
        ("invalidated", Archive, Use::Invalidated),
        ("withheld", Archive, Use::Withheld),
        ("not_learned", Archive, Use::NotLearned),
        ("recall_test", Archive, Use::Test),
        ("excluded", Archive, Use::Excluded),
        ("internal", Archive, Use::Internal),
        ("erased", Archive, Use::Erased),
        ("left_out", Archive, Use::LeftOut),
        ("unconfirmed", Archive, Use::Unconfirmed),
        ("diagnostic", Archive, Use::Diagnostic),
        ("unsafe", Archive, Use::Unsafe),
    ] {
        missed.push((add(name, 60, expect, &same), Some(kind)));
    }
    for (name, change) in [
        (
            "pinned",
            &(|r: &mut Record| r.pinned = true) as &dyn Fn(&mut Record),
        ),
        ("read_only", &|r| r.read_only = true),
        ("owner", &|r| r.trust_tier = "owner".into()),
        ("procedural", &|r| r.kind = "procedural".into()),
        ("used_field", &|r| {
            let at = OffsetDateTime::now_utc() - Duration::days(9);
            r.extensions.insert(
                "last_used_at".into(),
                json!(crate::memory::store::items::formatted(at)),
            );
        }),
    ] {
        missed.push((add(name, 60, Stale, change), None));
    }
    let four = add("four_misses", 60, Stale, &same);
    let helped = add("helped_once", 60, Stale, &same);
    let days_29 = add("days_29", 29, Nothing, &same);
    let days_31 = add("days_31", 31, Stale, &same);
    let quiet = add("quiet", 3, Nothing, &same);
    let settled = add("settled", 9, Demotion, &same);
    let settling = add("settling", 9, Nothing, &same);
    let twice = add("twice", 9, Nothing, &same);
    let old_version = add("old_version", 9, Nothing, &same);
    let mixed = add("mixed", 9, Nothing, &same);
    let not_counted = add("not_counted", 9, Nothing, &same);
    import(f, items).await.unwrap();
    for (id, kind) in &missed {
        misses(f, id, day(31), 5).await;
        if let Some(kind) = kind {
            delivered(f, id, day(29), *kind).await;
        }
    }
    misses(f, &four, day(31), 4).await;
    let receipts = misses(f, &helped, day(31), 6).await;
    vote(f, &helped, receipts[0], "explicit.v1", "positive").await;
    for id in [&days_29, &days_31] {
        delivered(f, id, day(2), Use::Asked).await;
    }
    delivered(f, &quiet, hour(1), Use::Shown).await;
    // Three deliveries older than 12 hours and one miss.
    misses(f, &settled, hour(13), 1).await;
    delivered(f, &settled, hour(14), Use::Shown).await;
    delivered(f, &settled, hour(15), Use::OtherVersion).await;
    delivered(f, &settled, hour(1), Use::Asked).await;
    misses(f, &settling, hour(13), 1).await;
    delivered(f, &settling, hour(14), Use::Asked).await;
    delivered(f, &settling, hour(11), Use::Asked).await;
    misses(f, &twice, hour(13), 2).await;
    // The only delivery of this version is too recent.
    misses(f, &old_version, hour(2), 1).await;
    for h in 20..24 {
        delivered(f, &old_version, hour(h), Use::OtherVersion).await;
    }
    let receipts = misses(f, &mixed, hour(13), 4).await;
    vote(f, &mixed, receipts[2], "feedback.v1", "positive").await;
    let other = delivered(f, &mixed, hour(19), Use::Asked).await;
    vote(f, &mixed, other, "feedback.v1", "positive").await;
    misses(f, &not_counted, hour(13), 2).await;
    for kind in [Use::Excluded, Use::Withheld, Use::Invalidated, Use::LeftOut] {
        delivered(f, &not_counted, hour(16), kind).await;
    }
    cases
}
fn seen(value: &Value) -> Expect {
    if value["status"] != "active" || value["latest"] == false {
        assert_eq!(value["successor"]["status"], "archived");
        assert!(value["written"].get("archive_judged_misses").is_some());
        Archive
    } else if value["written"].get("stale").is_some() {
        Stale
    } else if !value["demotions"].is_null() {
        Demotion
    } else {
        Nothing
    }
}

#[tokio::test]
async fn every_rule_decides_as_before() {
    let (old, new) = (
        learning(empty_fixture().await).await,
        learning(empty_fixture().await).await,
    );
    rules(&old).await;
    let cases = rules(&new).await;
    for f in [&old, &new] {
        checked_before(f).await;
    }
    let queued = queue(&new).await;
    assert_eq!(queued, queue(&old).await);
    assert!(!queued.is_sorted());
    let start = (snapshot(&old).await, snapshot(&new).await);
    assert_eq!(start.0, start.1);
    let reported = (
        Feedback::new(old.store.clone())
            .maintain_before(&old.scope, &old.fence)
            .await
            .unwrap(),
        Feedback::new(new.store.clone())
            .maintain(&new.scope, &new.fence)
            .await
            .unwrap(),
    );
    assert_eq!(reported.0, reported.1);
    let (before, after) = (outcome(&old).await, outcome(&new).await);
    for (name, expect) in cases {
        let key = format!("mem_{name}");
        assert_eq!(seen(&after[&key]), expect, "{name}");
        assert_eq!(after[&key], before[&key], "{name}");
        assert!(after[&key]["written"].get("checked").is_some(), "{name}");
    }
    assert_eq!(before, after);
    assert_eq!(snapshot(&old).await, snapshot(&new).await);
    same_order(&old, &new, &queued).await;
    // A second run on the same day changes nothing.
    let again = Feedback::new(new.store.clone())
        .maintain(&new.scope, &new.fence)
        .await
        .unwrap();
    assert_eq!(again, json!({"stale_observations":0,"archived":0}));
    assert_eq!(outcome(&new).await, after);
}

async fn history(f: &Fixture, items: usize, receipts: usize) {
    for page in (0..items).collect::<Vec<_>>().chunks(100) {
        let page = page
            .iter()
            .map(|n| {
                let mut r = plain(f, &format!("{n:04}"), if n % 6 == 0 { 9 } else { 90 });
                r.pinned = n % 11 == 0;
                version(r)
            })
            .collect();
        import(f, page).await.unwrap();
    }
    let mut tx = f.pool.begin().await.unwrap();
    for (name, value) in [
        ("binding", f.scope.binding_id.to_string()),
        ("tenant", f.scope.tenant_id.to_string()),
        ("actor", f.scope.actor_id.to_string()),
        ("receipts", receipts.to_string()),
    ] {
        sqlx::query("SELECT set_config('mem311.'||$1,$2,true)")
            .bind(name)
            .bind(value)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    sqlx::raw_sql(include_str!("fixtures/maintenance-history.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_generated_history_decides_as_before() {
    let (old, new) = (
        learning(empty_fixture().await).await,
        learning(empty_fixture().await).await,
    );
    for f in [&old, &new] {
        history(f, 60, 1500).await;
        checked_before(f).await;
    }
    let queued = queue(&new).await;
    Feedback::new(old.store.clone())
        .maintain_before(&old.scope, &old.fence)
        .await
        .unwrap();
    // Pages of 200, so that no memory has all its deliveries on one page.
    let feedback = Feedback::new(new.store.clone());
    let items = feedback
        .maintenance_queue(&new.scope, &new.fence)
        .await
        .unwrap();
    feedback
        .check_items(&new.scope, &new.fence, &items, 200)
        .await
        .unwrap();
    let (before, after) = (outcome(&old).await, outcome(&new).await);
    assert_eq!(after.len(), 60);
    same_order(&old, &new, &queued).await;
    for (name, value) in &after {
        assert_eq!(value, &before[name], "{name}");
    }
    let count = |of| after.values().filter(|v| seen(v) == of).count();
    let demoted = after.values().filter(|v| !v["demotions"].is_null()).count();
    assert!(count(Stale) > 10 && count(Nothing) > 3 && demoted > 5);
}

/// Stops the check inside a read of `table` and runs `during` there.
async fn while_reading<T>(
    f: &Fixture,
    table: &str,
    check: impl std::future::Future<Output = T> + Send + 'static,
    during: impl AsyncFnOnce(),
) -> T
where
    T: Send + 'static,
{
    let mut hold = f.pool.begin().await.unwrap();
    sqlx::query(&format!("LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"))
        .execute(&mut *hold)
        .await
        .unwrap();
    let check = tokio::spawn(check);
    loop {
        let waits: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_locks WHERE relation=$1::text::regclass AND NOT granted AND database=(SELECT oid FROM pg_database WHERE datname=current_database()))")
            .bind(table).fetch_one(&mut *hold).await.unwrap();
        if waits {
            break;
        }
        assert!(!check.is_finished(), "the check never read {table}");
        tokio::task::yield_now().await;
    }
    during().await;
    hold.rollback().await.unwrap();
    check.await.unwrap()
}
/// Backends of this scratch database that wait for a lock, and since when.
async fn waiting(f: &Fixture) -> Vec<(i32, OffsetDateTime)> {
    sqlx::query_as("SELECT l.pid,l.waitstart FROM pg_locks l JOIN pg_stat_activity a ON a.pid=l.pid WHERE a.datname=current_database() AND NOT l.granted AND l.waitstart IS NOT NULL")
        .fetch_all(&f.pool).await.unwrap()
}
/// Waits until the check waits for a lock it has not waited for before.
async fn next_wait(f: &Fixture, seen: &mut BTreeSet<(i32, OffsetDateTime)>) -> i32 {
    loop {
        for wait in waiting(f).await {
            if seen.insert(wait) {
                return wait.0;
            }
        }
        tokio::task::yield_now().await;
    }
}
/// What a lock or statement timeout does to the check, without the time.
async fn cut_off(f: &Fixture, pid: i32) {
    sqlx::query("SELECT pg_cancel_backend($1)")
        .bind(pid)
        .execute(&f.pool)
        .await
        .unwrap();
}
type Checking<T> = tokio::task::JoinHandle<T>;
/// Starts the check of some memories and stops it in the scan of the deliveries.
/// Its earlier reads look at that table too, so the lock on it is requested
/// while the last of them is still open: the scan is the first to wait for it.
async fn stopped_in_the_scan<T: Send + 'static>(
    f: &Fixture,
    check: impl std::future::Future<Output = T> + Send + 'static,
) -> (Checking<T>, sqlx::Transaction<'static, sqlx::Postgres>) {
    let mut votes = f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE memory_maintenance_evidence IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *votes)
        .await
        .unwrap();
    let mut seen = BTreeSet::new();
    let check = tokio::spawn(check);
    next_wait(f, &mut seen).await;
    let mut scan = f.pool.begin().await.unwrap();
    let locked = tokio::spawn(async move {
        sqlx::query("LOCK TABLE memory_retrieval_receipts IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *scan)
            .await
            .unwrap();
        scan
    });
    next_wait(f, &mut seen).await;
    votes.rollback().await.unwrap();
    let scan = locked.await.unwrap();
    next_wait(f, &mut seen).await;
    (check, scan)
}
/// Starts a check beside a task start in progress. All reads are over when it
/// waits for the exclusive access of its first write, and nothing else waits.
async fn stopped_before_the_first_write<T: Send + 'static>(
    f: &Fixture,
    check: impl std::future::Future<Output = T> + Send + 'static,
) -> (Checking<T>, crate::memory::store::items::Access) {
    let start = f
        .store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    let check = tokio::spawn(check);
    next_wait(f, &mut BTreeSet::new()).await;
    (check, start)
}
fn maintain(
    f: &Fixture,
) -> impl std::future::Future<Output = crate::memory::store::items::Result<Value>> + Send + 'static
{
    let feedback = Feedback::new(f.store.clone());
    let (scope, fence) = (f.scope.clone(), f.fence.clone());
    async move { feedback.maintain(&scope, &fence).await }
}
async fn alone() -> (Fixture, ScratchDatabase) {
    let (pool, scratch) = ScratchDatabase::migrated("maintenance").await;
    (learning(empty_fixture_with_pool(pool).await).await, scratch)
}

#[tokio::test]
async fn task_starts_and_saves_go_on_while_evidence_is_read() {
    let (f, _scratch) = alone().await;
    for (name, table, before) in [
        ("control", "memory_feedback", true),
        ("votes", "memory_feedback", false),
    ] {
        let r = plain(&f, name, 60);
        import(&f, vec![version(r.clone())]).await.unwrap();
        misses(&f, &r.id, Duration::days(31), 5).await;
        let feedback = Feedback::new(f.store.clone());
        let (scope, fence) = (f.scope.clone(), f.fence.clone());
        let check = async move {
            if before {
                feedback.maintain_before(&scope, &fence).await
            } else {
                feedback.maintain(&scope, &fence).await
            }
        };
        let mut open = None;
        let result = while_reading(&f, table, check, async || {
            open = Some(free(&f).await);
            if !before {
                start_and_save(&f).await;
            }
        })
        .await;
        // The old check is the control: it held the project here.
        assert_eq!(open, Some(!before), "{name}");
        assert_eq!(result.unwrap()["archived"], 1, "{name}");
    }
    // The other read: the scan of the deliveries.
    let r = plain(&f, "scan", 60);
    import(&f, vec![version(r.clone())]).await.unwrap();
    misses(&f, &r.id, Duration::days(31), 5).await;
    let feedback = Feedback::new(f.store.clone());
    let (scope, fence) = (f.scope.clone(), f.fence.clone());
    let (check, scan) = stopped_in_the_scan(&f, async move {
        feedback.check_item(&scope, &fence, &r.id, 1).await
    })
    .await;
    assert!(free(&f).await);
    start_and_save(&f).await;
    scan.rollback().await.unwrap();
    assert_eq!(check.await.unwrap().unwrap(), (1, 1));
}
/// What a task start asks for, and what a save asks for.
async fn start_and_save(f: &Fixture) {
    for (permission, exclusive) in [("recall", false), ("memory.manage_content", true)] {
        f.store
            .access(&f.scope, &f.fence, permission, exclusive)
            .await
            .unwrap()
            .commit()
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_mark_needs_no_exclusive_access() {
    let f = learning(empty_fixture().await).await;
    let items: Vec<_> = (0..3).map(|n| plain(&f, &n.to_string(), 5)).collect();
    import(&f, items.iter().cloned().map(version).collect())
        .await
        .unwrap();
    // A task start in progress holds its share until the check is over.
    let start = f
        .store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    let feedback = Feedback::new(f.store.clone());
    feedback.maintain(&f.scope, &f.fence).await.unwrap();
    start.commit().await.unwrap();
    assert_eq!(marks(&f).await.len(), 3);
}
async fn marks(f: &Fixture) -> BTreeMap<String, OffsetDateTime> {
    let rows: Vec<(String, OffsetDateTime)> = sqlx::query_as("SELECT replace(item_id,'_'||$2,''),created_at FROM memory_maintenance_evidence WHERE binding_id=$1 AND action='checked'")
        .bind(f.scope.binding_id).bind(f.scope.binding_id.simple().to_string()).fetch_all(&f.pool).await.unwrap();
    rows.into_iter().collect()
}

#[tokio::test]
async fn only_the_busy_memory_of_a_batch_is_left_out() {
    let f = learning(empty_fixture().await).await;
    let items: Vec<_> = (0..7).map(|n| plain(&f, &n.to_string(), 5)).collect();
    import(&f, items.iter().cloned().map(version).collect())
        .await
        .unwrap();
    Feedback::new(f.store.clone())
        .maintain(&f.scope, &f.fence)
        .await
        .unwrap();
    let first = marks(&f).await;
    let mut hold = f.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM memory_maintenance_evidence WHERE item_id=$1 FOR UPDATE")
        .bind(&items[4].id)
        .execute(&mut *hold)
        .await
        .unwrap();
    let worker = sqlx::postgres::PgPoolOptions::new()
        .after_connect(|c, _| {
            Box::pin(async move {
                sqlx::query("SET lock_timeout='100ms'").execute(c).await?;
                Ok(())
            })
        })
        .connect_with(f.pool.connect_options().as_ref().clone())
        .await
        .unwrap();
    let feedback = Feedback::new(ItemStore::new(worker, AuthoritySelection::OwnedFixture));
    feedback.maintain(&f.scope, &f.fence).await.unwrap();
    hold.rollback().await.unwrap();
    let second = marks(&f).await;
    for (name, at) in &first {
        assert_eq!(second[name] > *at, name != "mem_4", "{name}");
    }
    // Checked longest ago, so the next run starts with it.
    let queue = feedback
        .maintenance_queue(&f.scope, &f.fence)
        .await
        .unwrap();
    assert_eq!(queue[0].0, items[4].id);
}

/// EX-309 for the read of the deliveries: a save that holds the project longer
/// than the worker waits costs one try, not the check.
#[tokio::test]
async fn a_busy_project_does_not_end_the_read() {
    let (f, _scratch) = alone().await;
    let r = plain(&f, "idle", 60);
    import(&f, vec![version(r.clone())]).await.unwrap();
    misses(&f, &r.id, Duration::days(31), 5).await;
    let worker = sqlx::postgres::PgPoolOptions::new()
        .after_connect(|c, _| {
            Box::pin(async move {
                sqlx::query("SET lock_timeout='1s'").execute(c).await?;
                Ok(())
            })
        })
        .connect_with(f.pool.connect_options().as_ref().clone())
        .await
        .unwrap();
    let feedback = Feedback::new(ItemStore::new(worker, AuthoritySelection::OwnedFixture));
    let (scope, fence, binding) = (f.scope.clone(), f.fence.clone(), f.scope.binding_id);
    let pool = f.pool.clone();
    let mut busy = None;
    let result = while_reading(
        &f,
        "memory_feedback",
        async move { feedback.maintain(&scope, &fence).await },
        async || {
            let mut save = pool.begin().await.unwrap();
            sqlx::query("SELECT 1 FROM memory_item_store_state WHERE binding_id=$1 FOR UPDATE")
                .bind(binding)
                .execute(&mut *save)
                .await
                .unwrap();
            // Ends once the check has asked for the project a second time.
            busy = Some(tokio::spawn(async move {
                let mut asked = BTreeSet::new();
                while asked.len() < 2 {
                    let waits: Vec<OffsetDateTime> = sqlx::query_scalar("SELECT l.waitstart FROM pg_locks l JOIN pg_stat_activity a ON a.pid=l.pid WHERE a.datname=current_database() AND NOT l.granted AND l.waitstart IS NOT NULL")
                        .fetch_all(&mut *save).await.unwrap();
                    asked.extend(waits);
                    tokio::task::yield_now().await;
                }
                save.rollback().await.unwrap();
            }));
        },
    )
    .await;
    busy.unwrap().await.unwrap();
    assert_eq!(result.unwrap()["archived"], 1);
}

/// Everything that can happen to a delivery between the read and the write. The
/// check must end where the old one does, which reads it all under the lock.
#[tokio::test]
async fn a_write_is_decided_from_the_rows_under_the_lock() {
    let (new, _scratch) = alone().await;
    let old = learning(empty_fixture_with_pool(new.pool.clone()).await).await;
    let (day, hour) = (Duration::days, Duration::hours);
    let mut changes = vec![];
    for f in [&old, &new] {
        let mut ids = BTreeMap::new();
        let mut items = vec![];
        for (name, days) in [
            ("same", 60),
            ("used", 60),
            ("praised", 60),
            ("confirmed", 60),
            ("shown_late", 60),
            ("still", 5),
            ("lost", 5),
            ("fallback", 5),
            ("liked", 5),
            ("newer", 5),
            ("allowed", 5),
        ] {
            let r = plain(f, name, days);
            ids.insert(name, r.id.clone());
            items.push(version(r));
        }
        import(f, items).await.unwrap();
        let mut known = BTreeMap::new();
        for name in ["same", "used", "praised", "confirmed"] {
            known.insert(name, misses(f, &ids[name], day(31), 5).await);
        }
        for (name, n) in [("still", 3), ("lost", 3), ("liked", 3), ("newer", 3)] {
            known.insert(name, misses(f, &ids[name], hour(13), n).await);
        }
        for days in [34, 35, 36] {
            let receipt = delivered(f, &ids["shown_late"], day(days), Use::Asked).await;
            if days == 34 {
                vote(f, &ids["shown_late"], receipt, "explicit.v1", "negative").await;
            }
        }
        let late = [
            delivered(f, &ids["confirmed"], day(20), Use::Unconfirmed).await,
            delivered(f, &ids["shown_late"], day(2), Use::Unconfirmed).await,
        ];
        known.insert("fallback", misses(f, &ids["fallback"], day(3), 4).await);
        // The newest delivery is in a session that is excluded until then.
        misses(f, &ids["allowed"], day(3), 3).await;
        let excluded = delivered(f, &ids["allowed"], day(2), Use::Excluded).await;
        changes.push((ids, known, late, excluded));
    }
    let change = async |f: &Fixture, n: usize| {
        let (ids, known, late, excluded) = &changes[n];
        delivered(f, &ids["used"], hour(0), Use::Shown).await;
        delivered(f, &ids["newer"], hour(12), Use::Asked).await;
        for name in ["praised", "liked"] {
            vote(f, &ids[name], known[name][1], "explicit.v1", "positive").await;
        }
        for (statement, receipts) in [
            ("UPDATE memory_retrieval_receipts SET confirmed_at=now(),emitted_positions=ARRAY[2] WHERE id=ANY($1)", late.to_vec()),
            ("UPDATE memory_retrieval_receipts SET invalidated=true WHERE id=ANY($1)", vec![known["lost"][0], known["fallback"][0]]),
            ("UPDATE memory_capture_sources SET excluded=false WHERE id=ANY($1)", vec![*excluded]),
        ] {
            sqlx::query(statement).bind(receipts).execute(&f.pool).await.unwrap();
        }
    };
    change(&old, 0).await;
    Feedback::new(old.store.clone())
        .maintain_before(&old.scope, &old.fence)
        .await
        .unwrap();
    let (check, start) = stopped_before_the_first_write(&new, maintain(&new)).await;
    change(&new, 1).await;
    start.commit().await.unwrap();
    check.await.unwrap().unwrap();
    let mut different = vec![];
    let (before, after) = (outcome(&old).await, outcome(&new).await);
    for (name, expect) in [
        ("same", Archive),
        ("used", Stale),
        ("praised", Stale),
        ("confirmed", Stale),
        ("shown_late", Stale),
        ("still", Demotion),
        ("lost", Nothing),
        ("fallback", Demotion),
        ("liked", Nothing),
        ("newer", Demotion),
        ("allowed", Demotion),
    ] {
        let key = format!("mem_{name}");
        assert_eq!(seen(&before[&key]), expect, "{name}");
        if after[&key] != before[&key] {
            different.push((name, &before[&key], &after[&key]));
        }
    }
    assert!(different.is_empty(), "{different:#?}");
    let shown_late = &after["mem_shown_late"];
    assert_eq!(shown_late["written"]["stale"]["unused_30d"], false);
    // On the delivery confirmed after the read, not on that of 34 days ago.
    let demoted: Vec<Uuid> = sqlx::query_scalar(
        "SELECT receipt_id FROM memory_feedback WHERE item_id=$1 AND source='unused_demotion.v1'",
    )
    .bind(&changes[1].0["shown_late"])
    .fetch_all(&new.pool)
    .await
    .unwrap();
    assert_eq!(demoted, [changes[1].2[1]]);
}

/// The read stops at the page that answers. If a delivery on it is withdrawn
/// before the write, an older one may take its place, which was never read.
#[tokio::test]
async fn a_memory_the_read_no_longer_decides_is_left_unchecked() {
    let (f, _scratch) = alone().await;
    let (day, hour) = (Duration::days, Duration::hours);
    let items = [
        plain(&f, "demotion", 5),
        plain(&f, "quiet", 5),
        plain(&f, "stale", 60),
    ];
    import(&f, items.iter().cloned().map(version).collect())
        .await
        .unwrap();
    let used = delivered(&f, &items[2].id, hour(1), Use::Asked).await;
    let missed = misses(&f, &items[0].id, day(2), 4).await;
    delivered(&f, &items[2].id, day(20), Use::Asked).await;
    let feedback = Feedback::new(f.store.clone());
    let check = || {
        let (feedback, scope, fence) = (feedback.clone(), f.scope.clone(), f.fence.clone());
        async move {
            let queue = feedback.maintenance_queue(&scope, &fence).await?;
            feedback.check_items(&scope, &fence, &queue, 4).await
        }
    };
    let (first, start) = stopped_before_the_first_write(&f, check()).await;
    let revision = snapshot(&f).await;
    sqlx::query("UPDATE memory_retrieval_receipts SET invalidated=true WHERE id=ANY($1)")
        .bind([used, missed[0]])
        .execute(&f.pool)
        .await
        .unwrap();
    start.commit().await.unwrap();
    assert_eq!(first.await.unwrap().unwrap(), (0, 0));
    assert_eq!(snapshot(&f).await, revision);
    assert_eq!(
        marks(&f).await.into_keys().collect::<Vec<_>>(),
        ["mem_quiet"]
    );
    assert!(outcome(&f).await["mem_demotion"]["demotions"].is_null());
    // The next check begins with them and decides from what it reads now.
    assert_eq!(queue(&f).await, ["mem_demotion", "mem_stale", "mem_quiet"]);
    assert_eq!(check().await.unwrap(), (1, 0));
    let after = outcome(&f).await;
    assert_eq!(seen(&after["mem_demotion"]), Demotion);
    assert_eq!(after["mem_stale"]["written"]["stale"]["unused_30d"], false);
    assert_eq!(marks(&f).await.len(), 3);
}

/// An older memory that needs a write comes before a newer one that needs none:
/// where the check is stopped here, an interruption leaves both for the next.
#[tokio::test]
async fn progress_follows_the_queue_also_when_only_some_need_a_write() {
    let (f, _scratch) = alone().await;
    let items: Vec<_> = [("d", 5), ("c", 60), ("b", 5), ("a", 5)]
        .iter()
        .map(|(name, days)| plain(&f, name, *days))
        .collect();
    import(&f, items.iter().cloned().map(version).collect())
        .await
        .unwrap();
    for (n, r) in items.iter().enumerate() {
        sqlx::query("INSERT INTO memory_maintenance_evidence(id,binding_id,item_id,item_revision,action,evidence,created_at) VALUES(gen_random_uuid(),$1,$2,1,'checked','{}',now()-make_interval(days=>$3))")
            .bind(f.scope.binding_id).bind(&r.id).bind(9 - n as i32).execute(&f.pool).await.unwrap();
    }
    let order = ["mem_d", "mem_c", "mem_b", "mem_a"];
    assert_eq!(queue(&f).await, order);
    let first = marks(&f).await;
    let (check, start) = stopped_before_the_first_write(&f, maintain(&f)).await;
    let stopped = marks(&f).await;
    for name in order {
        assert_eq!(stopped[name] > first[name], name == "mem_d", "{name}");
    }
    start.commit().await.unwrap();
    assert_eq!(check.await.unwrap().unwrap()["stale_observations"], 1);
    assert_eq!(queue(&f).await, order);
}

/// A page that is read again leaves no memory out, so the ten memories a check
/// may pass over are still ten.
#[tokio::test]
async fn a_page_read_again_does_not_count_as_a_busy_memory() {
    let (f, _scratch) = alone().await;
    let items: Vec<_> = (0..12).map(|n| plain(&f, &format!("{n:02}"), 60)).collect();
    import(&f, items.iter().cloned().map(version).collect())
        .await
        .unwrap();
    for r in &items {
        delivered(&f, &r.id, Duration::days(2), Use::Asked).await;
    }
    checked_before(&f).await;
    let feedback = Feedback::new(f.store.clone());
    let queue = feedback
        .maintenance_queue(&f.scope, &f.fence)
        .await
        .unwrap();
    let busy: Vec<_> = queue[..10].iter().map(|(id, _)| id.clone()).collect();
    let (scope, fence) = (f.scope.clone(), f.fence.clone());
    let (check, scan) = stopped_in_the_scan(&f, async move {
        feedback.check_items(&scope, &fence, &queue, 5_000).await
    })
    .await;
    let mut seen: BTreeSet<_> = waiting(&f).await.into_iter().collect();
    cut_off(&f, seen.first().unwrap().0).await;
    next_wait(&f, &mut seen).await;
    let mut hold = f.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM memory_maintenance_evidence WHERE item_id=ANY($1) FOR UPDATE")
        .bind(&busy)
        .execute(&mut *hold)
        .await
        .unwrap();
    scan.rollback().await.unwrap();
    for _ in &busy {
        let pid = next_wait(&f, &mut seen).await;
        cut_off(&f, pid).await;
    }
    let result = check.await.unwrap();
    hold.rollback().await.unwrap();
    assert_eq!(result.unwrap(), (2, 0));
}

/// A new version, an erasure, a pause and a revocation all arrive while the
/// votes are read. None of them may be followed by a mark or a write.
#[tokio::test]
async fn nothing_is_written_after_a_change_during_the_read() {
    for change in ["edit", "erase", "pause", "revoke"] {
        let (f, _scratch) = alone().await;
        let young = plain(&f, "young", 5);
        let old = plain(&f, "old", 60);
        let other = plain(&f, "other", 5);
        import(
            &f,
            [&young, &old, &other]
                .into_iter()
                .cloned()
                .map(version)
                .collect(),
        )
        .await
        .unwrap();
        misses(&f, &old.id, Duration::days(31), 5).await;
        let feedback = Feedback::new(f.store.clone());
        let (scope, fence) = (f.scope.clone(), f.fence.clone());
        let result = while_reading(
            &f,
            "memory_maintenance_evidence",
            async move {
                let queue: Vec<_> = sqlx::query_as::<_, (String, i64)>("SELECT id,revision FROM memory_item_versions WHERE binding_id=$1 AND is_latest ORDER BY id")
                    .bind(scope.binding_id).fetch_all(feedback.store.context().pool()).await.unwrap();
                feedback.check_items(&scope, &fence, &queue, 5_000).await
            },
            async || match change {
                "edit" => {
                    for r in [&young, &old] {
                        let mut replacement = r.clone();
                        replacement.content = "A newer synthetic fact".into();
                        f.store
                            .edit(
                                &f.scope,
                                &f.fence,
                                &r.id,
                                Uuid::new_v4(),
                                &r.id,
                                crate::memory::store::items::Edit {
                                    expected_revision: 1,
                                    replacement,
                                    applicability_confirmation: None,
                                },
                            )
                            .await
                            .unwrap();
                    }
                }
                "erase" => {
                    for r in [&young, &old] {
                        sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) SELECT $1,$2,$3,count(*)+1,$4 FROM memory_item_erasure_fences")
                            .bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(Uuid::new_v4()).bind(r.lineage_id).execute(&f.pool).await.unwrap();
                    }
                }
                "pause" => {
                    sqlx::query("UPDATE memory_item_store_state SET paused=true,policy_epochs=ARRAY[3,1,1] WHERE binding_id=$1")
                        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
                }
                _ => {
                    sqlx::query("UPDATE memory_facade_grants SET revoked_at=now() WHERE id=$1")
                        .bind(f.grant).execute(&f.pool).await.unwrap();
                }
            },
        )
        .await;
        let marked: Vec<_> = marks(&f).await.into_keys().collect();
        if matches!(change, "edit" | "erase") {
            result.unwrap();
            assert_eq!(marked, ["mem_other"], "{change}");
        } else {
            assert!(result.is_err(), "{change}");
            assert!(marked.is_empty(), "{change}");
        }
        let written: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM memory_maintenance_evidence WHERE action<>'checked'",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(written, 0, "{change}");
    }
}

/// Not a check but the measurement in the pull request: about two minutes with
/// `-- --ignored --nocapture`, the old check on five of the memories only.
#[tokio::test]
#[ignore = "a measurement on 70,000 receipts"]
async fn measure_the_check_on_a_long_history() {
    let (f, _scratch) = alone().await;
    history(&f, 640, 70_000).await;
    sqlx::raw_sql("ANALYZE memory_retrieval_receipts,memory_feedback,memory_recall_events,memory_recall_event_legs,memory_capture_sources,memory_item_versions")
        .execute(&f.pool).await.unwrap();
    let feedback = Feedback::new(f.store.clone());
    let queue = feedback
        .maintenance_queue(&f.scope, &f.fence)
        .await
        .unwrap();
    let mut took = vec![];
    for (id, revision) in queue.iter().skip(60).step_by(120) {
        let start = std::time::Instant::now();
        feedback
            .item_before(&f.scope, &f.fence, id, *revision)
            .await
            .unwrap();
        took.push(start.elapsed());
    }
    took.sort();
    println!(
        "before: one memory holds the project for {:?} (median), {:?} (longest); {} memories need about {:?}",
        took[2], took[4], queue.len(), took.iter().sum::<std::time::Duration>() / 5 * queue.len() as u32
    );
    sqlx::raw_sql("DELETE FROM memory_maintenance_evidence; DELETE FROM memory_feedback WHERE source='unused_demotion.v1'")
        .execute(&f.pool).await.unwrap();
    // Alone, so the time of a write is the time it holds the project.
    let idle: Vec<_> = (0..5).map(|n| plain(&f, &format!("idle{n}"), 60)).collect();
    import(&f, idle.iter().cloned().map(version).collect())
        .await
        .unwrap();
    for r in &idle {
        misses(&f, &r.id, Duration::days(31), 5).await;
    }
    // The writes of a whole first check, each timed from its request for the
    // project to its commit, with the deliveries its own read found.
    let start = std::time::Instant::now();
    let every = feedback
        .maintenance_queue(&f.scope, &f.fence)
        .await
        .unwrap();
    let writes = feedback
        .timed_writes(&f.scope, &f.fence, &every)
        .await
        .unwrap();
    println!(
        "after: read and written one after the other in {:?}",
        start.elapsed()
    );
    for archives in [false, true] {
        let mut held: Vec<_> = writes
            .iter()
            .filter(|w| w.archived == archives)
            .map(|w| (w.held, w.holding))
            .collect();
        held.sort();
        let mut holding: Vec<_> = held.iter().map(|h| h.1).collect();
        holding.sort();
        println!(
            "after: {} writes (archives: {archives}) hold the project for {:?} (median), {:?} (longest, {} deliveries looked at); deliveries looked at: {} (median), {} (most)",
            held.len(), held[held.len() / 2].0, held[held.len() - 1].0, held[held.len() - 1].1,
            holding[holding.len() / 2], holding[holding.len() - 1]
        );
    }
    println!(
        "after: {} left for the next check",
        writes.iter().filter(|w| !w.decided).count()
    );
    sqlx::raw_sql("DELETE FROM memory_maintenance_evidence; DELETE FROM memory_feedback WHERE source='unused_demotion.v1'")
        .execute(&f.pool).await.unwrap();
    for run in ["first run", "second run"] {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let probe = tokio::spawn({
            let (store, scope, fence, stop) = (
                f.store.clone(),
                f.scope.clone(),
                f.fence.clone(),
                stop.clone(),
            );
            async move {
                let mut waits = vec![];
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let start = std::time::Instant::now();
                    store
                        .access(&scope, &fence, "recall", false)
                        .await
                        .unwrap()
                        .release()
                        .await
                        .unwrap();
                    waits.push(start.elapsed());
                }
                waits.sort();
                waits
            }
        });
        let start = std::time::Instant::now();
        let result = feedback.maintain(&f.scope, &f.fence).await.unwrap();
        let elapsed = start.elapsed();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let waits = probe.await.unwrap();
        println!(
            "after, {run}: {} memories in {elapsed:?}, {result}; {} task-start admissions beside it: median {:?}, longest {:?}",
            queue.len(), waits.len(), waits[waits.len() / 2], waits[waits.len() - 1]
        );
    }
}
