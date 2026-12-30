use super::*;
use crate::memory::{
    domain::{self, Version},
    quality::criteria::MEMORY_JUDGED_UNHELPFUL_MIN_NEGATIVES,
    store::items::{formatted, VISIBLE},
};
use std::collections::HashMap;
use time::OffsetDateTime;

#[cfg(test)]
pub(in crate::memory) mod before;
mod evidence;
use evidence::{Read, Uses, Votes, Wanted, MONTH, PAGE};

pub(in crate::memory) type Item = (String, i64);
/// Memories read, and marked as checked, together.
const BATCH: usize = 100;
/// Busy moments a check passes over before it ends (EX-309).
const BUSY: usize = 10;

/// What the daily check wants to write for one memory. The same rules decide
/// from the evidence read without a lock and again under the lock.
struct Verdict {
    archive: bool,
    /// `stale`, `archive_judged_misses` or nothing.
    action: Option<&'static str>,
    evidence: Value,
}
fn protected(r: &Record) -> bool {
    r.requires_owner() || r.pinned || r.read_only
}
/// Everything an archive needs apart from 30 unused days.
fn archivable(r: &Record, votes: &Votes) -> bool {
    !protected(r)
        && !matches!(r.kind.as_str(), "pointer" | "procedural")
        && votes.negatives >= MEMORY_JUDGED_UNHELPFUL_MIN_NEGATIVES
        && votes.positives == 0
}
fn age(r: &Record) -> Result<time::Duration> {
    Ok(OffsetDateTime::now_utc() - domain::timestamp(&r.recorded_from)?)
}
fn verdict(r: &Record, votes: &Votes, uses: &Uses) -> Result<Verdict> {
    let age = age(r)?;
    let last_use = r
        .extensions
        .get("last_used_at")
        .and_then(Value::as_str)
        .and_then(|v| domain::timestamp(v).ok());
    let unused = [votes.last_recall, uses.latest, last_use]
        .into_iter()
        .flatten()
        .all(|at| OffsetDateTime::now_utc() - at >= MONTH)
        && age >= MONTH;
    let archive = archivable(r, votes) && unused;
    Ok(Verdict {
        archive,
        action: if archive {
            Some("archive_judged_misses")
        } else {
            (age >= MONTH).then_some("stale")
        },
        evidence: json!({"age_days":age.whole_days(),"judged_negatives":votes.negatives,"score":votes.score,
            "protected":protected(r),"positive_protection":votes.positives,"unused_30d":unused}),
    })
}
/// Passive demotion requires observed independent negative evidence, three
/// ordinary injections, and an idle 12-hour window.
fn demotion(votes: &Votes, uses: &Uses) -> Option<Uuid> {
    uses.current
        .filter(|_| votes.demotable() && uses.settled >= 3)
}

/// A memory with its votes and what an earlier check wrote for this version.
struct Judged {
    record: Record,
    votes: Votes,
    written: Vec<String>,
}
impl Judged {
    fn item(&self) -> Item {
        (self.record.id.clone(), self.record.revision)
    }
    /// Whether votes and age leave something to write.
    fn may_write(&self) -> Result<bool> {
        let lacks = |action: &str| !self.written.iter().any(|w| w == action);
        Ok(self.votes.demotable()
            || age(&self.record)? >= MONTH
                && (lacks("stale")
                    || archivable(&self.record, &self.votes) && lacks("archive_judged_misses")))
    }
}

#[derive(Default)]
struct Outcome {
    stale: u64,
    archived: u64,
    busy: usize,
    /// Left for the next check, because the deliveries changed after the read.
    changed: usize,
}
impl Outcome {
    /// EX-309: a worker waits one second for a save. One busy moment in up to
    /// 1,000 used to end the whole daily check. This memory is now the one
    /// checked longest ago, so the next run starts with it.
    fn left_out(&mut self) -> Result<()> {
        if self.busy == BUSY {
            return Err(Error::Unavailable);
        }
        self.busy += 1;
        Ok(())
    }
}

