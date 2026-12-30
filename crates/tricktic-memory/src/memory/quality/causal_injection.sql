WITH eligible AS (
 SELECT c.* FROM memory_causal_ab_sessions c
 WHERE c.binding_id=$1 AND c.revision=$2 AND c.enrolled AND NOT c.holdout
 AND c.assigned_at >= $3 AND c.assigned_at < $4
 AND NOT EXISTS(SELECT 1 FROM memory_capture_sources s WHERE s.binding_id=c.binding_id
 AND s.actor_id=c.actor_id AND s.session_id=c.session_id AND (s.erased OR s.excluded OR s.internal))
 ORDER BY c.assigned_at,c.session_id LIMIT 10001
)
SELECT count(*),count(*) FILTER(WHERE CASE WHEN c.policy_version='standing-only-vs-task/v2' THEN EXISTS(SELECT FROM jsonb_array_elements(o.items) item WHERE coalesce(item->>'section','task')='task') ELSE jsonb_array_length(o.items)>0 END)
FROM eligible c JOIN memory_facade_bindings project ON project.id=c.binding_id
JOIN memory_retrieval_receipts r ON r.actor_id=c.actor_id AND r.session_id=c.session_id
JOIN memory_facade_bindings b ON b.id=r.binding_id AND b.account_id=project.account_id
CROSS JOIN LATERAL (SELECT memory_output_items(r,$4) AS items) o
WHERE o.items IS NOT NULL AND (r.binding_id=c.binding_id OR b.scope_type='global_user')
AND r.created_at >= c.assigned_at AND r.created_at < $4
AND r.automatic_skip_reason IS NULL
AND r.hook AND r.purpose='recall' AND NOT r.withheld AND NOT r.invalidated
AND NOT EXISTS(SELECT 1 FROM memory_capture_sources s JOIN memory_facade_bindings sb ON sb.id=s.binding_id
 WHERE sb.account_id=project.account_id AND s.actor_id=r.actor_id AND s.session_id=r.session_id
 AND (s.erased OR s.excluded OR s.internal))
