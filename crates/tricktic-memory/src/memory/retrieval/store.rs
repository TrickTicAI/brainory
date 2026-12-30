use super::*;
use sha2::{Digest, Sha256};
use sqlx::Row;
type CandidateSet = Vec<(Record, Option<f32>)>;

/// What a finished recall rests on, for a caller that delivers it later.
pub(in crate::memory) struct Kept {
    pub(super) q: Recall,
    pub(super) records: CandidateSet,
    pub(super) basis: Basis,
}

impl Kept {
    pub(in crate::memory) fn moved(&self, a: &Access) -> bool {
        self.basis.snapshot != a.snapshot
    }
}

/// What a selection rests on.
#[derive(Clone)]
pub(super) struct Basis {
    /// The project's snapshot number under which the candidates were last right.
    pub(super) snapshot: i64,
    /// The question's vector, to score the candidates' vectors again.
    pub(super) vector: Option<provider::Embedding>,
    /// The number the search itself ran under. It stays when the other moves on.
    pub(super) searched: i64,
    /// The scores of the project's reranker, once the order rests on them.
    pub(super) ranked: Option<crate::memory::providers::rerank::Outcome>,
}

impl Retrieval {
    /// Lookups of one project share this admission, learning recalls too: a
    /// lookup writes its own receipt and never advances the source snapshot, so
    /// it needs no admission as a writer (EX-298).
    pub(super) async fn gate(&self, scope: &Scope, fence: &Fence) -> Result<Access> {
        let a = self.store.access(scope, fence, "recall", false).await?;
        if a.effective_mode() == Mode::Off {
            return Err(Error::Denied);
        }
        Ok(a)
    }
    pub(super) async fn selection_gate(&self, scope: &Scope, fence: &Fence) -> Result<Access> {
        let a = self.store.selection_access(scope, fence).await?;
        if a.effective_mode() == Mode::Off {
            return Err(Error::Denied);
        }
        Ok(a)
    }
    pub(super) async fn selection_finish(
        &self,
        a: Access,
        scope: &Scope,
        fence: &Fence,
    ) -> Result<Access> {
        use sqlx::Executor;
        // No candidate-read transaction commits. Final admission uses the
        // caller's original grant/fence, never a refreshed policy epoch.
        // The next transaction begins with the end of this one, which gives back
        // its locks, settings and snapshot as any other end does. Asking for the
        // project's row while still holding the grant's could deadlock with a
        // writer that holds the first and wants the second.
        let mut tx = a.tx;
        tx.execute("ROLLBACK AND CHAIN").await?;
        // The caller compares the snapshot, with `carries`.
        let a = self
            .store
            .access_in(tx, scope, fence, "recall", false)
            .await?;
        if a.effective_mode() == Mode::Off {
            return Err(Error::Denied);
        }
        Ok(a)
    }
    pub(super) async fn config(
        &self,
        a: &mut Access,
    ) -> Result<(Option<ModelSpace>, bool, bool, i64)> {
        let row = sqlx::query("SELECT model_space,provider_allowed,cloud_allowed,revision FROM memory_retrieval_config WHERE binding_id=$1 FOR SHARE")
            .bind(a.scope.binding_id).fetch_optional(&mut *a.tx).await?;
        match row {
            None => Ok((None, false, false, 0)),
            Some(r) => Ok((
                r.try_get::<Option<Value>, _>("model_space")?
                    .map(serde_json::from_value)
                    .transpose()?,
                r.try_get("provider_allowed")?,
                r.try_get("cloud_allowed")?,
                r.try_get("revision")?,
            )),
        }
    }
    pub(in crate::memory) async fn candidates(
        &self,
        a: &mut Access,
        q: &Recall,
        vector: Option<&provider::Embedding>,
    ) -> Result<Vec<(Record, Option<f32>)>> {
        Ok(self.candidates_with_evidence(a, q, vector, false).await?.0)
    }
    pub(super) async fn candidates_with_evidence(
        &self,
        a: &mut Access,
        q: &Recall,
        vector: Option<&provider::Embedding>,
        evidence: bool,
    ) -> Result<(CandidateSet, Option<Value>)> {
        timing::checkpoint(timing::Stage::CandidateSql).await;
        #[cfg(test)]
        let mut profile = super::profile::Timeline::new("candidates");
        let at = q.as_of.as_deref().map(timestamp).transpose()?;
        let valid = valid_at(q)?;
        let terms = super::query::tsquery(&q.query);
        // Every candidate leg shares the same SQL prefilter. The provider never
        // sees inaccessible rows, even as omission counts or vector candidates.
        let mut sql = format!(include_str!("candidates.sql"), VISIBLE = VISIBLE);
        if evidence {
            sql = diagnostics::candidate_sql(&sql);
        }
        // Index accounting uses the configured space even after an embedding
        // failure. The vector leg remains disabled without a query vector.
        let space = if evidence && vector.is_none() {
            self.config(a)
                .await?
                .0
                .map(serde_json::to_value)
                .transpose()?
        } else {
            vector.map(|e| serde_json::to_value(&e.space)).transpose()?
        };
        plan_for_this_project(a).await?;
        let rows = sqlx::query(&sql)
            .bind(a.scope.tenant_id)
            .bind(a.scope.binding_id)
            .bind(&a.scope.sensitivities)
            .bind(at)
            .bind(valid)
            .bind(&q.entity_id)
            .bind(&q.allowed_sensitivities)
            .bind(q.include_historical_workspaces)
            .bind(q.workspace_id.map(|id| id.to_string()))
            .bind(q.observation_id.map(|id| id.to_string()))
            .bind(terms)
            .bind(vector.map(|e| e.vector.clone()))
            .bind(space)
            .bind(identifiers::scope_identifiers(q))
            .bind(crate::memory::feedback::policy::memory_query_cluster(
                &q.query,
            ))
            .fetch_all(&mut *a.tx)
            .await?;
        #[cfg(test)]
        profile.mark("candidate_sql");
        timing::checkpoint(timing::Stage::CandidateHydration).await;
        let mut result = Vec::new();
        let mut counts = None;
        for row in rows {
            if evidence && counts.is_none() {
                counts = Some(row.try_get::<Value, _>("causal_counts")?);
            }
            let Some(payload) = row.try_get::<Option<Value>, _>("payload")? else {
                continue;
            };
            let mut r: Record = serde_json::from_value(payload)?;
            r.extensions.insert(
                "fts_rank".into(),
                json!(row.try_get::<Option<f32>, _>("fts_rank")?),
            );
            if admitted_row(a, q, &row, &mut r, valid).await? {
                result.push((
                    r,
                    row.try_get::<Option<f64>, _>("semantic")?.map(|s| s as f32),
                ));
            }
        }
        #[cfg(test)]
        {
            profile.mark("candidate_hydration_policy");
            profile.end(true);
        }
        if let Some(counts) = counts.as_mut() {
            counts["hydrated_eligible_candidates"] = json!(result.len());
        }
        #[cfg(test)]
        crate::memory::graph::connections::discover(a, q, &mut result).await?;
        Ok((result, counts))
    }
    /// The project's snapshot number moves with every write in it. After a
    /// move this decides whether a selection may go on: `a` holds the shared
    /// state lock, so nothing in the project changes until it ends, and every
    /// candidate is read again under the search's own conditions. One that was
    /// corrected, erased, excluded, revoked, that expired or that has other
    /// feedback answers `false`, and the caller selects again (EX-295).
    ///
    /// A new memory is left to the next recall, with one exception: a new explicit
    /// correction can withhold a candidate without touching it (`corrected`). A
    /// carried selection is never cached, so the next recall sees everything saved
    /// before it.
    /// The number never covered everything either: an erasure in another project
    /// of the account or a changed right does not move it. Admission (`gate`)
    /// and the delivery's own reads catch those, moved number or not.
    pub(super) async fn carries(
        &self,
        a: &mut Access,
        q: &Recall,
        purpose: Purpose,
        records: &[(Record, Option<f32>)],
        basis: &mut Basis,
    ) -> Result<bool> {
        if a.snapshot == basis.snapshot {
            return Ok(true);
        }
        timing::transition(timing::Change::Corpus, timing::snapshot_started());
        // Replay and evaluation promise one exact snapshot.
        if !matches!(purpose, Purpose::Recall)
            || !unchanged(a, q, records, basis).await?
            || corrected(a, q, records, basis).await?
            || !self.ranked_the_same(a, basis).await
        {
            return Ok(false);
        }
        basis.snapshot = a.snapshot;
        Ok(true)
    }
    /// Another reranker, or another limit for its scores, moves the number too.
    /// The order would then rest on a choice the owner has taken back.
    async fn ranked_the_same(&self, a: &mut Access, basis: &Basis) -> bool {
        let reranker = self.provider.as_ref().and_then(|p| p.scoped_reranker());
        match (&basis.ranked, reranker) {
            (None, _) => true,
            (Some(ranked), Some(reranker)) => reranker.current(a, ranked).await.unwrap_or(false),
            (Some(_), None) => false,
        }
    }
    /// `carries` for a recall whose reply is out already.
    pub(in crate::memory) async fn still(&self, a: &mut Access, kept: &mut Kept) -> Result<bool> {
        let Kept { q, records, basis } = kept;
        self.carries(a, q, Purpose::Recall, records, basis).await
    }
    pub(super) fn cache_key(
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        snapshot: i64,
        config: i64,
        space: &Option<ModelSpace>,
    ) -> Result<String> {
        let mut selection = q.clone();
        selection.automatic_event_id = None;
        selection.composition = None;
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(&(
            scope,
            fence,
            &selection,
            snapshot,
            config,
            space,
            BUILD,
            diagnostics::enabled(),
            diagnostics::candidates_enabled(),
        ))?)))
    }
    pub(super) async fn cached(a: &mut Access, key: &str) -> Result<Option<SelectionResult>> {
        let value: Option<Value> = sqlx::query_scalar("SELECT selection FROM memory_retrieval_cache WHERE binding_id=$1 AND cache_key=$2 AND expires_at>clock_timestamp()")
            .bind(a.scope.binding_id).bind(key).fetch_optional(&mut *a.tx).await?;
        value
            .map(serde_json::from_value)
            .transpose()
            .map_err(Into::into)
    }
    pub(super) async fn cache(a: &mut Access, key: &str, value: &SelectionResult) -> Result<()> {
        // Concurrent misses must not queue on the same cache row while holding
        // shared delivery fences. One publisher performs bounded maintenance;
        // every other request still delivers and records its computed recall.
        // Cache publication is optional, unlike receipts or background work.
        let publish: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1,948612))")
                .bind(a.scope.binding_id.to_string())
                .fetch_one(&mut *a.tx)
                .await?;
        if !publish {
            return Ok(());
        }
        // Bounded by binding; an eviction affects performance only.
        sqlx::query("DELETE FROM memory_retrieval_cache WHERE binding_id=$1 AND (expires_at<=clock_timestamp() OR cache_key IN (SELECT cache_key FROM memory_retrieval_cache WHERE binding_id=$1 ORDER BY expires_at DESC OFFSET 127))")
            .bind(a.scope.binding_id).execute(&mut *a.tx).await?;
        sqlx::query("INSERT INTO memory_retrieval_cache(binding_id,cache_key,selection,expires_at) VALUES($1,$2,$3,clock_timestamp()+interval '30 seconds') ON CONFLICT(binding_id,cache_key) DO UPDATE SET selection=excluded.selection,expires_at=excluded.expires_at")
            .bind(a.scope.binding_id).bind(key).bind(serde_json::to_value(value)?).execute(&mut *a.tx).await?;
        Ok(())
    }
}

