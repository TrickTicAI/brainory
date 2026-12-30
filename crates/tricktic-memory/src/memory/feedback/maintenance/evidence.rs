//! What the daily check reads (EX-311). Every statement here is a plain read:
//! it takes no lock, so agents' lookups and saves go on beside it.
use super::*;
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};

/// `memory_output_items(rr)` is not empty, plus the conditions that make a
/// delivery count as a use. Written out instead of calling that function, which
/// starts its own query for every receipt (EX-297 did the same for votes).
/// The items it holds are `selection`, or for a hook receipt the elements of
/// `selection` at `emitted_positions`.
const COUNTED: &str =
    "rr.purpose='recall' AND rr.learning_allowed AND NOT rr.invalidated AND NOT rr.withheld
 AND (NOT rr.hook OR (rr.confirmed_at<'infinity' AND (rr.composition_id IS NULL
  OR (SELECT NOT e.diagnostic FROM memory_recall_safe_events e WHERE e.id=rr.composition_id))))
 AND NOT EXISTS(SELECT 1 FROM memory_capture_sources cs WHERE cs.binding_id=rr.binding_id
  AND cs.session_id=rr.session_id AND (cs.erased OR cs.excluded OR cs.internal))";
/// Receipts per statement: about a quarter of a second each, far below the
/// worker's limit of five seconds.
pub(super) const PAGE: i64 = 5_000;
const SMALLEST_PAGE: i64 = 300;
/// Busy moments and timeouts one read of the deliveries passes over. They leave
/// no memory out, so they do not count towards `BUSY`.
const RETRIES: usize = 10;
/// Under the lock all receipts created this long before the read are looked up
/// again. It only has to be longer than a lookup's transaction can stay open: the
/// read cannot see a receipt before that ends. What happens to a receipt later
/// (a confirmation, a withdrawal) needs no such window, see `Read`.
const REVISIT: time::Duration = time::Duration::days(1);
/// What is settled when a receipt is written, or never turns back: a receipt
/// that fails this can never count as a use.
const MAY_COUNT: &str =
    "rr.purpose='recall' AND rr.learning_allowed AND NOT rr.invalidated AND NOT rr.withheld";

pub(super) const MONTH: time::Duration = time::Duration::days(30);

/// The votes on one memory, as `memory_feedback_votes` counts them.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Votes {
    pub(super) score: Option<f64>,
    /// Different deliveries an independent judge called unhelpful.
    pub(super) negatives: i64,
    pub(super) positives: i64,
    pub(super) any_positive: bool,
    pub(super) any_negative: bool,
    pub(super) last_recall: Option<OffsetDateTime>,
}
impl Votes {
    /// Independent negative evidence and no positive vote at all.
    pub(super) fn demotable(&self) -> bool {
        self.any_negative && !self.any_positive
    }
}

/// `memory_feedback_scores` counts every vote of the project before it picks one
/// memory, so its arithmetic is repeated here for the asked memories only.
pub(super) async fn votes(
    c: &mut PgConnection,
    s: &Scope,
    ids: &[String],
) -> Result<HashMap<String, Votes>> {
    type Row = (
        String,
        Option<f64>,
        i64,
        i64,
        bool,
        bool,
        Option<OffsetDateTime>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "WITH source AS (
           SELECT item_id,source,avg(score) AS score,memory_feedback_weight(source) AS weight,
            count(DISTINCT receipt_id) FILTER(WHERE source='judged.v1' AND signal='negative') AS negatives,
            count(*) FILTER(WHERE signal='positive' AND source IN ('judged.v1','explicit.v1')) AS positives,
            bool_or(signal='positive') AS any_positive,
            bool_or(signal='negative' AND source IN ('explicit.v1','judged.v1')) AS any_negative,
            max(injected_at) AS last_recall
           FROM memory_feedback_votes WHERE binding_id=$1 AND item_id=ANY($2) GROUP BY item_id,source)
         SELECT item_id,sum(score*weight)/nullif(sum(weight),0),sum(negatives)::bigint,sum(positives)::bigint,
          bool_or(any_positive),bool_or(any_negative),max(last_recall) FROM source GROUP BY item_id",
    )
    .bind(s.binding_id)
    .bind(ids)
    .fetch_all(c)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(id, score, negatives, positives, any_positive, any_negative, last_recall)| {
                let votes = Votes {
                    score,
                    negatives,
                    positives,
                    any_positive,
                    any_negative,
                    last_recall,
                };
                (id, votes)
            },
        )
        .collect())
}

