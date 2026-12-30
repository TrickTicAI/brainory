use super::*;
use registry::{Failure, Step};
/// EX-228: the most facts one run keeps (memory_consolidation_runs_fact_count_check;
/// decision ordinals stop at 9). The Writer alone returns at most this many.
const RUN_FACTS: usize = 10;
pub(super) struct Handler {
    pub service: Consolidation,
    pub reflection: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
enum Completed {
    Distilled {
        job: Uuid,
        snapshot: Box<source::Snapshot>,
        #[serde(default)]
        corrections: Vec<owner::Selection>,
        options: Options,
        facts: Vec<wire::Fact>,
        dropped: usize,
    },
    /// EX-228: the second source's facts, kept after the Writer's.
    Guided {
        job: Uuid,
        facts: Vec<wire::Fact>,
        dropped: usize,
    },
    /// EX-202: the votes for every fact of the run, from one Judge call
    /// (None where no vote is needed: narration or a direct handoff).
    Qualities {
        job: Uuid,
        qualities: Vec<Option<wire::Quality>>,
    },
    Judged {
        job: Uuid,
        ordinal: i32,
        fact: Box<wire::Fact>,
        quality: Option<wire::Quality>,
        embedding: Option<Box<embedding::Vector>>,
    },
}
#[async_trait::async_trait]
impl registry::Handler for Handler {
    async fn execute(&self, ctx: &Context, payload: &Value) -> std::result::Result<Step, Failure> {
        self.step(ctx, payload).await
    }
    async fn commit(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        result: &Value,
    ) -> jobs::Result<()> {
        let completed: Completed = serde_json::from_value(result.clone())?;
        if let Some(e) = &self.service.embedding {
            e.check(tx, r).await?;
        }
        match completed {
            Completed::Distilled {
                job,
                snapshot,
                corrections,
                options,
                facts,
                dropped,
            } => {
                let current = source::load(tx, r, &options, self.reflection).await?;
                if serde_json::to_value(&current)? != serde_json::to_value(&snapshot)? {
                    return Err(jobs::Error::Conflict);
                }
                if !self.reflection && !options.direct_handoff && options.binding_applicability {
                    owner::save(tx, r, &current, corrections).await?;
                }
                sqlx::query("INSERT INTO memory_consolidation_runs(job_id,tenant_id,binding_id,actor_id,reflection,reference,snapshot,options,facts,fact_count,dropped,lineages,incarnations,sensitivity,embedding_space) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)")
                    .bind(job).bind(r.scope.tenant_id).bind(r.scope.binding_id).bind(r.scope.actor_id).bind(self.reflection).bind(serde_json::to_value(r)?).bind(serde_json::to_value(&snapshot)?).bind(serde_json::to_value(&options)?).bind(serde_json::to_value(&facts)?).bind(facts.len() as i32).bind(dropped as i32)
                    .bind(r.sources.iter().map(|s|s.lineage).chain(snapshot.target_lineage).collect::<Vec<_>>()).bind(r.sources.iter().map(|s|s.incarnation).collect::<Vec<_>>()).bind(&snapshot.sensitivity).bind(json!(self.service.embedding.as_ref().map(|e|&e.space))).execute(&mut **tx).await?;
                if facts.is_empty() && !options.guidance {
                    let reason = if matches!(r.scope.scope_type.as_str(), "task" | "run") {
                        "task_scope_lane_retired"
                    } else {
                        "empty_distillation"
                    };
                    reconcile::decision(
                        tx,
                        r,
                        job,
                        -1,
                        "noop",
                        reason,
                        None,
                        None,
                        &json!({"policy":POLICY,"abstained":true}),
                        &[],
                    )
                    .await?;
                }
            }
            Completed::Guided {
                job,
                facts,
                dropped,
            } => {
                let (snapshot, options, written) = saved(
                    tx,
                    r,
                    job,
                    self.reflection,
                    self.service.embedding.as_ref().map(|e| &e.space),
                )
                .await?;
                let current = source::load(tx, r, &options, self.reflection).await?;
                if !options.guidance || json!(snapshot) != json!(current) {
                    return Err(jobs::Error::Conflict);
                }
                let all: Vec<&wire::Fact> = written.iter().chain(facts.iter()).collect();
                if all.len() > RUN_FACTS {
                    return Err(jobs::Error::Invalid);
                }
                let updated=sqlx::query("UPDATE memory_consolidation_runs SET facts=$2,fact_count=$3,dropped=LEAST(dropped+$4,32) WHERE job_id=$1 AND qualities IS NULL")
                    .bind(job).bind(serde_json::to_value(&all)?).bind(all.len() as i32).bind(dropped as i32).execute(&mut **tx).await?;
                if updated.rows_affected() != 1 {
                    return Err(jobs::Error::Conflict);
                }
                if all.is_empty() {
                    reconcile::decision(
                        tx,
                        r,
                        job,
                        -1,
                        "noop",
                        "empty_distillation",
                        None,
                        None,
                        &json!({"policy":POLICY,"abstained":true}),
                        &[],
                    )
                    .await?;
                }
            }
            Completed::Qualities { job, qualities } => {
                let (snapshot, options, facts) = saved(
                    tx,
                    r,
                    job,
                    self.reflection,
                    self.service.embedding.as_ref().map(|e| &e.space),
                )
                .await?;
                let current = source::load(tx, r, &options, self.reflection).await?;
                if qualities.len() != facts.len() || json!(snapshot) != json!(current) {
                    return Err(jobs::Error::Conflict);
                }
                let updated=sqlx::query("UPDATE memory_consolidation_runs SET qualities=$2 WHERE job_id=$1 AND qualities IS NULL")
                    .bind(job).bind(json!(qualities)).execute(&mut **tx).await?;
                if updated.rows_affected() != 1 {
                    return Err(jobs::Error::Conflict);
                }
            }
            Completed::Judged {
                job,
                ordinal,
                fact,
                quality,
                embedding,
            } => {
                let (snapshot, options, facts) = saved(
                    tx,
                    r,
                    job,
                    self.reflection,
                    self.service.embedding.as_ref().map(|e| &e.space),
                )
                .await?;
                if facts
                    .get(ordinal as usize)
                    .map(serde_json::to_value)
                    .transpose()?
                    != Some(serde_json::to_value(&fact)?)
                {
                    return Err(jobs::Error::Conflict);
                }
                let current = source::load(tx, r, &options, self.reflection).await?;
                if serde_json::to_value(&current)? != serde_json::to_value(&snapshot)? {
                    return Err(jobs::Error::Conflict);
                }
                if embedding.as_ref().map(|v| &v.space)
                    != self.service.embedding.as_ref().map(|e| &e.space)
                {
                    return Err(jobs::Error::Conflict);
                }
                reconcile::apply(
                    tx,
                    r,
                    job,
                    ordinal,
                    &snapshot,
                    &options,
                    &fact,
                    quality.as_ref(),
                    self.reflection,
                    embedding.as_deref(),
                )
                .await?;
            }
        }
        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1").bind(r.scope.binding_id).execute(&mut **tx).await?;
        Ok(())
    }
}
impl Handler {
    async fn step(&self, ctx: &Context, payload: &Value) -> std::result::Result<Step, Failure> {
        let options: Options =
            serde_json::from_value(payload.clone()).map_err(|_| Failure::Permanent)?;
        let r = ctx.reference();
        let mut a = self
            .service
            .store
            .access(&r.scope, &r.fence, "remember", false)
            .await
            .map_err(|e| failure(e.into()))?;
        a.learning().map_err(|e| failure(e.into()))?;
        let snapshot = source::load(&mut a.tx, r, &options, self.reflection)
            .await
            .map_err(failure)?;
        if let Some(e) = &self.service.embedding {
            e.check(&mut a.tx, r).await.map_err(failure)?;
        }
        let completed = if ctx.checkpoint() == 0 {
            a.commit().await.map_err(|e| failure(e.into()))?;
            // Retired task/run lanes retain source evidence without inference.
            let mut corrections = Vec::new();
            let (facts, dropped) = if matches!(r.scope.scope_type.as_str(), "task" | "run") {
                (vec![], 0)
            } else {
                let mut reply = ctx
                    .model(
                        self.service.distill.as_ref(),
                        "memory.distill",
                        &wire::prompt(&snapshot, self.reflection),
                    )
                    .await?;
                {
                    if let Some(value) = reply["output"]
                        .as_object_mut()
                        .and_then(|o| o.remove("owner_corrections"))
                    {
                        corrections =
                            serde_json::from_value(value).map_err(|_| Failure::Permanent)?;
                    }
                    let (mut facts, dropped) = wire::facts(reply).map_err(failure)?;
                    // One fact whose quoted evidence is not in the admitted
                    // source is dropped and counted. It never fails the run:
                    // that discarded every other fact of the session with it.
                    let returned = facts.len();
                    facts.retain_mut(|fact| formation::bind_sources(fact, &snapshot));
                    // An answer holds at most 32 facts, so at most 32 are dropped.
                    let dropped = (dropped + returned - facts.len()).min(32);
                    (facts, dropped)
                }
            };
            let done = facts.is_empty() && !options.guidance;
            return Ok(Step {
                done,
                result: serde_json::to_value(Completed::Distilled {
                    job: ctx.job_id(),
                    snapshot: Box::new(snapshot),
                    corrections,
                    options,
                    facts,
                    dropped,
                })
                .map_err(|_| Failure::Permanent)?,
            });
        } else {
            let (saved, _, facts) = saved(
                &mut a.tx,
                r,
                ctx.job_id(),
                self.reflection,
                self.service.embedding.as_ref().map(|e| &e.space),
            )
            .await
            .map_err(failure)?;
            if serde_json::to_value(&snapshot).map_err(|_| Failure::Permanent)?
                != serde_json::to_value(saved).map_err(|_| Failure::Permanent)?
            {
                return Err(Failure::Permanent);
            }
            // EX-228: with the second source, its step comes before the Judge.
            let guided = i64::from(options.guidance && !self.reflection);
            if guided == 1 && ctx.checkpoint() == 1 {
                a.commit().await.map_err(|e| failure(e.into()))?;
                let reply = ctx
                    .model(
                        self.service.quality.as_ref(),
                        "memory.distill_quality_judge",
                        &wire::guidance_prompt(&snapshot),
                    )
                    .await?;
                let (mut found, dropped) = wire::facts(reply).map_err(failure)?;
                let returned = found.len();
                found.retain_mut(|fact| formation::bind_sources(fact, &snapshot));
                for fact in &mut found {
                    if fact.tags.len() < 20 && !fact.tags.iter().any(|t| t == wire::GUIDANCE_TAG) {
                        fact.tags.push(wire::GUIDANCE_TAG.into());
                    }
                }
                // A run holds at most RUN_FACTS facts (a database check).
                // The Writer's come first; the second source fills the room
                // left, and what does not fit is dropped and counted.
                found.truncate(RUN_FACTS.saturating_sub(facts.len()));
                let dropped = (dropped + returned - found.len()).min(32);
                let done = facts.is_empty() && found.is_empty();
                (
                    Completed::Guided {
                        job: ctx.job_id(),
                        facts: found,
                        dropped,
                    },
                    done,
                )
            } else if ctx.checkpoint() == 1 + guided {
                // EX-202: one Judge call votes on every fact that needs a
                // vote (it was one call per fact).
                let judged: Vec<(usize, &wire::Fact)> = facts
                    .iter()
                    .enumerate()
                    .filter(|(_, fact)| {
                        snapshot.document() || !(wire::narration(fact) || options.direct_handoff)
                    })
                    .collect();
                let mut qualities: Vec<Option<wire::Quality>> = vec![None; facts.len()];
                let mut prompt = wire::quality_prompt(&snapshot, &judged, self.reflection);
                let offered = if !judged.is_empty()
                    && !self.reflection
                    && !snapshot.document()
                    && !options.direct_handoff
                    && options.supersedes.is_none()
                {
                    copies::offer(
                        &mut a.tx,
                        r,
                        &snapshot.applicability,
                        &snapshot.sensitivity,
                        &mut prompt,
                    )
                    .await
                    .map_err(failure)?
                } else {
                    Vec::new()
                };
                a.commit().await.map_err(|e| failure(e.into()))?;
                if !judged.is_empty() {
                    let reply = ctx
                        .model(
                            self.service.quality.as_ref(),
                            "memory.distill_quality_judge",
                            &prompt,
                        )
                        .await?;
                    let ordinals: Vec<usize> = judged.iter().map(|(ordinal, _)| *ordinal).collect();
                    for (index, (ordinal, mut quality)) in wire::qualities(reply, &ordinals)
                        .map_err(failure)?
                        .into_iter()
                        .enumerate()
                    {
                        quality.same_lesson = offered
                            .get(index)
                            .and_then(|options| copies::selected(&quality, options));
                        quality.changes_lesson = offered
                            .get(index)
                            .and_then(|options| copies::changed(&quality, options));
                        qualities[ordinal] = Some(quality);
                    }
                }
                (
                    Completed::Qualities {
                        job: ctx.job_id(),
                        qualities,
                    },
                    false,
                )
            } else {
                let ordinal =
                    i32::try_from(ctx.checkpoint() - 2 - guided).map_err(|_| Failure::Permanent)?;
                let fact = facts
                    .get(ordinal as usize)
                    .ok_or(Failure::Permanent)?
                    .clone();
                let qualities:Value=sqlx::query_scalar("SELECT qualities FROM memory_consolidation_runs WHERE job_id=$1 AND qualities IS NOT NULL").bind(ctx.job_id()).fetch_one(&mut *a.tx).await.map_err(|_|Failure::Permanent)?;
                let quality: Option<wire::Quality> = serde_json::from_value(
                    qualities
                        .get(ordinal as usize)
                        .ok_or(Failure::Permanent)?
                        .clone(),
                )
                .map_err(|_| Failure::Permanent)?;
                let embedding = if let Some(e) = &self.service.embedding {
                    e.ready(&mut a.tx, r, &snapshot).await.map_err(failure)?;
                    a.commit().await.map_err(|e| failure(e.into()))?;
                    Some(Box::new(e.encode(ctx, &fact).await?))
                } else {
                    a.commit().await.map_err(|e| failure(e.into()))?;
                    None
                };
                (
                    Completed::Judged {
                        job: ctx.job_id(),
                        ordinal,
                        fact: Box::new(fact),
                        quality,
                        embedding,
                    },
                    ordinal as usize + 1 == facts.len(),
                )
            }
        };
        Ok(Step {
            done: completed.1,
            result: serde_json::to_value(completed.0).map_err(|_| Failure::Permanent)?,
        })
    }
}
async fn saved(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    job: Uuid,
    reflection: bool,
    expected_space: Option<&memory_protocol::memory::providers::embeddings::VectorSpace>,
) -> jobs::Result<(source::Snapshot, Options, Vec<wire::Fact>)> {
    let row=sqlx::query("SELECT snapshot,options,facts,reference,embedding_space FROM memory_consolidation_runs WHERE job_id=$1 AND binding_id=$2 AND actor_id=$3 AND reflection=$4 AND snapshot IS NOT NULL FOR SHARE")
        .bind(job).bind(r.scope.binding_id).bind(r.scope.actor_id).bind(reflection).fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Denied)?;
    if row.try_get::<Value, _>("reference")? != serde_json::to_value(r)?
        || row.try_get::<Value, _>("embedding_space")? != json!(expected_space)
    {
        return Err(jobs::Error::Denied);
    }
    Ok((
        serde_json::from_value(row.try_get("snapshot")?)?,
        serde_json::from_value(row.try_get("options")?)?,
        serde_json::from_value(row.try_get("facts")?)?,
    ))
}
