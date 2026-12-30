use super::*;
use crate::memory::{
    jobs::processing::consolidation::{formation, reconcile},
    quality::criteria::{
        memory_duplicate_identifiers_match, MEMORY_DUPLICATE_SIMILARITY_THRESHOLD,
    },
    store::items::VISIBLE,
};

/// The memories a save is compared with. Every query here binds $1 tenant,
/// $2 binding, $4 sensitivity and $5 applicability.
const ELIGIBLE: &str = "v.tenant_id=$1 AND v.binding_id=$2 AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL AND v.sensitivity=$4 AND v.payload->'applicability'=$5 AND v.payload->>'kind' IN ('semantic','note') AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id)";
/// Only the first 200 of the ranking were ever compared. A memory further down
/// is no duplicate, however similar it is: the save stays a memory of its own.
const RANKED: &str = "SELECT (SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$2),$7=ANY(ARRAY(SELECT v.id FROM memory_item_versions v WHERE {ELIGIBLE} AND v.sensitivity=ANY($3) ORDER BY (v.payload->>'content'=$6) DESC,ts_rank(to_tsvector('simple',v.payload->>'content'),plainto_tsquery('simple',$6)) DESC,v.id LIMIT 200))";

/// The memories of a kept shortlist ($7) again, in its order and with every rule
/// the search has. The snapshot number alone would not do: an erasure counts for
/// the whole tenant and raises only the number of the project it was made in.
const KEPT: &str = "SELECT seen.payload->>'content'=$6,seen.payload FROM unnest($7::text[]) WITH ORDINALITY kept(id,place) JOIN LATERAL ({VISIBLE} AND v.id=kept.id AND {ELIGIBLE}) seen ON true ORDER BY kept.place";

/// What was found out about a save before it waited for the project. Each part
/// holds only while the project is at the snapshot it was made at.
pub(in crate::memory) struct Before {
    snapshot: i64,
    /// The ids of the shortlist. None at all is an answer too, and the usual one.
    shortlist: Vec<String>,
    ranked: Option<Ranked>,
}

/// Whether `target` is compared at all. It holds only for this memory.
struct Ranked {
    target: Target,
    snapshot: i64,
    compared: bool,
}

/// The memories worth comparing, and the project's snapshot they were found at.
pub(super) struct Shortlist {
    snapshot: i64,
    pub(super) found: Vec<Likely>,
}

/// A memory of the shortlist, and whether its text is the very same.
pub(super) struct Likely {
    same: bool,
    pub(super) record: Record,
}

pub(super) async fn likely<'e>(
    db: impl sqlx::PgExecutor<'e>,
    scope: &Scope,
    r: &Record,
    exact_only: bool,
) -> Result<Shortlist> {
    let words = if exact_only {
        words::Words::default()
    } else {
        words::of(&r.content)
    };
    let sql = include_str!("duplicates.sql")
        .replace("{ELIGIBLE}", ELIGIBLE)
        .replace("{VISIBLE}", VISIBLE);
    // One row without a memory when nothing was found.
    let rows: Vec<(i64, Option<bool>, Option<Value>)> = sqlx::query_as(&sql)
        .bind(scope.tenant_id)
        .bind(scope.binding_id)
        .bind(&scope.sensitivities)
        .bind(&r.sensitivity)
        .bind(json!(r.applicability))
        .bind(&r.content)
        .bind(words.required)
        .bind(words.groups)
        .bind(exact_only)
        .fetch_all(db)
        .await?;
    Ok(Shortlist {
        snapshot: rows.first().ok_or(Error::NotFound)?.0,
        found: records(
            rows.into_iter()
                .filter_map(|(_, same, r)| Some((same?, r?))),
        )?,
    })
}

fn records(rows: impl IntoIterator<Item = (bool, Value)>) -> Result<Vec<Likely>> {
    rows.into_iter()
        .map(|(same, payload)| {
            Ok(Likely {
                same,
                record: serde_json::from_value(payload)?,
            })
        })
        .collect()
}

/// The project's snapshot, and whether `target` is among the first 200.
async fn ranked<'e>(
    db: impl sqlx::PgExecutor<'e>,
    scope: &Scope,
    r: &Record,
    target: Target,
) -> Result<Ranked> {
    let (snapshot, compared) = sqlx::query_as(&RANKED.replace("{ELIGIBLE}", ELIGIBLE))
        .bind(scope.tenant_id)
        .bind(scope.binding_id)
        .bind(&scope.sensitivities)
        .bind(&r.sensitivity)
        .bind(json!(r.applicability))
        .bind(&r.content)
        .bind(&target.id)
        .fetch_one(db)
        .await?;
    Ok(Ranked {
        target,
        snapshot,
        compared,
    })
}