/// Before the search and before the two questions cut out of it.
async fn plan_for_this_project(a: &mut Access) -> Result<()> {
    // This bounded OLTP query can cross PostgreSQL's JIT threshold on a
    // custom plan. Compiling hundreds of functions consumed ~3 seconds
    // before reranking, versus ~420 ms without JIT on the same plan.
    // Keep compilation out of the recall deadline, without changing the
    // global/session default or the candidate selection semantics.
    // After five runs on one connection PostgreSQL may switch to a plan
    // made for an average project. On the largest projects that plan took
    // about 3 seconds instead of 0.7 (EX-297). Planning costs ~15 ms.
    // Without it the question for new memories read 108 blocks among 200
    // memories and 556 among 2,000 (EX-295).
    sqlx::query(
        "SELECT set_config('jit','off',true),set_config('plan_cache_mode','force_custom_plan',true)",
    )
    .execute(&mut *a.tx)
    .await?;
    Ok(())
}

/// Current ranking signals and the policy checks of one candidate row. The
/// search and the check of a moved snapshot share it, so they cannot disagree.
async fn admitted_row(
    a: &mut Access,
    q: &Recall,
    row: &sqlx::postgres::PgRow,
    r: &mut Record,
    valid: OffsetDateTime,
) -> Result<bool> {
    // Derive ranking signals from eligible receipts in the same bounded
    // query. Retired labels cannot survive through stale payload fields.
    r.extensions.insert(
        "usefulness_score".into(),
        json!(row.try_get::<f64, _>("usefulness_score")?),
    );
    r.extensions.insert(
        "authoritative_feedback".into(),
        json!(row.try_get::<bool, _>("authoritative_feedback")?),
    );
    r.extensions.insert(
        "staleness_flag".into(),
        json!(row.try_get::<Option<String>, _>("staleness_flag")?),
    );
    r.extensions.insert(
        "strength".into(),
        json!(1.0 + (row.try_get::<i64, _>("positives")? as f64).ln_1p()),
    );
    if let Some(at) = row.try_get::<Option<OffsetDateTime>, _>("last_used_at")? {
        r.extensions.insert(
            "last_used_at".into(),
            json!(crate::memory::store::items::formatted(at)),
        );
    }
    a.authorize_record(r)?;
    if let domain::Applicability::BusinessContext { scope } = &r.applicability {
        a.business_source(scope).await?;
    }
    Ok(
        domain::policy::recallable(r, &selection(q, &a.scope), valid)
            && crate::memory::operational::recallable(a, r).await?,
    )
}