/// What an earlier check already wrote for these versions.
pub(super) async fn written(
    c: &mut PgConnection,
    s: &Scope,
    ids: &[String],
) -> Result<HashSet<(String, i64, String)>> {
    let rows: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT item_id,item_revision,action FROM memory_maintenance_evidence
         WHERE binding_id=$1 AND item_id=ANY($2) AND action IN ('stale','archive_judged_misses')",
    )
    .bind(s.binding_id)
    .bind(ids)
    .fetch_all(c)
    .await?;
    Ok(rows.into_iter().collect())
}

/// Whether these deliveries already carry the demotion of that memory.
pub(super) async fn demoted(
    c: &mut PgConnection,
    receipts: &[Uuid],
    ids: &[String],
) -> Result<HashSet<(Uuid, String)>> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT f.receipt_id,f.item_id FROM memory_feedback f JOIN unnest($1::uuid[],$2::text[]) q(receipt,item)
          ON f.receipt_id=q.receipt AND f.item_id=q.item AND f.source='unused_demotion.v1'",
    )
    .bind(receipts)
    .bind(ids)
    .fetch_all(c)
    .await?;
    Ok(rows.into_iter().collect())
}

/// The deliveries of one memory that count as uses.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Uses {
    /// Deliveries older than 12 hours, counted up to three.
    pub(super) settled: i64,
    /// The newest of all those that held the current version.
    pub(super) current: Option<Uuid>,
    pub(super) latest: Option<OffsetDateTime>,
}
/// What the read found for one memory. The project is not held meanwhile, so a
/// delivery can start or stop to count before the write: it is confirmed late, it
/// is withdrawn, its session is excluded. Therefore the read returns not only the
/// deliveries that count but every one that holds the memory, from now back to
/// `to`. Under the lock those rows are judged as they are then.
#[derive(Clone, Debug, Default)]
pub(super) struct Read {
    pub(super) uses: Uses,
    pub(super) holding: Vec<Uuid>,
    /// Nothing means that all deliveries of the project were read.
    to: Option<OffsetDateTime>,
}
impl Read {
    /// Whether everything a decision needs lies in the part that was read. A use
    /// before `to` is older than all of those, so it could change nothing.
    fn answers(&self, uses: &Uses, demotable: bool) -> bool {
        let Some(to) = self.to else { return true };
        (!demotable || (uses.settled >= 3 && uses.current.is_some()))
            && (uses.latest.is_some() || OffsetDateTime::now_utc() - to > MONTH)
    }
}
pub(super) struct Wanted {
    pub(super) id: String,
    pub(super) revision: i64,
    /// Needs its settled deliveries, however old. Every other memory is asked
    /// only whether it was used in the last 30 days.
    pub(super) demotable: bool,
}

/// How fast the deliveries are read, and how often a page is tried again.
struct Pace {
    size: i64,
    retries: usize,
}
impl Pace {
    fn again(&mut self) -> Result<()> {
        if self.retries == RETRIES {
            return Err(Error::Unavailable);
        }
        self.retries += 1;
        Ok(())
    }
    fn smaller(&mut self) -> Result<()> {
        self.size = (self.size / 4).max(SMALLEST_PAGE.min(self.size));
        self.again()
    }
}

type Delivery = (i32, Uuid, OffsetDateTime, bool, bool, bool);

