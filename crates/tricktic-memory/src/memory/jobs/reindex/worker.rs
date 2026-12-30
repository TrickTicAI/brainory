use super::super::{
    registry::{Failure, Handler, Step},
    Context,
};
use super::*;
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Completed {
    Backfill {
        job: Uuid,
        reindex: Uuid,
        ordinal: i64,
        space: VectorSpace,
        source_mac: String,
        vector: Vec<f64>,
    },
    Shadow {
        id: Uuid,
        phase: i32,
        space: VectorSpace,
        vector: Vec<f64>,
    },
}
fn failure(e: Error) -> Failure {
    match e {
        Error::Busy => Failure::Busy,
        Error::Unknown => Failure::Uncertain,
        Error::Unavailable | Error::Quota | Error::Contention(_) => Failure::Unavailable,
        _ => Failure::Permanent,
    }
}
fn commit_error(e: Error) -> super::super::Error {
    match e {
        Error::Denied => super::super::Error::Denied,
        Error::Conflict => super::super::Error::Conflict,
        _ => super::super::Error::Unavailable,
    }
}
#[async_trait::async_trait]
impl Handler for Reindex {
    async fn execute(&self, ctx: &Context, payload: &Value) -> std::result::Result<Step, Failure> {
        self.execute_step(ctx, payload).await.map_err(failure)
    }
    async fn commit(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        reference: &Reference,
        result: &Value,
    ) -> super::super::Result<()> {
        self.commit_step(tx, reference, result)
            .await
            .map_err(commit_error)
    }
    async fn tick(&self) -> usize {
        // EX-270: a failed tick is logged by kind; it used to vanish silently.
        let continuous = self.advance_continuous().await.unwrap_or_else(|error| {
            if error != Error::Unavailable || self.enabled {
                tracing::warn!(target: "memory_embedding_continuous", %error, "continuous index tick failed");
            }
            0
        });
        continuous + self.advance_accounts().await.unwrap_or(0)
    }
}
impl Reindex {
    async fn execute_step(&self, ctx: &Context, payload: &Value) -> Result<Step> {
        let task: queue::Task = serde_json::from_value(payload.clone())?;
        let reference = ctx.reference();
        let mut a = self
            .access(&reference.scope, &reference.fence, false)
            .await?;
        let (space, input, completed) = match task {
            queue::Task::Backfill {
                reindex_id,
                ordinal,
                space_id,
            } => {
                if ctx.checkpoint() != 0 {
                    return Err(Error::Conflict);
                }
                let row=sqlx::query("SELECT w.source,r.selection,r.reference,r.continuous FROM memory_embedding_work w JOIN memory_embedding_reindexes r ON r.id=w.reindex_id WHERE w.reindex_id=$1 AND w.ordinal=$2 AND w.job_id=$3 AND w.state='queued' AND r.state='running' AND r.space_id=$4 AND r.binding_id=$5 AND r.actor_id=$6 AND (NOT r.continuous OR EXISTS(SELECT 1 FROM memory_embedding_reads p JOIN memory_embedding_pending q ON q.binding_id=p.binding_id WHERE p.binding_id=r.binding_id AND p.space_id=r.space_id AND q.reindex_id=r.id AND q.state='queued'))")
                    .bind(reindex_id).bind(ordinal).bind(ctx.job_id()).bind(space_id).bind(reference.scope.binding_id).bind(reference.scope.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::Conflict)?;
                if row.try_get::<bool, _>("continuous")? && a.learning().is_err() {
                    return Err(Error::Denied);
                }
                let base: Reference = serde_json::from_value(
                    row.try_get::<Option<Value>, _>("reference")?
                        .ok_or(Error::Conflict)?,
                )?;
                if base.scope != reference.scope
                    || base.fence != reference.fence
                    || base.egress_revision != reference.egress_revision
                {
                    return Err(Error::Conflict);
                }
                let source: source::Source = serde_json::from_value(
                    row.try_get::<Option<Value>, _>("source")?
                        .ok_or(Error::Conflict)?,
                )?;
                if source.refs != reference.sources {
                    return Err(Error::Conflict);
                }
                let selection: Selection = serde_json::from_value(
                    row.try_get::<Option<Value>, _>("selection")?
                        .ok_or(Error::Conflict)?,
                )?;
                let record = source::one(&mut a, &source, &selection).await?;
                let space = self.space(&mut a, space_id).await?;
                let input = json!({"texts":[source::text(&record)],"purpose":"document","dimensions":space.encoding.dimensions});
                let completed = Completed::Backfill {
                    job: ctx.job_id(),
                    reindex: reindex_id,
                    ordinal,
                    space: space.clone(),
                    source_mac: mac(a.secret, &serde_json::to_value(&source)?)?,
                    vector: vec![],
                };
                (space, input, completed)
            }
            queue::Task::Shadow { shadow_id } => {
                let row=sqlx::query("SELECT phase,old_space,target_space,query,reference FROM memory_embedding_shadows WHERE id=$1 AND binding_id=$2 AND actor_id=$3 AND job_id=$4 AND phase<2 AND query IS NOT NULL")
                    .bind(shadow_id).bind(reference.scope.binding_id).bind(reference.scope.actor_id).bind(ctx.job_id()).fetch_optional(&mut *a.tx).await?.ok_or(Error::Conflict)?;
                let phase: i32 = row.try_get("phase")?;
                if i64::from(phase) != ctx.checkpoint()
                    || row.try_get::<Option<Value>, _>("reference")?.as_ref()
                        != Some(&serde_json::to_value(reference)?)
                {
                    return Err(Error::Conflict);
                }
                let space = self
                    .space(
                        &mut a,
                        if phase == 0 {
                            row.try_get("old_space")?
                        } else {
                            row.try_get("target_space")?
                        },
                    )
                    .await?;
                let input = json!({"texts":[row.try_get::<String,_>("query")?],"purpose":"query","dimensions":space.encoding.dimensions});
                let completed = Completed::Shadow {
                    id: shadow_id,
                    phase,
                    space: space.clone(),
                    vector: vec![],
                };
                (space, input, completed)
            }
        };
        a.commit().await?;
        let model = self
            .providers
            .bind_embedding_space(&reference.scope, &reference.fence, space.id)
            .await?;
        let value = ctx
            .model(model.as_ref(), "memory.embedding", &input)
            .await
            .map_err(|f| match f {
                Failure::Busy => Error::Busy,
                Failure::Transient | Failure::Unavailable | Failure::Timeout => Error::Unavailable,
                _ => Error::Unknown,
            })?;
        let mut encoded: Encoded = serde_json::from_value(value)?;
        if encoded.space != space.assignment.space.as_deref().ok_or(Error::Invalid)?
            || encoded.vectors.len() != 1
        {
            return Err(Error::Invalid);
        }
        let mut vector = encoded.vectors.pop().ok_or(Error::Invalid)?;
        embeddings::space::vector(&mut vector, space.encoding.dimensions)?;
        let completed = match completed {
            Completed::Backfill {
                job,
                reindex,
                ordinal,
                space,
                source_mac,
                ..
            } => Completed::Backfill {
                job,
                reindex,
                ordinal,
                space,
                source_mac,
                vector,
            },
            Completed::Shadow {
                id, phase, space, ..
            } => Completed::Shadow {
                id,
                phase,
                space,
                vector,
            },
        };
        let done = !matches!(completed, Completed::Shadow { phase: 0, .. });
        Ok(Step {
            done,
            result: serde_json::to_value(completed)?,
        })
    }
    async fn commit_step(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        reference: &Reference,
        result: &Value,
    ) -> Result<()> {
        match serde_json::from_value::<Completed>(result.clone())? {
            Completed::Backfill {
                job,
                reindex,
                ordinal,
                space,
                source_mac,
                vector,
            } => {
                let row=sqlx::query("SELECT r.reference,w.source FROM memory_embedding_reindexes r JOIN memory_embedding_work w ON w.reindex_id=r.id WHERE r.id=$1 AND r.binding_id=$2 AND r.actor_id=$3 AND r.state='running' AND r.space_id=$4 AND w.ordinal=$5 AND w.job_id=$6 AND w.state='queued' FOR UPDATE OF r,w")
                    .bind(reindex).bind(reference.scope.binding_id).bind(reference.scope.actor_id).bind(space.id).bind(ordinal).bind(job).fetch_optional(&mut **tx).await?.ok_or(Error::Conflict)?;
                let source_value: Value = row
                    .try_get::<Option<Value>, _>("source")?
                    .ok_or(Error::Conflict)?;
                let secret: Uuid = sqlx::query_scalar(
                    "SELECT idempotency_secret FROM memory_item_store_state WHERE binding_id=$1",
                )
                .bind(reference.scope.binding_id)
                .fetch_one(&mut **tx)
                .await?;
                let source: source::Source = serde_json::from_value(source_value.clone())?;
                if mac(secret, &source_value)? != source_mac || source.refs != reference.sources {
                    return Err(Error::Conflict);
                }
                let current: bool = sqlx::query_scalar("SELECT NOT r.continuous OR EXISTS(SELECT 1 FROM memory_embedding_reads p JOIN memory_embedding_pending q ON q.binding_id=p.binding_id WHERE p.binding_id=r.binding_id AND p.space_id=r.space_id AND q.reindex_id=r.id AND q.state='queued') FROM memory_embedding_reindexes r WHERE r.id=$1")
                    .bind(reindex).fetch_one(&mut **tx).await?;
                if !current {
                    return Err(Error::Conflict);
                }
                validate_space(tx, reference, &space).await?;
                lifecycle::vector(tx, reference, &space, &source, &vector).await?;
                sqlx::query("UPDATE memory_embedding_work SET state='indexed' WHERE reindex_id=$1 AND ordinal=$2").bind(reindex).bind(ordinal).execute(&mut **tx).await?;
                sqlx::query(
                    "UPDATE memory_embedding_reindexes SET revision=revision+1 WHERE id=$1",
                )
                .bind(reindex)
                .execute(&mut **tx)
                .await?;
                let base: Reference = serde_json::from_value(
                    row.try_get::<Option<Value>, _>("reference")?
                        .ok_or(Error::Conflict)?,
                )?;
                queue::schedule(tx, &base, reindex, Some(job)).await?;
                sqlx::query("UPDATE memory_embedding_pending SET state='indexed',reason=NULL,indexed_at=clock_timestamp(),checked_at=clock_timestamp(),available_at=clock_timestamp()+interval '10 minutes' WHERE reindex_id=$1")
                    .bind(reindex).execute(&mut **tx).await?;
            }
            Completed::Shadow {
                id,
                phase,
                space,
                vector,
            } => {
                validate_space(tx, reference, &space).await?;
                self.commit_shadow(tx, reference, id, phase, &space, &vector)
                    .await?;
            }
        }
        Ok(())
    }
}
async fn validate_space(
    tx: &mut Transaction<'static, Postgres>,
    reference: &Reference,
    space: &VectorSpace,
) -> Result<()> {
    let stored:Option<(i64,Value,Value)>=sqlx::query_as("SELECT assignment_revision,assignment,model_space FROM memory_embedding_spaces WHERE id=$1 AND binding_id=$2 AND state<>'retired' FOR SHARE")
        .bind(space.id).bind(reference.scope.binding_id).fetch_optional(&mut **tx).await?;
    if stored
        != Some((
            space.assignment_revision,
            serde_json::to_value(&space.assignment)?,
            serde_json::to_value(&space.encoding)?,
        ))
        || embeddings::space::validate(&space.assignment, space.assignment_revision)?
            != space.encoding
    {
        return Err(Error::Conflict);
    }
    Ok(())
}