fn between<'a>(sql: &'a str, from: &str, to: &str) -> &'a str {
    let start = sql.find(from).expect("candidates.sql changed its shape");
    let end = sql[start..]
        .find(to)
        .expect("candidates.sql changed its shape");
    &sql[start..start + end]
}

/// The conditions of `candidates.sql` for the memories of `$16`, cut out of the
/// search itself, so that a condition added there also counts here. `select`
/// reads from `eligible k` and `memory_search_documents m`.
fn narrowed(select: &str, prefix: &str, ids: &str, rest: &str) -> String {
    let sql = format!(include_str!("candidates.sql"), VISIBLE = VISIBLE);
    let eligible = between(&sql, "missed AS MATERIALIZED", "), query_terms AS");
    // Both places that read memories, so that neither reads the whole project.
    const NAMED: &str = "v.identifiers && (";
    assert!(
        eligible.matches(VISIBLE).count() == 1 && eligible.matches(NAMED).count() == 1,
        "candidates.sql changed its shape"
    );
    let eligible = eligible
        .replace(VISIBLE, &format!("{VISIBLE} AND v.id=ANY({ids})"))
        // `||` keeps the planner off the identifier index, which finds every
        // memory of the project that names the same card.
        .replace(
            NAMED,
            &format!("v.id=ANY({ids}) AND (v.identifiers||'{{}}'::text[]) && ("),
        );
    let documents = between(&sql, " AND m.valid_from<=$5", "), prepared AS");
    format!(
        "WITH {prefix}{eligible}) SELECT {select} FROM eligible k
         JOIN memory_item_versions e ON e.tenant_id=$1 AND e.id=k.id
         JOIN memory_search_documents m ON m.tenant_id=$1 AND m.binding_id=$2 AND m.item_id=k.id
         {documents} {rest}"
    )
}

