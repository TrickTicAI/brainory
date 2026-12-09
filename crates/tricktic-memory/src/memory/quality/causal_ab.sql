WITH eligible AS (
 SELECT c.* FROM memory_causal_ab_sessions c
 WHERE c.binding_id=$1 AND c.revision=$2 AND c.enrolled AND c.assigned_at >= $3 AND c.assigned_at < $4
 AND NOT EXISTS(SELECT 1 FROM memory_capture_sources s WHERE s.binding_id=c.binding_id AND s.actor_id=c.actor_id AND s.session_id=c.session_id AND (s.erased OR s.excluded OR s.internal))
 ORDER BY c.assigned_at,c.session_id LIMIT 10001
), totals AS (
 SELECT c.holdout,c.actor_id,c.session_id,
 CASE WHEN bool_and(e.cumulative) THEN max(e.tokens)::float8
      WHEN NOT bool_or(e.cumulative) AND count(e.tokens)=count(*) THEN sum(e.tokens)::float8 END AS tokens,
 CASE WHEN bool_and(e.cumulative) THEN max(e.exploration)::float8
      WHEN NOT bool_or(e.cumulative) AND count(e.exploration)=count(*) THEN sum(e.exploration)::float8 END AS exploration
 FROM eligible c JOIN memory_causal_ab_effort e USING(binding_id,actor_id,session_id)
 WHERE e.reported_at < $4 AND c.telemetry_complete
 GROUP BY c.holdout,c.actor_id,c.session_id
 HAVING max(e.reported_at) FILTER(WHERE e.finished_at IS NOT NULL)=max(e.reported_at)
)
-- EX-95: the session's first reported task key clusters correlated sessions.
SELECT c.holdout,t.tokens,t.exploration,c.session_id,extract(epoch FROM c.assigned_at)::float8 AS assigned,
 k.task_key,k.task_kind,
 (SELECT count(*) FROM memory_causal_ab_tasks x WHERE x.binding_id=c.binding_id AND x.actor_id=c.actor_id AND x.session_id=c.session_id AND x.first_seen < $4) AS task_count
FROM eligible c
LEFT JOIN totals t USING(actor_id,session_id,holdout)
LEFT JOIN LATERAL (SELECT x.task_key,x.task_kind FROM memory_causal_ab_tasks x
 WHERE x.binding_id=c.binding_id AND x.actor_id=c.actor_id AND x.session_id=c.session_id AND x.first_seen < $4
 ORDER BY x.first_seen,x.task_key LIMIT 1) k ON true
