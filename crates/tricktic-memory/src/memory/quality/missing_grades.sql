-- A final handoff produced an eligible observation but no corresponding
-- queue record or verdict. Absence of traffic or a small cohort is normal.
SELECT (SELECT enabled FROM memory_usefulness_grading WHERE singleton) AND EXISTS (
 SELECT 1 FROM memory_feedback_eligible f
 JOIN memory_usefulness_grading g ON g.singleton
 JOIN memory_retrieval_receipts r ON r.id=f.receipt_id
 LEFT JOIN memory_recall_events e ON e.id=r.composition_id
 WHERE (f.binding_id=$1 OR e.binding_id=$1 AND e.account_id=f.tenant_id) AND f.source='implicit.v2'
   AND f.recorded_at>=greatest(g.changed_at,$2::timestamptz-interval '30 days')
   AND f.recorded_at<$2::timestamptz-interval '2 hours'
   AND NOT EXISTS (SELECT FROM memory_feedback_judge_queue q WHERE q.receipt_id=f.receipt_id
      AND q.item_id=f.item_id AND q.item_revision=f.item_revision)
   AND NOT EXISTS (SELECT FROM memory_feedback_eligible j WHERE j.receipt_id=f.receipt_id
      AND j.item_id=f.item_id AND j.item_revision=f.item_revision AND j.source='judged.v1')
   -- EX-300: the handoff recorded that another grade covered this version.
   AND f.reason IS DISTINCT FROM 'grade_not_due'
)