fn duplicates(r: &Record, candidate: &Record, exact_only: bool) -> bool {
    if !formation::compatible(r, candidate)
        || !memory_duplicate_identifiers_match(&r.content, &candidate.content)
    {
        return false;
    }
    // Whitespace can carry code/procedure meaning; only identical
    // assertions may bypass correction judgment.
    formation::exact(r, candidate)
        || (!exact_only
            && reconcile::similarity(&r.content, &candidate.content)
                >= MEMORY_DUPLICATE_SIMILARITY_THRESHOLD)
}

fn target(record: &Record) -> Target {
    Target {
        id: record.id.clone(),
        revision: record.revision,
    }
}

impl ItemStore {
    /// The search takes long in some projects, so a save does it before it takes the
    /// project's lock. This decides nothing: under the lock the memories are read and
    /// checked again, and everything is asked again when the project has changed. Any
    /// error is left for then.
    pub(super) async fn search_before(&self, scope: &Scope, r: &Record) -> Option<Before> {
        let Shortlist { snapshot, found } =
            likely(self.context().pool(), scope, r, false).await.ok()?;
        let ranked = match found.iter().find(|c| duplicates(r, &c.record, false)) {
            Some(first) if !first.same => {
                ranked(self.context().pool(), scope, r, target(&first.record))
                    .await
                    .ok()
            }
            _ => None,
        };
        Some(Before {
            snapshot,
            shortlist: found.into_iter().map(|c| c.record.id).collect(),
            ranked,
        })
    }
}

impl Access {
    #[cfg(test)]
    pub(in crate::memory) async fn duplicate_target(
        &mut self,
        r: &Record,
    ) -> Result<Option<Target>> {
        self.duplicate_target_matching(r, false, None).await
    }
    /// `before` must be the answer for this very record.
    pub(super) async fn duplicate_target_after(
        &mut self,
        r: &Record,
        before: Option<Before>,
    ) -> Result<Option<Target>> {
        self.duplicate_target_matching(r, false, before).await
    }
    pub(in crate::memory) async fn exact_duplicate_target(
        &mut self,
        r: &Record,
    ) -> Result<Option<Target>> {
        self.duplicate_target_matching(r, true, None).await
    }
    async fn kept(&mut self, r: &Record, ids: &[String]) -> Result<Vec<Likely>> {
        let sql = KEPT
            .replace("{ELIGIBLE}", ELIGIBLE)
            .replace("{VISIBLE}", VISIBLE);
        let rows: Vec<(bool, Value)> = sqlx::query_as(&sql)
            .bind(self.scope.tenant_id)
            .bind(self.scope.binding_id)
            .bind(&self.scope.sensitivities)
            .bind(&r.sensitivity)
            .bind(json!(r.applicability))
            .bind(&r.content)
            .bind(ids)
            .fetch_all(&mut *self.tx)
            .await?;
        records(rows)
    }
    /// The first memory in the order of the ranking that says what `r` says.
    /// The number of statements does not depend on how many are similar.
    async fn duplicate_target_matching(
        &mut self,
        r: &Record,
        exact_only: bool,
        before: Option<Before>,
    ) -> Result<Option<Target>> {
        let (kept, before) = match before {
            Some(b) if b.snapshot == self.snapshot => (Some(b.shortlist), b.ranked),
            Some(b) => (None, b.ranked),
            None => (None, None),
        };
        let found = match kept {
            Some(ids) if ids.is_empty() => vec![],
            Some(ids) => self.kept(r, &ids).await?,
            None => {
                likely(&mut *self.tx, &self.scope, r, exact_only)
                    .await?
                    .found
            }
        };
        for candidate in &found {
            self.authorize_record(&candidate.record)?;
        }
        let Some(first) = found.iter().find(|c| duplicates(r, &c.record, exact_only)) else {
            return Ok(None);
        };
        // All candidates apply to the same business context as `r`.
        if let Applicability::BusinessContext { scope } = &first.record.applicability {
            match self.business_source(scope).await {
                Ok(_) => {}
                Err(Error::NotFound | Error::Denied) => return Ok(None),
                Err(error) => return Err(error),
            }
        }
        let target = target(&first.record);
        // The same text is always at the front of the ranking.
        if first.same {
            return Ok(Some(target));
        }
        let ranked = match before {
            Some(b)
                if b.snapshot == self.snapshot
                    && (&b.target.id, b.target.revision) == (&target.id, target.revision) =>
            {
                b
            }
            _ => ranked(&mut *self.tx, &self.scope, r, target).await?,
        };
        Ok(ranked.compared.then_some(ranked.target))
    }
}
