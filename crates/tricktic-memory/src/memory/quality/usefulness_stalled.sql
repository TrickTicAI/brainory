-- A pending eligible pair has waited two hours without a completed judgment.
-- Other successful background surfaces cannot mask this specific outage.
SELECT (SELECT enabled FROM memory_usefulness_grading WHERE singleton) AND EXISTS(
 SELECT 1 FROM memory_feedback_judge_queue q
 JOIN memory_capture_handoffs h ON h.id=q.handoff_id
 JOIN memory_capture_sources s ON s.id=h.source_id
 JOIN memory_capture_admissions original ON original.id=h.admission_id
 JOIN memory_capture_admissions ca ON ca.id=coalesce(q.renewed_admission_id,h.admission_id)
 JOIN memory_retrieval_receipts rr ON rr.id=q.receipt_id
 JOIN memory_item_versions v ON v.binding_id=rr.binding_id AND v.id=q.item_id AND v.revision=q.item_revision
 JOIN memory_item_store_state st ON st.binding_id=q.binding_id
 JOIN memory_facade_grants g ON g.binding_id=q.binding_id AND g.actor_id=s.actor_id
 WHERE q.binding_id=$1 AND q.state IN ('pending','submitted')
 AND q.created_at<=$2::timestamptz-interval '2 hours'
 AND rr.purpose='recall' AND rr.learning_allowed AND NOT rr.invalidated AND NOT rr.withheld
 AND memory_output_items(rr) @> jsonb_build_array(jsonb_build_object('id',q.item_id,'revision',q.item_revision))
 AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL
 AND h.payload IS NOT NULL AND NOT s.erased AND NOT s.excluded AND NOT s.internal
 AND NOT original.revoked AND original.expires_at>$2
 AND NOT ca.revoked AND ca.expires_at>$2
 AND NOT g.read_only AND 'remember'=ANY(g.capabilities)
 AND g.revoked_at IS NULL AND g.expires_at>$2 AND security_authority_current(g.security_generation)
 AND st.restore_ready AND st.mode='learn' AND NOT st.paused
 AND NOT EXISTS(SELECT 1 FROM memory_capture_sources other WHERE other.binding_id=s.binding_id
  AND other.session_id=s.session_id AND (other.erased OR other.excluded OR other.internal))
) AND NOT EXISTS(
 SELECT 1 FROM memory_feedback_eligible f
 JOIN memory_capture_handoffs h ON h.id=f.handoff_id
 JOIN memory_capture_sources s ON s.id=h.source_id
 WHERE s.binding_id=$1 AND f.source='judged.v1'
 AND f.recorded_at>$2::timestamptz-interval '2 hours'
)
