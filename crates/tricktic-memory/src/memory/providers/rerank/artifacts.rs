use super::*;
use sha2::{Digest, Sha256};
impl Rerank {
    pub(super) async fn export_training(&self, a: &mut Access, r: ExportRequest) -> Result<Value> {
        if !a.scope.capabilities.iter().any(|c| c == "memory.export")
            || r.samples.is_empty()
            || r.samples.len() > 500
        {
            return Err(Error::Denied);
        }
        let mut pairs = std::collections::BTreeSet::new();
        let mut refs = Vec::new();
        let mut rows = Vec::new();
        let (mut with_query, mut positive, mut negative) = (0, 0, 0);
        for s in r.samples {
            if s.label_origin != "owner.explicit.v1"
                || s.purpose != "recall"
                || !s.weight.is_finite()
                || !(0.0..=1.0).contains(&s.weight)
                || s.recall_id.is_empty()
                || s.recall_id.len() > 128
                || !pairs.insert((s.recall_id.clone(), s.candidate_id.clone()))
                || s.query
                    .as_ref()
                    .is_some_and(|q| q.trim().is_empty() || q.len() > 4000)
            {
                return Err(Error::Invalid);
            }
            let label = match s.signal.as_str() {
                "positive" => 1.0,
                "mixed" => 0.5,
                "negative" => 0.0,
                "unknown" if s.weight == 0.0 => 0.0,
                _ => return Err(Error::Invalid),
            };
            let (record, sources) = source::hydrate(a, &s.candidate_id, &r.selection).await?;
            if s.query.is_some() && s.weight > 0.0 && s.signal != "unknown" {
                with_query += 1;
                if label >= 0.5 {
                    positive += 1;
                } else {
                    negative += 1;
                }
            }
            rows.push(json!({"query_available":s.query.is_some(),"query":s.query,"candidate_id":s.candidate_id,
                "candidate_text":source::text(&record),"candidate_revision":record.revision,"label":label,"weight":s.weight,
                "signal":s.signal,"recall_id":s.recall_id,"label_origin":s.label_origin,"purpose":s.purpose,
                "sources":sources,"applicability":record.applicability,"sensitivity":record.sensitivity}));
            refs.extend(sources);
        }
        refs.sort_by(|a, b| (&a.id, a.incarnation).cmp(&(&b.id, b.incarnation)));
        refs.dedup();
        let mut bytes = Vec::new();
        for row in &rows {
            bytes.extend(serde_json::to_vec(row)?);
            bytes.push(b'\n');
        }
        if bytes.len() > 2 * 1024 * 1024 {
            return Err(Error::Invalid);
        }
        let hash = hex::encode(Sha256::digest(&bytes));
        let id = Uuid::new_v4();
        let mut blockers = Vec::new();
        if with_query < 200 {
            blockers.push("At least 200 query-bearing weighted pairs are required.");
        }
        if positive < 2 || negative < 2 {
            blockers
                .push("Both useful and not-useful query-bearing classes need at least two pairs.");
        }
        let manifest = json!({"schema":"ade.rerank.training.v1","export_id":id,"dataset_sha256":hash,"rows":rows.len(),
            "query_bearing_pairs":with_query,"positive_or_mixed":positive,"negative":negative,
            "training_ready":blockers.is_empty(),"blockers":blockers,"sources":refs,"scope":a.scope,"fence":a.fence,
            "policy":"usefulness_first; implicit.v1, probe, internal and setup labels are ineligible",
            "query_gap":"Missing queries remain missing; do not invent or backfill them from item titles.",
            "copies":"Downloaded bundles must keep this manifest and obey later retirement fences."});
        let context = json!({"selection":r.selection,"sources":refs,"fence":a.fence});
        let lineages = refs.iter().map(|s| s.lineage).collect::<Vec<_>>();
        let incarnations = refs.iter().map(|s| s.incarnation).collect::<Vec<_>>();
        sqlx::query("INSERT INTO memory_rerank_exports(id,binding_id,actor_id,rows,manifest,context,dataset_sha256,lineages,incarnations) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
            .bind(id).bind(a.scope.binding_id).bind(a.scope.actor_id).bind(json!(rows)).bind(&manifest).bind(context).bind(&hash).bind(lineages).bind(incarnations).execute(&mut *a.tx).await?;
        Ok(
            json!({"id":id,"revision":1,"manifest":manifest,"message":"An explicitly reviewed training export was registered. No training or provider call was started."}),
        )
    }
    pub(super) async fn training(&self, a: &mut Access, id: Uuid) -> Result<Value> {
        let row=sqlx::query("SELECT rows,manifest,context FROM memory_rerank_exports WHERE id=$1 AND binding_id=$2 AND state='available'")
            .bind(id).bind(a.scope.binding_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        let context: Value = row
            .try_get::<Option<Value>, _>("context")?
            .ok_or(Error::Conflict)?;
        let old: Fence = serde_json::from_value(context["fence"].clone())?;
        if (old.permission_revision, old.deletion_watermark)
            != (a.fence.permission_revision, a.fence.deletion_watermark)
        {
            return Err(Error::Conflict);
        }
        source::verify(
            a,
            &serde_json::from_value::<Vec<SourceRef>>(context["sources"].clone())?,
            &serde_json::from_value(context["selection"].clone())?,
        )
        .await?;
        Ok(
            json!({"manifest":row.try_get::<Value,_>("manifest")?,"rows":row.try_get::<Value,_>("rows")?}),
        )
    }
    pub(super) async fn register_artifact(
        &self,
        a: &mut Access,
        r: ArtifactRequest,
    ) -> Result<Value> {
        if !hash(&r.weights_sha256)
            || r.model.provider != "tei-rerank"
            || r.model.model_revision != format!("sha256:{}", r.weights_sha256)
            || r.files.is_empty()
            || r.files.len() > 100
            || r.files.iter().any(|(p, h)| !file(p) || !hash(h))
            || digest(&serde_json::to_value(&r.files)?)? != r.weights_sha256
        {
            return Err(Error::Invalid);
        }
        let training = self.training(a, r.export_id).await?;
        if training["manifest"]["training_ready"] != true {
            return Err(Error::Unavailable);
        }
        self.providers
            .validate_rerank_model(a, Surface::LearnedRerank, &r.model)
            .await?;
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_rerank_artifacts(id,binding_id,export_id,model,weights_sha256,files,lineages,incarnations) SELECT $1,binding_id,id,$3,$4,$5,lineages,incarnations FROM memory_rerank_exports WHERE id=$2 AND binding_id=$6 AND state='available'")
            .bind(id).bind(r.export_id).bind(serde_json::to_value(r.model)?).bind(r.weights_sha256).bind(json!(r.files)).bind(a.scope.binding_id).execute(&mut *a.tx).await?;
        Ok(
            json!({"id":id,"revision":1,"state":"ready","message":"Offline artifact registered. Test serving and record paired A/B evidence before promotion."}),
        )
    }
    pub(super) async fn evaluate(&self, a: &mut Access, r: EvaluationRequest) -> Result<Value> {
        let export:Uuid=sqlx::query_scalar("SELECT export_id FROM memory_rerank_artifacts WHERE id=$1 AND binding_id=$2 AND state='ready'")
            .bind(r.artifact_id).bind(a.scope.binding_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        self.training(a, export).await?;
        let (_, incumbent) = self.providers.rerank_selection(a, Surface::Rerank).await?;
        if incumbent != r.incumbent {
            return Err(Error::Conflict);
        }
        let evidence = evaluation::compare(&r)?;
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_rerank_evaluations(id,binding_id,artifact_id,fixture_sha256,evidence,lineages,incarnations) SELECT $1,binding_id,id,$3,$4,lineages,incarnations FROM memory_rerank_artifacts WHERE id=$2 AND binding_id=$5")
            .bind(id).bind(r.artifact_id).bind(r.fixture_sha256).bind(&evidence).bind(a.scope.binding_id).execute(&mut *a.tx).await?;
        Ok(json!({"id":id,"revision":1,"evidence":evidence}))
    }
    pub(super) async fn promote(
        &self,
        a: &mut Access,
        expected: i64,
        r: PromoteRequest,
        rollback: bool,
    ) -> Result<Value> {
        let pointer:Option<(Option<Uuid>,Option<Uuid>,i64)>=sqlx::query_as("SELECT artifact_id,previous_artifact_id,revision FROM memory_rerank_serving WHERE binding_id=$1 FOR UPDATE")
            .bind(a.scope.binding_id).fetch_optional(&mut *a.tx).await?;
        let (active, previous, revision) = pointer.unwrap_or((None, None, 0));
        if revision != expected
            || rollback && previous != Some(r.artifact_id)
            || active == Some(r.artifact_id)
        {
            return Err(Error::Conflict);
        }
        let row=sqlx::query("SELECT a.export_id,a.model,e.evidence FROM memory_rerank_artifacts a JOIN memory_rerank_evaluations e ON e.artifact_id=a.id AND e.binding_id=a.binding_id WHERE a.id=$1 AND a.binding_id=$2 AND a.state='ready' AND e.id=$3 AND e.evidence IS NOT NULL")
            .bind(r.artifact_id).bind(a.scope.binding_id).bind(r.evaluation_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        self.training(a, row.try_get("export_id")?).await?;
        let evidence: Value = row.try_get("evidence")?;
        if evidence["promotable"] != true {
            return Err(Error::Denied);
        }
        let (_, incumbent) = self.providers.rerank_selection(a, Surface::Rerank).await?;
        if evidence["incumbent_model"] != serde_json::to_value(incumbent)? {
            return Err(Error::Conflict);
        }
        let model: Model = serde_json::from_value(row.try_get("model")?)?;
        self.providers
            .validate_rerank_model(a, Surface::LearnedRerank, &model)
            .await?;
        // Successful connection applies a standby assignment; only this explicit
        // evidence-bound operation changes the trained serving pointer.
        let assignment:Option<Value>=sqlx::query_scalar("SELECT active FROM memory_provider_assignments WHERE binding_id=$1 AND surface='memory.learned_rerank' AND active_health='ready' AND active_checked_at>clock_timestamp()-interval '15 minutes'")
            .bind(a.scope.binding_id).fetch_optional(&mut *a.tx).await?;
        if assignment != Some(json!({"state":"model","selection":model})) {
            return Err(Error::Conflict);
        }
        sqlx::query("INSERT INTO memory_rerank_serving(binding_id,artifact_id,previous_artifact_id,evaluation_id,revision) VALUES($1,$2,$3,$4,$5) ON CONFLICT(binding_id) DO UPDATE SET artifact_id=excluded.artifact_id,previous_artifact_id=excluded.previous_artifact_id,evaluation_id=excluded.evaluation_id,revision=excluded.revision")
            .bind(a.scope.binding_id).bind(r.artifact_id).bind(active).bind(r.evaluation_id).bind(revision+1).execute(&mut *a.tx).await?;
        Ok(
            json!({"revision":revision+1,"artifact_id":r.artifact_id,"previous_artifact_id":active,"evaluation_id":r.evaluation_id,
            "message":"The reviewed trained artifact is selected. An unavailable learned call falls back only through explicitly configured incumbent admission."}),
        )
    }
    pub(super) async fn retire(&self, a: &mut Access, id: Uuid, revision: i64) -> Result<Value> {
        let changed=sqlx::query("UPDATE memory_rerank_artifacts SET state='retired',reason='owner_retired',files=NULL,revision=revision+1 WHERE id=$1 AND binding_id=$2 AND revision=$3")
            .bind(id).bind(a.scope.binding_id).bind(revision).execute(&mut *a.tx).await?;
        if changed.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        sqlx::query("UPDATE memory_rerank_serving SET artifact_id=NULL,previous_artifact_id=NULL,evaluation_id=NULL,revision=revision+1 WHERE binding_id=$1 AND (artifact_id=$2 OR previous_artifact_id=$2)")
            .bind(a.scope.binding_id).bind(id).execute(&mut *a.tx).await?;
        sqlx::query("UPDATE memory_provider_usage SET response=NULL,request_mac=NULL,state=CASE WHEN state='succeeded' THEN state ELSE 'cancelled' END WHERE binding_id=$1 AND surface='memory.learned_rerank'")
            .bind(a.scope.binding_id).execute(&mut *a.tx).await?;
        Ok(
            json!({"id":id,"revision":revision+1,"state":"retired","message":"Serving is disabled. Row deletion does not untrain weights; owned offline bundles require their recorded cleanup disposition."}),
        )
    }
}
fn file(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 128
        && !p.starts_with('/')
        && p.split('/').all(|s| {
            !s.is_empty()
                && s != "."
                && s != ".."
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        })
}