impl Feedback {
    /// Reads the project's deliveries once, newest first, for all wanted
    /// memories together, and stops when each has its answer. The permission is
    /// asked again before every page and no lock is held while a page is read.
    pub(super) async fn uses(
        &self,
        s: &Scope,
        f: &Fence,
        wanted: &[Wanted],
        page: i64,
    ) -> Result<Vec<Read>> {
        let mut reads = vec![Read::default(); wanted.len()];
        let mut open: Vec<i32> = (0..wanted.len() as i32).collect();
        let mut before: Option<(OffsetDateTime, Uuid)> = None;
        let mut pace = Pace {
            size: page,
            retries: 0,
        };
        while !open.is_empty() {
            match self.admitted(s, f).await {
                Err(Error::Unavailable) => {
                    pace.again()?;
                    continue;
                }
                admitted => admitted?,
            }
            let (rows, end) = match self.page(s, wanted, &open, before, pace.size).await {
                Err(Error::Unavailable) => {
                    pace.smaller()?;
                    continue;
                }
                page => page?,
            };
            for (n, receipt, at, counted, settled, current) in rows {
                let Read { uses, holding, .. } = &mut reads[n as usize];
                holding.push(receipt);
                if !counted {
                    continue;
                }
                uses.latest.get_or_insert(at);
                if settled && uses.settled < 3 {
                    uses.settled += 1;
                }
                if settled && current {
                    uses.current.get_or_insert(receipt);
                }
            }
            for &n in &open {
                reads[n as usize].to = end.map(|(at, _)| at);
            }
            open.retain(|&n| {
                let read = &reads[n as usize];
                !read.answers(&read.uses, wanted[n as usize].demotable)
            });
            before = end;
        }
        Ok(reads)
    }

    async fn page(
        &self,
        s: &Scope,
        wanted: &[Wanted],
        open: &[i32],
        before: Option<(OffsetDateTime, Uuid)>,
        size: i64,
    ) -> Result<(Vec<Delivery>, Option<(OffsetDateTime, Uuid)>)> {
        let (at, id) = before.unzip();
        let mut read = self.evidence().await?;
        let end: Option<(OffsetDateTime, Uuid)> = sqlx::query_as(
            "SELECT created_at,id FROM memory_retrieval_receipts WHERE binding_id=$1
              AND (created_at,id)<(coalesce($2,'infinity'),coalesce($3,'ffffffff-ffff-ffff-ffff-ffffffffffff'::uuid))
             ORDER BY created_at DESC,id DESC OFFSET $4 LIMIT 1",
        )
        .bind(s.binding_id)
        .bind(at)
        .bind(id)
        .bind(size - 1)
        .fetch_optional(&mut *read)
        .await?;
        let of = |n: &i32| &wanted[*n as usize];
        // MATERIALIZED: decide once per receipt, not once per item it holds.
        let rows = sqlx::query_as(&format!(
            "WITH wanted AS (SELECT * FROM unnest($6::int[],$7::text[],$8::bigint[]) w(n,id,revision)),
             receipt AS MATERIALIZED (
              SELECT rr.id,rr.created_at,rr.selection,rr.hook,rr.emitted_positions,({COUNTED}) IS TRUE AS counted
              FROM memory_retrieval_receipts rr
              WHERE rr.binding_id=$1
               AND (rr.created_at,rr.id)<(coalesce($2,'infinity'),coalesce($3,'ffffffff-ffff-ffff-ffff-ffffffffffff'::uuid))
               AND (rr.created_at,rr.id)>=(coalesce($4,'-infinity'),coalesce($5,'00000000-0000-0000-0000-000000000000'::uuid))
               AND {MAY_COUNT})
             SELECT w.n,rr.id,rr.created_at,
              rr.counted AND bool_or(NOT rr.hook OR e.pos=ANY(rr.emitted_positions)) IS TRUE,
              rr.created_at<clock_timestamp()-interval '12 hours',
              bool_or((NOT rr.hook OR e.pos=ANY(rr.emitted_positions)) AND e.item->'revision'=to_jsonb(w.revision)) IS TRUE
             FROM receipt rr CROSS JOIN LATERAL jsonb_array_elements(rr.selection) WITH ORDINALITY e(item,pos)
             JOIN wanted w ON w.id=e.item->>'id'
             -- A confirmed lookup never changes what it showed.
             WHERE NOT rr.hook OR rr.emitted_positions IS NULL OR e.pos=ANY(rr.emitted_positions)
             GROUP BY w.n,rr.id,rr.created_at,rr.counted ORDER BY rr.created_at DESC,rr.id DESC"
        ))
        .bind(s.binding_id)
        .bind(at)
        .bind(id)
        .bind(end.map(|e| e.0))
        .bind(end.map(|e| e.1))
        .bind(open)
        .bind(open.iter().map(|n| of(n).id.clone()).collect::<Vec<_>>())
        .bind(open.iter().map(|n| of(n).revision).collect::<Vec<_>>())
        .fetch_all(&mut *read)
        .await?;
        read.rollback().await?;
        Ok((rows, end))
    }

