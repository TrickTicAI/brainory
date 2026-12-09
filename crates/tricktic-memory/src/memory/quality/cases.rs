use super::*;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub source_receipt: Uuid,
    pub query: Recall,
    pub expected_ids: Vec<String>,
    pub expected_abstention: bool,
    pub reviewed: bool,
    pub review_note: String,
}
impl Quality {
    pub async fn save_case(
        &self,
        s: &Scope,
        f: &Fence,
        id: Option<Uuid>,
        revision: i64,
        c: Case,
    ) -> Result<Value> {
        self.save_case_with_key(s, f, &Uuid::new_v4().to_string(), id, revision, c)
            .await
    }
    #[allow(clippy::too_many_arguments)] // Exact case revision and transport retry identity.
    pub async fn save_case_with_key(
        &self,
        s: &Scope,
        f: &Fence,
        key: &str,
        id: Option<Uuid>,
        revision: i64,
        c: Case,
    ) -> Result<Value> {
        if !c.reviewed
            || c.review_note.trim().is_empty()
            || c.review_note.len() > 2000
            || c.query.query.trim().is_empty()
            || c.query.query.len() > 4000
            || c.expected_ids.len() > 50
            || c.expected_abstention != c.expected_ids.is_empty()
            || crate::memory::domain::raw_secret_signal(&c.query.query).is_some()
            || crate::memory::domain::raw_secret_signal(&c.review_note).is_some()
        {
            return Err(Error::Invalid);
        }
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_cases", true)
            .await?;
        let digest =
            a.request_mac(&json!({"operation":"save_case","id":id,"revision":revision,"case":c}))?;
        if let Some(saved) = a.replay_effect(key, &digest).await? {
            a.commit().await?;
            return Ok(saved);
        }
        let (snapshot,selection):(Value,Value)=sqlx::query_as("SELECT snapshot,selection FROM memory_retrieval_receipts WHERE id=$1 AND binding_id=$2 AND purpose='recall' AND NOT invalidated AND snapshot IS NOT NULL")
   .bind(c.source_receipt).bind(s.binding_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        let mut snapshot: Snapshot = serde_json::from_value(snapshot)?;
        if !snapshot_visible(&snapshot, s) || snapshot.policy != *f {
            return Err(Error::Conflict);
        }
        let mut source_ids = c.expected_ids.clone();
        source_ids.extend(
            selection
                .as_array()
                .ok_or(Error::Invalid)?
                .iter()
                .filter_map(|v| v["id"].as_str().map(str::to_owned)),
        );
        source_ids.sort();
        source_ids.dedup();
        for id in &source_ids {
            a.authorize_evidence_source(id).await?;
        }
        let case_id = id.unwrap_or_else(Uuid::new_v4);
        let current: Option<i64> = sqlx::query_scalar(
            "SELECT max(revision) FROM memory_quality_cases WHERE id=$1 AND binding_id=$2",
        )
        .bind(case_id)
        .bind(s.binding_id)
        .fetch_one(&mut *a.tx)
        .await?;
        if current.unwrap_or(0) != revision || id.is_none() && revision != 0 {
            return Err(Error::Conflict);
        }
        // Redacted query is independently reviewed; provenance records its digest.
        snapshot.query_digest = crate::memory::retrieval::replay::query_digest(&c.query)?;
        sqlx::query("INSERT INTO memory_quality_cases(id,revision,binding_id,actor_id,source_receipt,query,snapshot,expected_ids,expected_abstention,source_ids,review_note) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
   .bind(case_id).bind(revision+1).bind(s.binding_id).bind(s.actor_id).bind(c.source_receipt).bind(json!(c.query)).bind(json!(snapshot)).bind(c.expected_ids).bind(c.expected_abstention).bind(&source_ids).bind(c.review_note).execute(&mut *a.tx).await?;
        let saved = a
            .save_effect(
                key,
                &digest,
                source_ids,
                json!({"id":case_id,"revision":revision+1,"reviewed":true}),
            )
            .await?;
        a.commit().await?;
        Ok(saved)
    }
    pub async fn cases(&self, s: &Scope, f: &Fence) -> Result<Value> {
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_cases", false)
            .await?;
        let rows:Vec<(Value,Value,Vec<String>)>=sqlx::query_as("SELECT DISTINCT ON (id) jsonb_build_object('id',id,'revision',revision,'query',query,'expected_ids',expected_ids,'expected_abstention',expected_abstention,'review_note',review_note,'created_at',created_at),snapshot,source_ids FROM memory_quality_cases WHERE binding_id=$1 AND query IS NOT NULL ORDER BY id,revision DESC LIMIT 100")
            .bind(s.binding_id).fetch_all(&mut *a.tx).await?;
        let mut values = Vec::new();
        for (value, snapshot, ids) in rows {
            let snapshot: Snapshot = serde_json::from_value(snapshot)?;
            if !snapshot_visible(&snapshot, s) {
                continue;
            }
            for id in ids {
                a.authorize_evidence_source(&id).await?;
            }
            values.push(value);
        }
        a.commit().await?;
        Ok(json!({"cases":values}))
    }
    pub async fn replay_case(
        &self,
        s: &Scope,
        f: &Fence,
        id: Uuid,
        revision: i64,
        approximate: bool,
    ) -> Result<Value> {
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_cases", false)
            .await?;
        let row=sqlx::query("SELECT query,snapshot,expected_ids,expected_abstention,source_ids FROM memory_quality_cases WHERE id=$1 AND revision=$2 AND binding_id=$3 AND query IS NOT NULL")
   .bind(id).bind(revision).bind(s.binding_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        for id in row.try_get::<Vec<String>, _>("source_ids")? {
            a.authorize_evidence_source(&id).await?;
        }
        let query: Recall = serde_json::from_value(row.try_get("query")?)?;
        let snapshot: Snapshot = serde_json::from_value(row.try_get("snapshot")?)?;
        let expected: Vec<String> = row.try_get("expected_ids")?;
        let abstain: bool = row.try_get("expected_abstention")?;
        // EX-67: recorded as running first, so it can be inspected and
        // cancelled while retrieval runs.
        let replay = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_quality_case_replays(id,case_id,case_revision,status,actor_id,accept_approximate) VALUES($1,$2,$3,'running',$4,$5)")
            .bind(replay).bind(id).bind(revision).bind(s.actor_id).bind(approximate).execute(&mut *a.tx).await?;
        a.commit().await?;
        let started = std::time::Instant::now();
        let result = self
            .retrieval
            .replay(s, f, query, &snapshot, approximate)
            .await;
        let latency = i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX);
        let (status, report) = match result {
            Ok(v) => {
                let ids = returned_ids(&v)?;
                (
                    "completed",
                    json!({"status":"completed","replay_fidelity":v["replay_fidelity"],"passed":if abstain{ids.is_empty()}else{expected.iter().all(|id|ids.contains(id))},"returned":ids.len(),"retrieval_only":true}),
                )
            }
            Err(Error::Unavailable | Error::Expired | Error::Conflict) => (
                "unavailable",
                json!({"status":"unavailable","retrieval_only":true}),
            ),
            Err(e) => {
                self.finish_replay(s, f, replay, "unavailable", None, latency)
                    .await?;
                return Err(e);
            }
        };
        let (live, finished) = self
            .finish_replay(s, f, replay, status, Some(&report), latency)
            .await?;
        // A late erasure cannot retain a replay artifact for the erased case.
        if !live {
            return Err(Error::NotFound);
        }
        let mut report = if finished {
            report
        } else {
            json!({"status":"cancelled","retrieval_only":true})
        };
        report["id"] = json!(replay);
        report["revision"] = json!(2);
        Ok(report)
    }
    /// Close a running replay unless it was cancelled meanwhile. Returns
    /// whether its case still exists (an erased case keeps no report) and
    /// whether this call closed it.
    pub(in crate::memory) async fn finish_replay(
        &self,
        s: &Scope,
        f: &Fence,
        replay: Uuid,
        status: &str,
        report: Option<&Value>,
        latency: i32,
    ) -> Result<(bool, bool)> {
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_cases", false)
            .await?;
        let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_quality_case_replays x JOIN memory_quality_cases c ON c.id=x.case_id AND c.revision=x.case_revision WHERE x.id=$1 AND c.binding_id=$2 AND c.query IS NOT NULL)").bind(replay).bind(s.binding_id).fetch_one(&mut *a.tx).await?;
        let (status, report) = if live {
            (status, report)
        } else {
            ("unavailable", None)
        };
        let closed = sqlx::query("UPDATE memory_quality_case_replays SET status=$2,report=$3,latency_ms=$4,finished_at=clock_timestamp(),revision=revision+1 WHERE id=$1 AND status='running'")
            .bind(replay).bind(status).bind(report).bind(latency).execute(&mut *a.tx).await?;
        a.commit().await?;
        Ok((live, closed.rows_affected() == 1))
    }
    /// `GET /recall-replays/{id}`: a replay's status and report, without the
    /// recalled content. A running replay older than the replay bound plus a
    /// margin was interrupted and is reported unavailable.
    pub async fn replay_status(&self, s: &Scope, f: &Fence, replay: Uuid) -> Result<Value> {
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_cases", false)
            .await?;
        let row = sqlx::query("SELECT x.*,x.created_at<clock_timestamp()-interval '2 minutes' AS interrupted FROM memory_quality_case_replays x JOIN memory_quality_cases c ON c.id=x.case_id AND c.revision=x.case_revision WHERE x.id=$1 AND c.binding_id=$2")
            .bind(replay).bind(s.binding_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        a.commit().await?;
        replay_view(&row)
    }
    /// `POST /recall-replays/{id}/cancel`: stop a running replay. Its result,
    /// if retrieval still finishes, is discarded.
    pub async fn cancel_replay(
        &self,
        s: &Scope,
        f: &Fence,
        replay: Uuid,
        revision: i64,
    ) -> Result<Value> {
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_cases", true)
            .await?;
        let row = sqlx::query("UPDATE memory_quality_case_replays x SET status='cancelled',revision=x.revision+1,finished_at=clock_timestamp() FROM memory_quality_cases c WHERE c.id=x.case_id AND c.revision=x.case_revision AND x.id=$1 AND c.binding_id=$2 AND x.status='running' AND x.revision=$3 RETURNING x.*,false AS interrupted")
            .bind(replay).bind(s.binding_id).bind(revision).fetch_optional(&mut *a.tx).await?;
        let Some(row) = row else {
            let known: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_quality_case_replays x JOIN memory_quality_cases c ON c.id=x.case_id AND c.revision=x.case_revision WHERE x.id=$1 AND c.binding_id=$2)")
                .bind(replay).bind(s.binding_id).fetch_one(&mut *a.tx).await?;
            return Err(if known {
                Error::Conflict
            } else {
                Error::NotFound
            });
        };
        a.commit().await?;
        replay_view(&row)
    }
}

/// The replay shape the Recall lab reads. Cost is always zero: a replay is
/// retrieval only and makes no paid call.
fn replay_view(row: &sqlx::postgres::PgRow) -> Result<Value> {
    let mut status: String = row.try_get("status")?;
    let report: Option<Value> = row.try_get("report")?;
    let mut reason = None;
    if status == "running" && row.try_get::<bool, _>("interrupted")? {
        status = "unavailable".into();
        reason = Some("Replay was interrupted before it finished.");
    }
    let fidelity = match (
        status.as_str(),
        report.as_ref().map(|r| &r["replay_fidelity"]),
    ) {
        ("completed", Some(Value::String(f))) if f == "exact" || f == "approximate" => f.clone(),
        _ => "unavailable".into(),
    };
    let reason = reason.or(match status.as_str() {
        "running" => Some("Replay is running."),
        "cancelled" => Some("Replay was cancelled; its result is discarded."),
        "unavailable" if report.is_none() => Some("Replay evidence is unavailable or was erased."),
        "unavailable" => Some("The recorded snapshot can no longer be replayed."),
        _ if report.is_none() => Some("Replay evidence was erased."),
        _ => None,
    });
    let format = |t: Option<time::OffsetDateTime>| t.map(crate::memory::store::items::formatted);
    Ok(json!({
        "id": row.try_get::<Uuid, _>("id")?,
        "revision": row.try_get::<i64, _>("revision")?,
        "case_id": row.try_get::<Uuid, _>("case_id")?,
        "case_revision": row.try_get::<i64, _>("case_revision")?,
        "status": status,
        "fidelity": fidelity,
        "substitutions": [],
        "reason": reason,
        "passed": report.as_ref().and_then(|r| r["passed"].as_bool()),
        "returned": report.as_ref().and_then(|r| r["returned"].as_u64()),
        "latency_ms": row.try_get::<Option<i32>, _>("latency_ms")?,
        "cost": {"status": "none", "amount": 0, "currency": "USD"},
        "accept_approximate": row.try_get::<bool, _>("accept_approximate")?,
        "started_at": format(Some(row.try_get("created_at")?)),
        "finished_at": format(row.try_get("finished_at")?),
        "retrieval_only": true,
        "allowed_actions": if status == "running" { json!(["cancel"]) } else { json!([]) },
    }))
}

fn snapshot_visible(snapshot: &Snapshot, scope: &Scope) -> bool {
    let before = &snapshot.scope;
    before.tenant_id == scope.tenant_id
        && before.binding_id == scope.binding_id
        && before.authority_id == scope.authority_id
        && before.authority_epoch == scope.authority_epoch
        && before.repository_id == scope.repository_id
        && before
            .sensitivities
            .iter()
            .all(|s| scope.sensitivities.contains(s))
}
impl Quality {
    /// Explicit current-corpus regression; never advertises historical fidelity.
    /// Original receipt/snapshot remain immutable evidence for the exact replay.
    pub async fn current_case(
        &self,
        s: &Scope,
        f: &Fence,
        id: Uuid,
        revision: i64,
    ) -> Result<Value> {
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_cases", false)
            .await?;
        let row=sqlx::query("SELECT query,snapshot,expected_ids,expected_abstention,source_ids FROM memory_quality_cases WHERE binding_id=$1 AND id=$2 AND revision=$3 AND query IS NOT NULL")
            .bind(s.binding_id).bind(id).bind(revision).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        let snapshot: Snapshot = serde_json::from_value(row.try_get("snapshot")?)?;
        if !snapshot_visible(&snapshot, s) {
            return Err(Error::Denied);
        }
        for item in row.try_get::<Vec<String>, _>("source_ids")? {
            a.authorize_evidence_source(&item).await?;
        }
        let mut query: Recall = serde_json::from_value(row.try_get("query")?)?;
        let expected: Vec<String> = row.try_get("expected_ids")?;
        let abstain: bool = row.try_get("expected_abstention")?;
        query.as_of = None;
        query.valid_at = None;
        query.allowed_sensitivities = snapshot.scope.sensitivities;
        a.commit().await?;
        let hook = query.automatic;
        let result = self
            .retrieval
            .recall_for(s, f, query, hook, Purpose::RecallTest)
            .await?;
        let ids = returned_ids(&result)?;
        let report = json!({"status":"completed","replay_fidelity":"current_corpus","passed":if abstain{ids.is_empty()}else{expected.iter().all(|id|ids.contains(id))},"returned":ids.len(),"retrieval_only":true});
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_cases", false)
            .await?;
        let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_quality_cases WHERE id=$1 AND revision=$2 AND binding_id=$3 AND query IS NOT NULL)").bind(id).bind(revision).bind(s.binding_id).fetch_one(&mut *a.tx).await?;
        if !live {
            return Err(Error::NotFound);
        }
        sqlx::query("INSERT INTO memory_quality_case_replays(id,case_id,case_revision,report) VALUES($1,$2,$3,$4)").bind(Uuid::new_v4()).bind(id).bind(revision).bind(&report).execute(&mut *a.tx).await?;
        a.commit().await?;
        Ok(report)
    }
}

fn returned_ids(result: &Value) -> Result<Vec<String>> {
    result["items"]
        .as_array()
        .ok_or(Error::Invalid)?
        .iter()
        .map(|item| item["id"].as_str().map(str::to_owned).ok_or(Error::Invalid))
        .collect()
}
