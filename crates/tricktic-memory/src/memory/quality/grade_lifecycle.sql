-- Receipt-item occurrences in a UTC delivery cohort; lifecycle is observed now.
-- No payload, query, reason text, credentials or session identity leaves this query.
WITH occurrences AS (
 SELECT r.*,r AS receipt,b.account_id AS tenant_id,i->>'id' AS item_id,(i->>'revision')::bigint AS item_revision,
 v.payload IS NULL OR v.status='deleted' OR EXISTS(
   SELECT 1 FROM memory_item_erasure_fences e
   WHERE e.tenant_id=v.tenant_id AND e.lineage_id=v.lineage_id) AS item_erased
 FROM memory_retrieval_receipts r JOIN memory_facade_bindings b ON b.id=r.binding_id
 CROSS JOIN LATERAL jsonb_array_elements(memory_output_items(r)) i
 JOIN memory_item_versions v ON v.binding_id=r.binding_id AND v.tenant_id=b.account_id
   AND v.id=i->>'id' AND v.revision=(i->>'revision')::bigint
 LEFT JOIN memory_recall_events e ON e.id=r.composition_id
 WHERE (r.binding_id=$1 OR e.binding_id=$1 AND e.account_id=b.account_id)
   AND r.hook AND r.purpose='recall' AND r.traffic IS NULL
   AND r.created_at >= $2 AND r.created_at < $3 AND v.sensitivity=ANY($4)
), evidence AS (
 SELECT r.id,r.item_id,r.created_at,r.learning_allowed,r.withheld,r.invalidated,r.item_erased,
 coalesce(src.restricted,false) AS source_restricted,coalesce(src.sources,0) AS sources,
 coalesce(src.finals,0)>0 AS final,f.id AS feedback_id,f.signal,f.model_identity,
 q.state AS queue_state,q.created_at AS queued_at,q.settlement_reason,
 j.state AS job_state,j.reason AS job_reason,
 memory_grade_due(r.tenant_id,r.item_id,r.item_revision) AS due,
 EXISTS(SELECT 1 FROM memory_feedback_judge_queue w JOIN memory_facade_bindings wb ON wb.id=w.binding_id
   WHERE wb.account_id=r.tenant_id AND w.item_id=r.item_id AND w.item_revision=r.item_revision
     AND w.state IN ('pending','submitted')) AS waiting,
 EXISTS(SELECT 1 FROM memory_grader_reviews g WHERE g.feedback_id=f.id AND g.binding_id=r.binding_id) AS owner_reviewed
 FROM occurrences r
 LEFT JOIN LATERAL (
   SELECT count(DISTINCT s.id) AS sources,bool_or(s.erased OR s.excluded OR s.internal) AS restricted,
     count(h.id) FILTER(WHERE h.phase='final' AND h.payload IS NOT NULL AND h.created_at>r.created_at) AS finals
   FROM memory_capture_sources s JOIN memory_facade_bindings b ON b.id=s.binding_id
   LEFT JOIN memory_capture_handoffs h ON h.source_id=s.id
   WHERE b.account_id=r.tenant_id AND s.actor_id=r.actor_id AND s.session_id IN (SELECT x.session_id FROM memory_receipt_sessions(r.receipt) x)
     AND (s.binding_id=r.binding_id OR b.scope_type='project' AND r.binding_id IN
       (SELECT id FROM memory_facade_bindings WHERE scope_type='global_user')
       AND s.binding_id=memory_session_binding(r.tenant_id,r.actor_id,s.session_id,statement_timestamp()))
 ) src ON true
 -- Repeated deliveries share the once-per-session grade, but remain delivery occurrences.
 LEFT JOIN LATERAL (
   SELECT f.* FROM memory_feedback_eligible f JOIN memory_retrieval_receipts rr ON rr.id=f.receipt_id
   WHERE f.binding_id=r.binding_id AND f.item_id=r.item_id AND f.item_revision=r.item_revision
     AND f.source='judged.v1' AND rr.actor_id=r.actor_id
     AND (rr.id=r.id OR r.session_id IS NOT NULL AND rr.session_id=r.session_id)
   ORDER BY f.recorded_at DESC,f.id LIMIT 1
 ) f ON true
 LEFT JOIN LATERAL (
   SELECT q.* FROM memory_feedback_judge_queue q JOIN memory_retrieval_receipts rr ON rr.id=q.receipt_id
   WHERE rr.binding_id=r.binding_id AND memory_output_items(rr) @> jsonb_build_array(jsonb_build_object('id',q.item_id,'revision',q.item_revision))
     AND q.item_id=r.item_id AND q.item_revision=r.item_revision
     AND rr.actor_id=r.actor_id AND (rr.id=r.id OR r.session_id IS NOT NULL AND rr.session_id=r.session_id)
   ORDER BY q.created_at DESC,q.handoff_id LIMIT 1
 ) q ON true
 LEFT JOIN memory_jobs j ON j.id=q.job_id
), classified AS (
 SELECT *,NOT (item_erased OR source_restricted OR NOT learning_allowed OR withheld OR invalidated) AS eligible,
 CASE WHEN item_erased OR source_restricted THEN 'excluded_or_erased_source'
 WHEN NOT learning_allowed OR withheld OR invalidated THEN 'learning_ineligible'
 WHEN signal='unknown' THEN 'insufficient_evidence'
 WHEN signal IS NOT NULL THEN 'judged'
 WHEN NOT (SELECT enabled FROM memory_usefulness_grading WHERE singleton) OR settlement_reason='switched_off' THEN 'switched_off'
 WHEN job_state IN ('failed','cancelled') THEN 'failed_judge'
 WHEN queue_state='settled' THEN 'source_or_authority_unavailable'
 WHEN job_reason='quota' AND job_state IN ('queued','running') THEN 'quota_pause'
 WHEN queue_state='submitted' THEN 'submitted'
 WHEN queue_state='pending' THEN 'queued'
 WHEN sources=0 THEN 'source_unavailable'
 WHEN NOT final THEN 'missing_final_handoff'
 WHEN NOT due AND waiting THEN 'waiting_for_shared_grade'
 WHEN NOT due THEN 'graded_recently'
 ELSE 'final_without_grade_or_queue' END AS reason
 FROM evidence
)
SELECT jsonb_build_object('contract','memory.grade-lifecycle/v1','from',$2::timestamptz,'to',$3::timestamptz,
 'observed_at',statement_timestamp(),'unit','automatic_receipt_item_occurrence',
 'lifecycle_time','current_observation_not_historical_state',
 'session_completion','unobserved_requires_client_or_host_metadata',
 'delivered',count(*),'checker_enabled',(SELECT enabled FROM memory_usefulness_grading WHERE singleton),'eligible',count(*) FILTER(WHERE eligible),
 'final',count(*) FILTER(WHERE eligible AND final),
 'queued',count(*) FILTER(WHERE eligible AND queue_state='pending' AND signal IS NULL),
 'submitted',count(*) FILTER(WHERE eligible AND queue_state='submitted' AND signal IS NULL),
 'judged',count(*) FILTER(WHERE eligible AND signal IS NOT NULL),
 'unknown',count(*) FILTER(WHERE eligible AND signal='unknown'),
 'ungraded',count(*) FILTER(WHERE eligible AND signal IS NULL),
 'failed',count(*) FILTER(WHERE eligible AND reason='failed_judge'),
 'owner_reviewed',count(*) FILTER(WHERE eligible AND owner_reviewed),
 'independently_reviewed',NULL,'independent_daily_precision',NULL,
 'independent_review_reason','No cohort-linked independent AI review is stored here; historical audits are separate. Owner labels are optional.',
 'oldest_backlog_age_seconds',max(greatest(0,extract(epoch FROM statement_timestamp()-queued_at)))
   FILTER(WHERE eligible AND queue_state IN ('pending','submitted') AND signal IS NULL),
 'backlog_target_seconds',21600,
 'reasons',coalesce((SELECT jsonb_object_agg(reason,n) FROM (SELECT reason,count(*) AS n FROM classified GROUP BY reason) c),'{}'::jsonb),
 'lineage',coalesce((SELECT jsonb_agg(x) FROM (
   SELECT model_identity->>'provider' AS provider,model_identity->>'model' AS model,
     model_identity->>'revision' AS model_revision,model_identity->>'rubric_sha256' AS rubric_sha256,
     count(*) AS occurrences
   FROM classified WHERE eligible AND signal IS NOT NULL GROUP BY model_identity
 ) x),'[]'::jsonb)) FROM classified
