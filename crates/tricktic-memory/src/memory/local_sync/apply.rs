use super::*;
use crate::memory::store::items::{formatted, Confirmation};
use time::OffsetDateTime;

impl LocalSync {
    pub(super) async fn check(
        &self,
        a: &mut Access,
        input: &Input,
        review: bool,
    ) -> Result<sqlx::postgres::PgRow> {
        a.learning()?;
        if let Some(file) = &input.file {
            valid_file(file)?;
        }
        if let Some(d) = &input.dedupe {
            valid_dedupe(d)?;
        }
        let ad=sqlx::query("SELECT * FROM memory_local_admissions WHERE id=$1 AND actor_id=$2 AND NOT revoked AND expires_at>clock_timestamp() FOR UPDATE")
            .bind(input.admission_id).bind(a.scope.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::Expired)?;
        if ad.try_get::<Value, _>("fence")? != serde_json::to_value(&a.fence)?
            || ad.try_get::<bool, _>("reviewed")? != review
        {
            return Err(Error::Denied);
        }
        a.constrain_deadline(ad.try_get("expires_at")?);
        let src=sqlx::query("SELECT * FROM memory_local_sources WHERE id=$1 AND binding_id=$2 AND NOT erased FOR UPDATE")
            .bind(ad.try_get::<Uuid,_>("source_id")?).bind(a.scope.binding_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        let r = root(
            a,
            src.try_get("root_id")?,
            a.scope.actor_kind == ActorKind::Owner,
        )
        .await?;
        if ad.try_get::<Value, _>("observation")? != r.try_get::<Value, _>("observation")?
            || !review && src.try_get::<bool, _>("requires_review")?
            || excluded(a, &r, &src.try_get::<String, _>("path")?).await?
        {
            return Err(Error::Denied);
        }
        if input.file.as_ref().is_some_and(|f| f.memory_type == "user")
            && !(src.try_get::<bool, _>("user_opt_in")?
                || review && input.include_user && a.scope.actor_kind == ActorKind::Owner)
        {
            return Err(Error::Denied);
        }
        let erased:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=$2 OR source_incarnation=$3))")
            .bind(a.scope.tenant_id).bind(src.try_get::<Uuid,_>("lineage")?).bind(src.try_get::<Uuid,_>("incarnation")?).fetch_one(&mut *a.tx).await?;
        if erased {
            return Err(Error::Denied);
        }
        Ok(src)
    }
    pub(super) async fn disposition(
        &self,
        a: &mut Access,
        src: &sqlx::postgres::PgRow,
        input: &Input,
    ) -> Result<&'static str> {
        let id: Option<String> = src.try_get("item_id")?;
        let Some(id) = id else {
            return Ok(if input.file.is_some() {
                "created"
            } else {
                "unchanged"
            });
        };
        let stored = a.stored(&id).await?;
        let before = a.hydrate(stored).await?.record;
        if before.lineage_id != src.try_get::<Uuid, _>("lineage")?
            || before.metadata["local_sync"]["source_id"] != json!(src.try_get::<Uuid, _>("id")?)
        {
            return Err(Error::Denied);
        }
        match &input.file {
            None => Ok(if before.status == "active" {
                "archived"
            } else {
                "unchanged"
            }),
            Some(f) => {
                let fingerprint = format!("sha256:{}", f.source_sha256);
                let kind = if matches!(f.memory_type.as_str(), "project" | "reference") {
                    "semantic"
                } else {
                    "note"
                };
                Ok(
                    if before.status == "active"
                        && src.try_get::<Option<String>, _>("fingerprint")?.as_deref()
                            == Some(&fingerprint)
                        && before.content == f.content
                        && before.title == f.title
                        && before.summary == f.summary
                        && before.kind == kind
                        && before.metadata["local_sync"]["memory_type"] == json!(f.memory_type)
                        && (!["project", "reference", "feedback", "user"]
                            .contains(&f.memory_type.as_str())
                            || before
                                .tags
                                .as_array()
                                .is_some_and(|tags| tags.contains(&json!(f.memory_type))))
                    {
                        "unchanged"
                    } else {
                        "corrected"
                    },
                )
            }
        }
    }
    /// The exact source/twin mutation and receipt commit atomically. An owner
    /// preview is consumed only for its exact current source, bytes and policy.
    pub async fn apply(
        &self,
        s: &Scope,
        f: &Fence,
        key: &str,
        input: Input,
        confirmation: Option<Confirmation>,
    ) -> Result<Receipt> {
        if key.is_empty()
            || key.len() > 128
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        {
            return Err(Error::Invalid);
        }
        let review = confirmation.is_some();
        if review && s.actor_kind != ActorKind::Owner {
            return Err(Error::Denied);
        }
        let mut a = self
            .store
            .access(
                s,
                f,
                if review {
                    "memory.manage_content"
                } else {
                    capability(s)
                },
                true,
            )
            .await?;
        let src = self.check(&mut a, &input, review).await?;
        let source: Uuid = src.try_get("id")?;
        let digest = mac(a.secret, &serde_json::to_vec(&input)?)?;
        let previous=sqlx::query("SELECT * FROM memory_local_receipts WHERE source_id=$1 AND actor_id=$2 AND authority_epoch=$3 AND request_key=$4")
            .bind(source).bind(s.actor_id).bind(s.authority_epoch).bind(key).fetch_optional(&mut *a.tx).await?;
        if let Some(p) = previous {
            if p.try_get::<Option<String>, _>("request_mac")?.as_deref() != Some(&digest) {
                return Err(Error::Conflict);
            }
            let receipt = Receipt {
                id: p.try_get("id")?,
                source_id: source,
                item_id: p.try_get("item_id")?,
                disposition: p.try_get("disposition")?,
                source_revision: p.try_get("source_revision")?,
                replayed: true,
            };
            a.commit().await?;
            return Ok(receipt);
        }
        if let Some(c) = confirmation {
            self.confirm_resync(&mut a, &input, &c, &src).await?;
        }
        let mut disposition = self.disposition(&mut a, &src, &input).await?.to_owned();
        let mut item: Option<String> = src.try_get("item_id")?;
        let mut revision: i64 = src.try_get("revision")?;
        // EX-79: an import skips a new note the agent already sees, from its
        // loaded instructions or an active memory. The source keeps no twin, so
        // a rerun decides the same way; the receipt names the memory it repeats.
        let mut repeated: Option<String> = None;
        if let (Some(d), Some(file), "created") = (&input.dedupe, &input.file, disposition.as_str())
        {
            if instruction_duplicate(file, &d.instruction_fingerprints) {
                disposition = "instruction_duplicate".into();
            } else if let Some(id) = active_duplicate(&mut a, &file.content).await? {
                disposition = "duplicate".into();
                repeated = Some(id);
            }
        }
        if !matches!(
            disposition.as_str(),
            "unchanged" | "duplicate" | "instruction_duplicate"
        ) {
            item = Some(self.write_twin(&mut a, &src, &input, &disposition).await?);
            revision += 1;
        }
        let fingerprint = input
            .file
            .as_ref()
            .map(|v| format!("sha256:{}", v.source_sha256));
        sqlx::query("UPDATE memory_local_sources SET fingerprint=$2,item_id=$3,revision=$4,requires_review=false,policy_epochs=$5,deletion_watermark=$6,user_opt_in=user_opt_in OR $7 WHERE id=$1")
            .bind(source).bind(fingerprint).bind(&item).bind(revision).bind(&f.policy_epochs).bind(f.deletion_watermark).bind(review&&input.include_user).execute(&mut *a.tx).await?;
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_local_receipts(id,source_id,actor_id,authority_epoch,request_key,request_mac,disposition,item_id,source_revision) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
            .bind(id).bind(source).bind(s.actor_id).bind(s.authority_epoch).bind(key).bind(digest).bind(&disposition).bind(repeated.as_ref().or(item.as_ref())).bind(revision).execute(&mut *a.tx).await?;
        a.advance().await?;
        a.commit().await?;
        Ok(Receipt {
            id,
            source_id: source,
            item_id: repeated.or(item),
            disposition,
            source_revision: revision,
            replayed: false,
        })
    }
    async fn write_twin(
        &self,
        a: &mut Access,
        src: &sqlx::postgres::PgRow,
        input: &Input,
        action: &str,
    ) -> Result<String> {
        let o: Value =
            sqlx::query_scalar("SELECT observation FROM memory_local_admissions WHERE id=$1")
                .bind(input.admission_id)
                .fetch_one(&mut *a.tx)
                .await?;
        let observation: Observation = serde_json::from_value(o)?;
        let binding_wide: bool =
            sqlx::query_scalar("SELECT binding_wide FROM memory_local_roots WHERE id=$1")
                .bind(src.try_get::<Uuid, _>("root_id")?)
                .fetch_one(&mut *a.tx)
                .await?;
        // A host root's twin applies to the whole project or to global memory,
        // as the host's own saves do; an ADE twin to its attested workspace.
        let applicability = if binding_wide {
            match (a.scope.repository_id, a.scope.scope_type.as_str()) {
                (Some(repository_id), "project") => Applicability::Project { repository_id },
                (None, "global_user") => Applicability::OwnerPreference,
                _ => return Err(Error::Denied),
            }
        } else {
            Applicability::Workspace { observation }
        };
        let mut boundary = OffsetDateTime::now_utc();
        let before = if let Some(id) = src.try_get::<Option<String>, _>("item_id")? {
            let stored = a.stored(&id).await?;
            if stored.recorded_until.is_some() {
                return Err(Error::Conflict);
            }
            let before = a.hydrate(stored).await?;
            boundary = boundary
                .max(timestamp(&before.record.recorded_from)? + time::Duration::microseconds(1));
            Some(before)
        } else {
            None
        };
        boundary = boundary
            .replace_nanosecond(boundary.nanosecond() / 1000 * 1000)
            .map_err(|_| Error::Invalid)?;
        let now = formatted(boundary);
        let id = format!("mem_{}", Uuid::new_v4());
        let lineage = src.try_get("lineage")?;
        let source_id: Uuid = src.try_get("id")?;
        let mut record = if let Some(v) = &before {
            v.record.clone()
        } else {
            let file = input.file.as_ref().ok_or(Error::Invalid)?;
            Record {
                id: id.clone(),
                lineage_id: lineage,
                revision: 1,
                lineage_parents: vec![],
                originating_candidate_id: None,
                predecessor_id: None,
                scope_type: a.scope.scope_type.clone(),
                scope_id: a.scope.upstream_project_id.clone(),
                kind: "semantic".into(),
                entity_id: None,
                entity_label: None,
                attribute_key: None,
                title: file.title.clone(),
                content: file.content.clone(),
                summary: file.summary.clone(),
                confidence: "confirmed".into(),
                sensitivity: "internal".into(),
                trust_tier: "owner".into(),
                source_authority: "owner".into(),
                instruction_risk: "high".into(),
                review_status: "approved".into(),
                verified_at: Some(now.clone()),
                read_only: true,
                pinned: false,
                status: "active".into(),
                deleted_at: None,
                valid_from: now.clone(),
                valid_until: None,
                expires_at: None,
                recorded_from: now.clone(),
                created_at: now.clone(),
                created_by_actor_type: "user".into(),
                created_by_actor_id: Some(a.scope.actor_id.to_string()),
                tags: json!([]),
                metadata: json!({}),
                applicability: applicability.clone(),
                applicability_revision: 1,
                provenance_completeness: Completeness::Verified,
                policy_epochs: a.fence.policy_epochs.clone(),
                aliases: vec![],
                extensions: Default::default(),
            }
        };
        record.id = id.clone();
        record.recorded_from = now.clone();
        record.created_at = now.clone();
        record.policy_epochs = a.fence.policy_epochs.clone();
        if let Some(v) = &before {
            record.revision += 1;
            record.predecessor_id = Some(v.record.id.clone());
        }
        record.status = if action == "archived" {
            "archived"
        } else {
            "active"
        }
        .into();
        if let Some(file) = &input.file {
            record.title = file.title.clone();
            record.summary = file.summary.clone();
            record.content = file.content.clone();
            record.kind = if matches!(file.memory_type.as_str(), "project" | "reference") {
                "semantic"
            } else {
                "note"
            }
            .into();
            let mut tags = record.tags.as_array().cloned().unwrap_or_default();
            tags.retain(|v| {
                !["project", "reference", "feedback", "user"]
                    .iter()
                    .any(|t| v == t)
            });
            if ["project", "reference", "feedback", "user"].contains(&file.memory_type.as_str()) {
                tags.push(json!(file.memory_type));
            }
            record.tags = json!(tags);
            let grouped = format!(
                "sha256:{}",
                file.source_sha256
                    .as_bytes()
                    .chunks(8)
                    .map(|c| std::str::from_utf8(c).unwrap_or_default())
                    .collect::<Vec<_>>()
                    .join(":")
            );
            record.metadata = json!({"local_sync":{"source_id":source_id,"local_memory_path":src.try_get::<String,_>("path")?,"source_sha256":grouped,"memory_type":file.memory_type}});
            record.applicability_revision += i64::from(record.applicability != applicability);
            record.applicability = applicability;
        }
        record.validate()?;
        validate_owner_edit(&record)?;
        a.authorize_record(&record)?;
        if let Some(v) = &before {
            sqlx::query("UPDATE memory_item_versions SET is_latest=false,recorded_until=$3,successor_id=$4 WHERE tenant_id=$1 AND id=$2 AND is_latest")
                .bind(a.scope.tenant_id).bind(&v.record.id).bind(boundary).bind(&id).execute(&mut *a.tx).await?;
        }
        let source = Source {
            id: format!("memsrc_{}", Uuid::new_v4()),
            incarnation_id: src.try_get("incarnation")?,
            source_type: "local_memory".into(),
            source_id: source_id.to_string(),
            trust_tier: "owner".into(),
            source_authority: "owner".into(),
            excerpt_ref: Some(src.try_get("path")?),
            evidence_note: Some("Owner-authorized local memory ingress".into()),
            metadata: json!({"ingress":"local_sync","actor":a.scope.actor_id}),
            created_at: now,
            extensions: Default::default(),
        };
        let mut sources = before.map(|v| v.sources).unwrap_or_default();
        sources.retain(|s| s.source_type != "local_memory" || s.source_id != source_id.to_string());
        sources.push(source);
        a.insert(&Version {
            record,
            sources,
            recorded_until: None,
            successor_id: None,
        })
        .await?;
        Ok(id)
    }
}

