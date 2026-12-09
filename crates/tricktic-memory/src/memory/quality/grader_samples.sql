WITH eligible AS (
 SELECT f.id,f.signal,f.receipt_id,f.item_id,f.item_revision,r.query_text,
 v.payload,h.payload->'handoff' AS outcome,
 row_number() OVER(PARTITION BY f.signal ORDER BY md5(f.id::text)) AS rank
 FROM memory_feedback_eligible f
 JOIN memory_retrieval_receipts r ON r.id=f.receipt_id
 JOIN memory_item_versions v ON v.binding_id=f.binding_id AND v.id=f.item_id AND v.revision=f.item_revision
 JOIN memory_capture_handoffs h ON h.id=f.handoff_id
 WHERE f.binding_id=$1 AND f.source='judged.v1' AND f.signal IN ('positive','negative','mixed')
 AND r.hook AND r.created_at>now()-interval '30 days' AND r.query_text IS NOT NULL
 AND v.sensitivity=ANY($2) AND h.payload IS NOT NULL
)
SELECT jsonb_build_object('id',e.id,'receipt_id',receipt_id,'item_id',item_id,
 'item_revision',item_revision,'query',query_text,'memory',payload,'outcome',outcome,
 'owner_verdict',(SELECT verdict FROM memory_grader_reviews WHERE feedback_id=e.id ORDER BY recorded_at DESC,id DESC LIMIT 1))
FROM eligible e ORDER BY rank,signal LIMIT 60