/// Every candidate again, with the signals and the similarity the ranking used:
/// a rebuilt vector changes the score, not the version. A candidate without a
/// similarity may have a vector that was not among the 100 closest, so a first
/// vector for such a candidate is not noticed.
fn current_sql() -> String {
    let sql = format!(include_str!("candidates.sql"), VISIBLE = VISIBLE);
    let signals = between(&sql, " coalesce(feedback.cluster_score", "FROM chosen c");
    let joins = between(&sql, "LEFT JOIN LATERAL (\n SELECT sum(", "ORDER BY e.id");
    narrowed(
        &format!(
            "e.id,e.payload,CASE WHEN e.id=ANY($18) THEN
             (SELECT memory_retrieval_cosine(w.embedding,$12::double precision[])
              FROM memory_retrieval_vectors w WHERE w.tenant_id=$1 AND w.item_id=e.id
              AND w.item_revision=e.revision AND w.model_space=$13) END AS semantic,{signals}"
        ),
        "",
        "$16",
        joins,
    )
}

/// Every memory saved since the candidates were last right (`$17`) that this
/// question could find, whatever its words. Reads through `memory_item_saved_at`,
/// so it costs what was written since then and not what the project holds.
fn newer_sql() -> String {
    narrowed(
        "e.payload",
        "newer AS MATERIALIZED (
          SELECT n.id FROM memory_item_versions n
          WHERE n.binding_id=$2 AND n.saved_at_snapshot>=$17 AND NOT n.id=ANY($16)
         ), ",
        "ARRAY(SELECT id FROM newer)",
        "",
    )
}