/// The whole summary or content, or every fingerprinted paragraph, is a chunk
/// of an instruction file the note's workspace already loads.
fn instruction_duplicate(file: &File, hashes: &[String]) -> bool {
    use crate::memory::retrieval::automatic::fingerprint;
    let known = |text: &str| fingerprint(text).is_some_and(|h| hashes.contains(&h));
    if hashes.is_empty() {
        return false;
    }
    if known(&file.summary) || known(&file.content) {
        return true;
    }
    let paragraphs: Vec<String> = file.content.split("\n\n").filter_map(fingerprint).collect();
    !paragraphs.is_empty() && paragraphs.iter().all(|h| hashes.contains(h))
}

/// An active memory of this binding that already states the note, by the same
/// identifier and similarity rules as candidate duplicates. Unlike them it
/// ignores sensitivity and applicability: a twin is `internal` while a saved
/// memory is usually `normal`, and both reach the same agents.
async fn active_duplicate(a: &mut Access, content: &str) -> Result<Option<String>> {
    use crate::memory::jobs::processing::consolidation::reconcile::similarity;
    use crate::memory::quality::criteria::{
        memory_duplicate_identifiers_match, memory_quality_content_key,
        MEMORY_DUPLICATE_SIMILARITY_THRESHOLD,
    };
    let values:Vec<Value>=sqlx::query_scalar("SELECT payload FROM memory_item_versions v WHERE binding_id=$1 AND tenant_id=$2 AND is_latest AND status='active' AND payload IS NOT NULL AND payload->>'kind' IN ('semantic','note') AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id) ORDER BY (payload->>'content'=$3) DESC,ts_rank(to_tsvector('simple',payload->>'content'),plainto_tsquery('simple',$3)) DESC,id LIMIT 200")
        .bind(a.scope.binding_id).bind(a.scope.tenant_id).bind(content).fetch_all(&mut *a.tx).await?;
    let key = memory_quality_content_key(content);
    for value in values {
        let candidate: Record = serde_json::from_value(value)?;
        if !memory_duplicate_identifiers_match(content, &candidate.content)
            || memory_quality_content_key(&candidate.content) != key
                && similarity(content, &candidate.content) < MEMORY_DUPLICATE_SIMILARITY_THRESHOLD
        {
            continue;
        }
        // Rehydrate every visibility, source and erasure constraint; an item
        // this caller may not read is not a duplicate it can rely on.
        let row = match a.stored(&candidate.id).await {
            Ok(row) => row,
            Err(Error::NotFound | Error::Denied) => continue,
            Err(error) => return Err(error),
        };
        match a.hydrate(row).await {
            Ok(_) => return Ok(Some(candidate.id)),
            Err(Error::NotFound | Error::Denied) => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}