#[cfg(test)]
pub(in crate::memory) struct TimedWrite {
    pub(in crate::memory) held: std::time::Duration,
    /// Deliveries looked at besides those of the last day.
    pub(in crate::memory) holding: usize,
    pub(in crate::memory) archived: bool,
    pub(in crate::memory) decided: bool,
}

impl Feedback {
    /// Bounded, idempotent maintenance. Never promotes or edits protected truth.
    pub async fn maintain(&self, s: &Scope, f: &Fence) -> Result<Value> {
        let pending = self.maintenance_queue(s, f).await?;
        let done = self.check(s, f, &pending, PAGE).await?;
        if done.busy > 0 {
            tracing::warn!(
                moments = done.busy,
                "daily check met busy moments; an item it left out comes first next time"
            );
        }
        if done.changed > 0 {
            tracing::info!(
                memories = done.changed,
                "daily check left out memories whose deliveries changed; they come first next time"
            );
        }
        Ok(json!({"stale_observations":done.stale,"archived":done.archived}))
    }

    /// Carry only version references across commits. Oldest checks go first so
    /// even an interrupted pass makes progress on the next scheduled run.
    pub(in crate::memory) async fn maintenance_queue(
        &self,
        s: &Scope,
        f: &Fence,
    ) -> Result<Vec<Item>> {
        let mut a = self.shared(s, f).await?;
        let rows = sqlx::query_as(&format!(
            "SELECT id,revision FROM ({VISIBLE} AND v.is_latest AND v.status='active') eligible
             ORDER BY (SELECT max(e.created_at) FROM memory_maintenance_evidence e
                       WHERE e.binding_id=$2 AND e.item_id=eligible.id AND e.action='checked')
             ASC NULLS FIRST,id LIMIT 1000"
        ))
        .bind(s.tenant_id)
        .bind(s.binding_id)
        .bind(&s.sensitivities)
        .fetch_all(&mut *a.tx)
        .await?;
        a.release().await?;
        Ok(rows)
    }

    /// The permission to manage, with the project only shared: lookups go on,
    /// while a pause, a revocation, an erasure and an edit wait for its end.
    /// Hold it for one short statement. It never covers reading the evidence.
    async fn shared(&self, s: &Scope, f: &Fence) -> Result<Access> {
        let a = self
            .store
            .job_access(s, f, "memory.manage_content", true, false)
            .await?;
        a.learning()?;
        Ok(a)
    }
    async fn admitted(&self, s: &Scope, f: &Fence) -> Result<()> {
        self.shared(s, f).await?.release().await
    }

    /// The whole check for one memory.
    #[cfg(test)]
    pub(in crate::memory) async fn check_item(
        &self,
        s: &Scope,
        f: &Fence,
        id: &str,
        revision: i64,
    ) -> Result<(u64, u64)> {
        self.check_items(s, f, &[(id.into(), revision)], PAGE).await
    }
    #[cfg(test)]
    pub(in crate::memory) async fn check_items(
        &self,
        s: &Scope,
        f: &Fence,
        items: &[Item],
        page: i64,
    ) -> Result<(u64, u64)> {
        let done = self.check(s, f, items, page).await?;
        Ok((done.stale, done.archived))
    }

    /// Every write of a check, and how long each held the project.
    #[cfg(test)]
    pub(in crate::memory) async fn timed_writes(
        &self,
        s: &Scope,
        f: &Fence,
        items: &[Item],
    ) -> Result<Vec<TimedWrite>> {
        let mut writes = Vec::new();
        for batch in items.chunks(BATCH) {
            let began = OffsetDateTime::now_utc();
            let items = self.with_votes(s, f, batch).await?;
            let reads = self.changing(s, f, &items, PAGE).await?;
            for (item, read) in items.iter().zip(reads) {
                let Some(read) = read else { continue };
                let start = std::time::Instant::now();
                let wrote = self.maintain_item(s, f, &item.item(), &read, began).await?;
                writes.push(TimedWrite {
                    held: start.elapsed(),
                    holding: read.holding.len(),
                    archived: wrote.is_some_and(|(_, archived)| archived > 0),
                    decided: wrote.is_some(),
                });
            }
        }
        Ok(writes)
    }