/// Run one of the two statements above with the search's own parameters.
async fn narrow(
    a: &mut Access,
    q: &Recall,
    sql: &str,
    valid: OffsetDateTime,
    records: &[(Record, Option<f32>)],
    basis: &Basis,
) -> Result<Vec<sqlx::postgres::PgRow>> {
    let at = q.as_of.as_deref().map(timestamp).transpose()?;
    let ids: Vec<&str> = records.iter().map(|(r, _)| r.id.as_str()).collect();
    let scored: Vec<&str> = records
        .iter()
        .filter(|(_, semantic)| semantic.is_some())
        .map(|(r, _)| r.id.as_str())
        .collect();
    let space = basis
        .vector
        .as_ref()
        .map(|e| serde_json::to_value(&e.space))
        .transpose()?;
    Ok(sqlx::query(sql)
        .bind(a.scope.tenant_id)
        .bind(a.scope.binding_id)
        .bind(&a.scope.sensitivities)
        .bind(at)
        .bind(valid)
        .bind(&q.entity_id)
        .bind(&q.allowed_sensitivities)
        .bind(q.include_historical_workspaces)
        .bind(q.workspace_id.map(|id| id.to_string()))
        .bind(q.observation_id.map(|id| id.to_string()))
        .bind(super::query::tsquery(&q.query))
        .bind(basis.vector.as_ref().map(|e| e.vector.clone()))
        .bind(space)
        .bind(identifiers::scope_identifiers(q))
        .bind(crate::memory::feedback::policy::memory_query_cluster(
            &q.query,
        ))
        .bind(ids)
        .bind(basis.snapshot)
        .bind(scored)
        .fetch_all(&mut *a.tx)
        .await?)
}

fn valid_at(q: &Recall) -> Result<OffsetDateTime> {
    Ok(q.valid_at
        .as_deref()
        .or(q.as_of.as_deref())
        .map(timestamp)
        .transpose()?
        .unwrap_or_else(timing::now))
}

pub(super) async fn unchanged(
    a: &mut Access,
    q: &Recall,
    records: &[(Record, Option<f32>)],
    basis: &Basis,
) -> Result<bool> {
    // This runs only after the snapshot has moved, and before `corrected`.
    plan_for_this_project(a).await?;
    if records.is_empty() {
        return Ok(true);
    }
    let valid = valid_at(q)?;
    let mut current = std::collections::HashMap::new();
    for row in narrow(a, q, &current_sql(), valid, records, basis).await? {
        let mut r: Record = serde_json::from_value(row.try_get("payload")?)?;
        if admitted_row(a, q, &row, &mut r, valid).await? {
            let semantic = row.try_get::<Option<f64>, _>("semantic")?.map(|s| s as f32);
            current.insert(row.try_get::<String, _>("id")?, (r, semantic));
        }
    }
    Ok(records.iter().all(|(before, score)| {
        current
            .remove(&before.id)
            .is_some_and(|(mut now, semantic)| {
                // The text's rank follows from the text, which is compared here.
                if let Some(rank) = before.extensions.get("fts_rank") {
                    now.extensions.insert("fts_rank".into(), rank.clone());
                }
                now == *before && semantic == *score
            })
    }))
}

/// Did somebody save an explicit correction since then? It suppresses another
/// memory without changing that memory's row (`evidence::superseded`), so only a
/// new search can apply it. Nothing else that is new changes a candidate's
/// standing: a successor, a vote, a staleness mark and a judged contradiction are
/// all read with the candidate (`unchanged`), and relations between entities only
/// describe a delivered memory.
pub(super) async fn corrected(
    a: &mut Access,
    q: &Recall,
    records: &[(Record, Option<f32>)],
    basis: &Basis,
) -> Result<bool> {
    for row in narrow(a, q, &newer_sql(), valid_at(q)?, records, basis).await? {
        if evidence::corrects(&serde_json::from_value(row.try_get("payload")?)?) {
            return Ok(true);
        }
    }
    Ok(false)
}
