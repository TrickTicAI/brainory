SELECT jsonb_build_object(
 'enabled',(SELECT enabled FROM memory_usefulness_grading WHERE singleton),
 'settled',count(*) FILTER(WHERE q.state='settled'),
 'switched_off',count(*) FILTER(WHERE q.settlement_reason='switched_off'),
 'denied',count(*) FILTER(WHERE q.settlement_reason='denied'),
 'conflict',count(*) FILTER(WHERE q.settlement_reason='conflict'),
 'not_found',count(*) FILTER(WHERE q.settlement_reason='not_found'),
 'renewed',coalesce(sum(q.renewals),0),
 'pending',count(*) FILTER(WHERE q.state='pending'),
 'submitted',count(*) FILTER(WHERE q.state='submitted'),
 'retrying',count(*) FILTER(WHERE q.state IN ('pending','submitted') AND q.attempts>0),
 'oldest_age_seconds',max(greatest(0,extract(epoch FROM clock_timestamp()-q.created_at))) FILTER(WHERE q.state IN ('pending','submitted')),
 'over_one_hour',count(*) FILTER(WHERE q.state IN ('pending','submitted') AND q.created_at<clock_timestamp()-interval '1 hour'),
 'over_one_day',count(*) FILTER(WHERE q.state IN ('pending','submitted') AND q.created_at<clock_timestamp()-interval '1 day'),
 'submitted_quota_failures',count(*) FILTER(WHERE q.state='submitted' AND j.reason='quota'),
 'unknown_7d',(SELECT count(*) FROM memory_feedback_eligible WHERE binding_id=$1 AND source='judged.v1' AND signal='unknown' AND injected_at>clock_timestamp()-interval '7 days' AND injected_at<=clock_timestamp() AND recorded_at<=clock_timestamp()))
FROM memory_feedback_judge_queue q LEFT JOIN memory_jobs j ON j.id=q.job_id
JOIN memory_retrieval_receipts r ON r.id=q.receipt_id
-- Settlements retain their reason even if a revision mismatch caused it.
WHERE q.binding_id=$1 AND (q.state='settled' OR memory_output_items(r) @> jsonb_build_array(jsonb_build_object('id',q.item_id,'revision',q.item_revision)))