    /// EX-311: evidence is read without holding the project. Only a memory that
    /// needs a write takes it exclusively, and is decided again there.
    ///
    /// Results are committed in the order of the queue, so the memories checked
    /// longest ago come first whenever a check ends early and in the next queue.
    async fn check(&self, s: &Scope, f: &Fence, pending: &[Item], page: i64) -> Result<Outcome> {
        let mut done = Outcome::default();
        for batch in pending.chunks(BATCH) {
            let began = OffsetDateTime::now_utc();
            let mut items = Vec::new();
            let mut parts = vec![batch];
            while let Some(part) = parts.pop() {
                match self.with_votes(s, f, part).await {
                    Ok(part) => items.extend(part),
                    Err(Error::Unavailable) if part.len() > 1 => halve(&mut parts, part),
                    Err(Error::Unavailable) => done.left_out()?,
                    Err(e) => return Err(e),
                }
            }
            let reads = self.changing(s, f, &items, page).await?;
            let mut unchanged = Vec::new();
            for (item, read) in items.iter().zip(reads) {
                let Some(read) = read else {
                    unchanged.push(item.item());
                    continue;
                };
                self.mark_all(s, f, &unchanged, &mut done).await?;
                unchanged.clear();
                match self.maintain_item(s, f, &item.item(), &read, began).await {
                    Ok(Some((stale, archived))) => {
                        done.stale += stale;
                        done.archived += archived;
                    }
                    Ok(None) => done.changed += 1,
                    Err(Error::Unavailable) => done.left_out()?,
                    Err(e) => return Err(e),
                }
            }
            self.mark_all(s, f, &unchanged, &mut done).await?;
        }
        Ok(done)
    }

    /// Reads the votes on some memories and what earlier checks wrote.
    async fn with_votes(&self, s: &Scope, f: &Fence, items: &[Item]) -> Result<Vec<Judged>> {
        let mut a = self.shared(s, f).await?;
        let records = current(&mut a, items).await?;
        a.release().await?;
        let ids: Vec<_> = records.iter().map(|r| r.id.clone()).collect();
        let mut tx = self.evidence().await?;
        let mut votes = evidence::votes(&mut tx, s, &ids).await?;
        let mut written: HashMap<Item, Vec<String>> = HashMap::new();
        for (id, revision, action) in evidence::written(&mut tx, s, &ids).await? {
            written.entry((id, revision)).or_default().push(action);
        }
        tx.rollback().await?;
        Ok(records
            .into_iter()
            .map(|record| Judged {
                votes: votes.remove(&record.id).unwrap_or_default(),
                written: written
                    .remove(&(record.id.clone(), record.revision))
                    .unwrap_or_default(),
                record,
            })
            .collect())
    }

    /// The deliveries of each memory that needs a write, and nothing for one
    /// that has only to be marked.
    async fn changing(
        &self,
        s: &Scope,
        f: &Fence,
        items: &[Judged],
        page: i64,
    ) -> Result<Vec<Option<Read>>> {
        let mut changing: Vec<Option<Read>> = items.iter().map(|_| None).collect();
        let mut open = Vec::new();
        for (n, item) in items.iter().enumerate() {
            if item.may_write()? {
                open.push(n);
            }
        }
        if open.is_empty() {
            return Ok(changing);
        }
        let wanted: Vec<_> = open
            .iter()
            .map(|&n| Wanted {
                id: items[n].record.id.clone(),
                revision: items[n].record.revision,
                demotable: items[n].votes.demotable(),
            })
            .collect();
        let reads = self.uses(s, f, &wanted, page).await?;
        let demoted = {
            let (receipts, ids): (Vec<_>, Vec<_>) = open
                .iter()
                .zip(&reads)
                .filter_map(|(&n, read)| {
                    let at = demotion(&items[n].votes, &read.uses)?;
                    Some((at, items[n].record.id.clone()))
                })
                .unzip();
            // Only spares a write that would change nothing, so not worth a stop.
            let known = async {
                let mut tx = self.evidence().await?;
                evidence::demoted(&mut tx, &receipts, &ids).await
            };
            match known.await {
                Err(Error::Unavailable) => Default::default(),
                known => known?,
            }
        };
        for (n, read) in open.into_iter().zip(reads) {
            let Judged {
                record,
                votes,
                written,
            } = &items[n];
            let demote = demotion(votes, &read.uses)
                .is_some_and(|at| !demoted.contains(&(at, record.id.clone())));
            let write = verdict(record, votes, &read.uses)?
                .action
                .is_some_and(|action| !written.iter().any(|w| w == action));
            if demote || write {
                changing[n] = Some(read);
            }
        }
        Ok(changing)
    }