    /// A transaction that reads evidence and can do nothing else. Compiling
    /// these statements costs more than running them.
    pub(super) async fn evidence(&self) -> Result<sqlx::Transaction<'static, sqlx::Postgres>> {
        let mut tx = self.store.context().pool().begin().await?;
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL jit=off").execute(&mut *tx).await?;
        Ok(tx)
    }
}

/// `uses` again for one memory while its project is held, from the rows as they
/// are now: every delivery the read found to hold it, and all since shortly
/// before that read `began`. Nothing if those do not decide it any more.
pub(super) async fn uses_now(
    c: &mut PgConnection,
    s: &Scope,
    item: &Record,
    demotable: bool,
    read: &Read,
    began: OffsetDateTime,
) -> Result<Option<Uses>> {
    // Newest first, and a receipt is only judged until the answer is there.
    let newest = format!(
        "SELECT rr.id,rr.created_at FROM (SELECT * FROM named ORDER BY created_at DESC,id DESC OFFSET 0) rr WHERE {COUNTED}
          AND EXISTS(SELECT 1 FROM jsonb_array_elements(rr.selection) WITH ORDINALITY e(item,pos)
           WHERE e.item->>'id'=$2 AND (NOT rr.hook OR e.pos=ANY(rr.emitted_positions))"
    );
    let settled = "rr.created_at<clock_timestamp()-interval '12 hours'";
    let row: (i64, Option<Uuid>, Option<OffsetDateTime>) = sqlx::query_as(&format!(
        "WITH named AS MATERIALIZED (
          SELECT * FROM memory_retrieval_receipts rr WHERE rr.binding_id=$1 AND rr.created_at>=$5
           AND rr.selection @> $6
          UNION ALL SELECT * FROM memory_retrieval_receipts rr WHERE rr.id=ANY($4) AND rr.binding_id=$1 AND rr.created_at<$5)
         SELECT (SELECT count(*) FROM ({newest}) AND {settled} LIMIT 3) three),
          (SELECT id FROM ({newest} AND e.item->'revision'=to_jsonb($3::bigint)) AND {settled} LIMIT 1) held),
          (SELECT created_at FROM ({newest}) LIMIT 1) latest)"
    ))
    .bind(s.binding_id)
    .bind(&item.id)
    .bind(item.revision)
    .bind(&read.holding)
    .bind(began - REVISIT)
    // Ready-made: built inside the query, it is built again for every row.
    .bind(json!([{"id":item.id}]))
    .fetch_one(c)
    .await?;
    let uses = Uses {
        settled: row.0,
        current: row.1,
        latest: row.2,
    };
    Ok(read.answers(&uses, demotable).then_some(uses))
}

#[cfg(test)]
#[test]
fn a_page_that_fails_is_tried_again_smaller_and_not_for_ever() {
    let mut pace = Pace {
        size: PAGE,
        retries: 0,
    };
    let sizes: Vec<_> = (0..4)
        .map(|_| {
            pace.smaller().unwrap();
            pace.size
        })
        .collect();
    assert_eq!(sizes, [1_250, 312, 300, 300]);
    // A busy project says nothing about the size of a page.
    for _ in 4..RETRIES {
        pace.again().unwrap();
    }
    assert_eq!(pace.size, 300);
    assert!(matches!(pace.again(), Err(Error::Unavailable)));
    assert!(matches!(pace.smaller(), Err(Error::Unavailable)));
}