    /// Marks neighbours in the queue together.
    async fn mark_all(
        &self,
        s: &Scope,
        f: &Fence,
        items: &[Item],
        done: &mut Outcome,
    ) -> Result<()> {
        let mut parts = vec![items];
        while let Some(part) = parts.pop() {
            match self.mark(s, f, part).await {
                Err(Error::Unavailable) if part.len() > 1 => halve(&mut parts, part),
                Err(Error::Unavailable) => done.left_out()?,
                marked => marked?,
            }
        }
        Ok(())
    }

    /// The mark orders the next run and changes nothing agents see, so the
    /// project is only shared for it. That share excludes every writer of a
    /// pause, a revocation, an erasure and a new version until the commit. The
    /// statement itself skips a memory that is no longer the visible version.
    async fn mark(&self, s: &Scope, f: &Fence, items: &[Item]) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let mut a = self.shared(s, f).await?;
        let found = current(&mut a, items).await?;
        mark(&mut a, &found).await?;
        a.commit().await
    }

    /// Writes for one memory, with the project held exclusively. Admits the
    /// principal and the exact visible version again and decides from the rows
    /// as they are now; `read` only says which deliveries to look at. If those
    /// do not decide it any more, it writes nothing, not even the mark, and
    /// returns nothing: the next check reads this memory first.
    async fn maintain_item(
        &self,
        s: &Scope,
        f: &Fence,
        item: &Item,
        read: &Read,
        began: OffsetDateTime,
    ) -> Result<Option<(u64, u64)>> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        a.learning()?;
        sqlx::query("SET LOCAL jit=off").execute(&mut *a.tx).await?;
        let Some(before) = current(&mut a, std::slice::from_ref(item)).await?.pop() else {
            a.commit().await?;
            return Ok(Some((0, 0)));
        };
        let ids = [before.id.clone()];
        let mut votes = evidence::votes(&mut a.tx, s, &ids)
            .await?
            .remove(&item.0)
            .unwrap_or_default();
        let demotable = votes.demotable();
        let Some(uses) = evidence::uses_now(&mut a.tx, s, &before, demotable, read, began).await?
        else {
            a.release().await?;
            return Ok(None);
        };
        mark(&mut a, std::slice::from_ref(&before)).await?;
        let demoted = match demotion(&votes, &uses) {
            Some(receipt) => sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id) VALUES(gen_random_uuid(),$1,$2,$3,$4,$5,'unused_demotion.v1','negative',-0.35,$6) ON CONFLICT DO NOTHING")
                .bind(s.binding_id).bind(s.tenant_id).bind(receipt).bind(&before.id).bind(before.revision).bind(s.actor_id)
                .execute(&mut *a.tx).await?.rows_affected(),
            None => 0,
        };
        if demoted > 0 {
            // The recorded score includes the vote just written.
            votes = evidence::votes(&mut a.tx, s, &ids)
                .await?
                .remove(&item.0)
                .unwrap_or_default();
        }
        let verdict = verdict(&before, &votes, &uses)?;
        let inserted = match verdict.action {
            Some(action) => sqlx::query("INSERT INTO memory_maintenance_evidence(id,binding_id,item_id,item_revision,action,evidence) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING")
                .bind(Uuid::new_v4()).bind(s.binding_id).bind(&before.id).bind(before.revision).bind(action).bind(verdict.evidence)
                .execute(&mut *a.tx).await?.rows_affected(),
            None => 0,
        };
        let archived = verdict.archive && inserted > 0;
        if archived {
            archive(&mut a, s, before, votes.negatives).await?;
        }
        // A check timestamp alone cannot change recall. Publish every
        // ranking or content change with the item that caused it.
        if inserted > 0 || demoted > 0 {
            a.advance().await?;
        }
        a.commit().await?;
        Ok(Some((inserted, u64::from(archived))))
    }
}

/// A batch that meets a busy moment is tried again in parts, so that only the
/// memory that is busy is left out.
fn halve<'a>(parts: &mut Vec<&'a [Item]>, part: &'a [Item]) {
    let (first, second) = part.split_at(part.len() / 2);
    parts.extend([second, first]);
}

/// The asked versions that are still visible, active and the latest.
async fn current(a: &mut Access, items: &[Item]) -> Result<Vec<Record>> {
    let (ids, revisions): (Vec<_>, Vec<_>) = items.iter().cloned().unzip();
    let rows: Vec<Value> = sqlx::query_scalar(&format!(
        "SELECT payload FROM ({VISIBLE} AND v.is_latest AND v.status='active' AND v.id=ANY($4)) eligible
         JOIN unnest($4::text[],$5::bigint[]) WITH ORDINALITY q(asked,version,n)
          ON q.asked=eligible.id AND q.version=eligible.revision ORDER BY q.n"
    ))
    .bind(a.scope.tenant_id)
    .bind(a.scope.binding_id)
    .bind(&a.scope.sensitivities)
    .bind(&ids)
    .bind(&revisions)
    .fetch_all(&mut *a.tx)
    .await?;
    rows.into_iter()
        .map(|payload| {
            let record: Record = serde_json::from_value(payload)?;
            a.authorize_record(&record)?;
            Ok(record)
        })
        .collect()
}

/// Gives the records the times of their order here, a microsecond apart, because
/// the next queue is sorted by them. The rows are written in the order of the
/// IDs, so that two checks never wait for each other.
async fn mark(a: &mut Access, records: &[Record]) -> Result<()> {
    let ids: Vec<_> = records.iter().map(|r| r.id.clone()).collect();
    let revisions: Vec<_> = records.iter().map(|r| r.revision).collect();
    sqlx::query(
        "WITH now AS MATERIALIZED (SELECT clock_timestamp() AS at)
         INSERT INTO memory_maintenance_evidence(id,binding_id,item_id,item_revision,action,evidence,created_at)
         SELECT gen_random_uuid(),$1,q.id,q.revision,'checked','{}',now.at-(cardinality($2::text[])-q.n)*interval '1 microsecond'
          FROM now,unnest($2::text[],$3::bigint[]) WITH ORDINALITY q(id,revision,n) ORDER BY q.id
         ON CONFLICT(binding_id,item_id,item_revision,action) DO UPDATE SET created_at=excluded.created_at",
    )
    .bind(a.scope.binding_id)
    .bind(&ids)
    .bind(&revisions)
    .execute(&mut *a.tx)
    .await?;
    Ok(())
}

async fn archive(a: &mut Access, s: &Scope, before: Record, negatives: i64) -> Result<()> {
    let row = a.stored(&before.id).await?;
    let old = a.hydrate(row).await?;
    let mut after = before.clone();
    let now = OffsetDateTime::now_utc()
        .max(domain::timestamp(&before.recorded_from)? + time::Duration::microseconds(1));
    let now = now
        .replace_nanosecond(now.nanosecond() / 1000 * 1000)
        .map_err(|_| Error::Invalid)?;
    after.id = format!("mem_{}", Uuid::new_v4());
    after.revision += 1;
    after.predecessor_id = Some(before.id.clone());
    after.status = "archived".into();
    after.recorded_from = formatted(now);
    after.created_at = after.recorded_from.clone();
    after.metadata["evidence_archive"] = json!({"policy":"judged_misses.v1","negatives":negatives});
    domain::policy::validate_edit(&before, &after)?;
    sqlx::query("UPDATE memory_item_versions SET recorded_until=$3,successor_id=$4,is_latest=false WHERE tenant_id=$1 AND id=$2 AND is_latest")
        .bind(s.tenant_id).bind(&before.id).bind(now).bind(&after.id).execute(&mut *a.tx).await?;
    a.insert(&Version {
        record: after,
        sources: old.sources,
        recorded_until: None,
        successor_id: None,
    })
    .await
}
