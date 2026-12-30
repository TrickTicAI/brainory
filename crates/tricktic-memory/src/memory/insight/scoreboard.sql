WITH r0 AS MATERIALIZED (
 SELECT r.*, {RECEIPT_PURPOSE} AS class, memory_output_items(r,$5) AS emitted,
   coalesce(e.id,r.id) AS invocation,
   CASE WHEN e.id IS NULL THEN r.actor_id ELSE l.actor_id END AS origin_actor,
   CASE WHEN e.id IS NULL THEN r.session_id ELSE l.session_id END AS origin_session
 FROM memory_retrieval_receipts r
 LEFT JOIN memory_recall_events e ON e.id=r.composition_id
 LEFT JOIN memory_recall_event_legs l ON l.event_id=e.id AND l.binding_id=e.binding_id
 WHERE (r.binding_id=$1 OR r.hook AND e.binding_id=$1 AND e.account_id=$2)
   AND r.created_at>=$4 AND r.created_at<$5 AND NOT r.invalidated
   AND (NOT r.hook OR e.id IS NULL OR NOT e.diagnostic AND memory_recall_event_safe(e.id))
), users AS MATERIALIZED (
 SELECT * FROM r0 WHERE class='user' AND NOT withheld AND (session_id IS NULL OR NOT EXISTS(
   SELECT 1 FROM {SOURCES} AND s.actor_id=r0.actor_id AND s.session_id=r0.session_id AND (s.excluded OR s.erased)))
), deliveries AS (
 SELECT u.id,u.created_at,u.hook,u.invocation,u.origin_actor,u.origin_session,
        e.v->>'id' AS item_id,(e.v->>'revision')::bigint AS revision
 FROM users u CROSS JOIN LATERAL jsonb_array_elements(u.emitted) e(v)
), labels AS (
 SELECT DISTINCT ON (f.receipt_id,f.item_id,f.item_revision,f.source='judged.v1')
    f.receipt_id,f.item_id,f.item_revision,f.signal,f.source='judged.v1' AS judged
 FROM memory_feedback_eligible f JOIN users u ON u.id=f.receipt_id
 WHERE f.source IN ('explicit.v1','feedback.v1','judged.v1') AND f.recorded_at<$5
 ORDER BY f.receipt_id,f.item_id,f.item_revision,f.source='judged.v1',
          f.source='explicit.v1' DESC,f.recorded_at DESC,f.id DESC
), labelled AS (
 SELECT d.*,l.signal AS rating,j.signal AS judgment,coalesce(l.signal,j.signal) AS signal
 FROM deliveries d
 LEFT JOIN labels l ON l.receipt_id=d.id AND l.item_id=d.item_id AND l.item_revision=d.revision AND NOT l.judged
 LEFT JOIN labels j ON j.receipt_id=d.id AND j.item_id=d.item_id AND j.item_revision=d.revision AND j.judged
), automatic AS (
 SELECT count(*) AS receipts,count(emitted) AS confirmed,
   coalesce(sum(jsonb_array_length(selection)),0) AS selected,
   coalesce(sum(jsonb_array_length(selection)) FILTER(WHERE emitted IS NULL),0) AS unknown_items,
   coalesce(sum(jsonb_array_length(selection)-jsonb_array_length(emitted)),0) AS omitted,
   count(*) FILTER(WHERE jsonb_array_length(emitted)=0) AS confirmed_empty
 FROM users WHERE hook
), sections AS (
 SELECT coalesce(i->>'section',CASE WHEN emitted IS NULL THEN 'unknown' ELSE 'task' END) AS section,count(*) AS selected,
    count(*) FILTER(WHERE emitted IS NULL) AS unknown,
    count(*) FILTER(WHERE emitted IS NOT NULL AND n=ANY(emitted_positions)) AS shown
 FROM users CROSS JOIN LATERAL jsonb_array_elements(selection) WITH ORDINALITY v(i,n)
 WHERE hook GROUP BY 1
), ratings AS (
 SELECT count(*) AS shown,
    count(*) FILTER(WHERE rating='positive') AS helpful,
    count(*) FILTER(WHERE rating='mixed') AS mixed,
    count(*) FILTER(WHERE rating='negative') AS unhelpful,
    count(*) FILTER(WHERE judgment IN ('positive','mixed','negative')) AS judged
 FROM labelled WHERE hook
), briefings AS (
 SELECT invocation,origin_actor,origin_session,min(created_at) AS started FROM deliveries
 WHERE hook GROUP BY invocation,origin_actor,origin_session
), outcomes AS (
 -- A task key must be unique in this session. Client and agent-submitted
 -- CI claims alone are not independently verified task completion.
 SELECT b.invocation, result.value
 FROM briefings b
 LEFT JOIN LATERAL (
   SELECT (array_agg(DISTINCT task_key))[1] AS task_key FROM memory_causal_ab_tasks t
   WHERE t.binding_id=$1 AND t.actor_id=b.origin_actor AND t.session_id=b.origin_session AND t.first_seen<$5
   HAVING count(DISTINCT task_key)=1
 ) t ON true
 LEFT JOIN LATERAL (
   SELECT o.value FROM memory_causal_ab_outcomes o
   WHERE o.binding_id=$1 AND o.task_key=t.task_key AND o.kind='completion'
     AND o.source IN ('board','owner') AND (o.session_id IS NULL OR o.session_id=b.origin_session)
     AND o.observed_at>=b.started AND o.observed_at<$5 AND o.recorded_at<$5
   ORDER BY o.observed_at DESC,o.recorded_at DESC,o.id DESC LIMIT 1
 ) result ON true
), task_counts AS (
 SELECT count(*) AS briefings,count(*) FILTER(WHERE value='pass') AS passed,
   count(*) FILTER(WHERE value='fail') AS failed FROM outcomes
),
candidates AS (SELECT c.status FROM memory_write_candidates c WHERE c.binding_id=$1 AND c.created_at>=$4 AND c.created_at<$5 AND c.sensitivity=ANY($3)
 AND NOT EXISTS(SELECT 1 FROM {SOURCES} AND s.incarnation=ANY(c.source_incarnations) AND s.internal)),
buckets AS (SELECT generate_series(date_trunc($6,$4 AT TIME ZONE 'UTC'),date_trunc($6,$5 AT TIME ZONE 'UTC'),('1 '||$6)::interval) AS bucket),
per_recall AS (SELECT date_trunc($6,created_at AT TIME ZONE 'UTC') AS bucket,count(*) AS recalls,count(*) FILTER (WHERE hook) AS hook,count(*) FILTER (WHERE NOT hook) AS on_demand FROM users GROUP BY 1),
per_delivery AS (SELECT date_trunc($6,created_at AT TIME ZONE 'UTC') AS bucket,count(*) AS injections,count(*) FILTER (WHERE signal='positive') AS positive,count(*) FILTER (WHERE signal='negative') AS negative,count(*) FILTER (WHERE signal='mixed') AS mixed FROM labelled GROUP BY 1)
SELECT jsonb_build_object(
 'briefing',(SELECT to_jsonb(a) || to_jsonb(r) || to_jsonb(t) || jsonb_build_object(
    'sections',coalesce((SELECT jsonb_object_agg(section,to_jsonb(s)-'section') FROM sections s),'{}'::jsonb),
    'retrieval_sample',(SELECT state FROM memory_quality_runs WHERE binding_id=$1 AND kind='live_v1' ORDER BY day DESC LIMIT 1),
    'checker_enabled',(SELECT enabled FROM memory_usefulness_grading WHERE singleton))
    FROM automatic a, ratings r, task_counts t),
 'recalls',(SELECT count(*) FROM users),
 'hook_recalls',(SELECT count(*) FROM users WHERE hook),
 'empty_recalls',(SELECT count(*) FROM users WHERE jsonb_array_length(emitted)=0),
 'injections',(SELECT count(*) FROM labelled),
 'positive',(SELECT count(*) FROM labelled WHERE signal='positive'),
 'negative',(SELECT count(*) FROM labelled WHERE signal='negative'),
 'mixed',(SELECT count(*) FROM labelled WHERE signal='mixed'),
 'excluded',(SELECT coalesce(jsonb_object_agg(class,n),'{}'::jsonb) FROM (SELECT class,count(*) AS n FROM r0 WHERE class<>'user' GROUP BY class) z),
 'candidates',(SELECT jsonb_build_object('candidates',count(*),'pending',count(*) FILTER (WHERE status='pending'),'deferred',count(*) FILTER (WHERE status='deferred'),'promoted',count(*) FILTER (WHERE status='promoted'),'rejected',count(*) FILTER (WHERE status='rejected'),'merged',count(*) FILTER (WHERE status='merged')) FROM candidates),
 'pipeline',(SELECT jsonb_build_object('queued_jobs',count(*) FILTER (WHERE state='queued'),'running_jobs',count(*) FILTER (WHERE state='running'),'failed_jobs_in_window',count(*) FILTER (WHERE state='failed' AND updated_at>=$4)) FROM memory_jobs WHERE binding_id=$1),
 'series',(SELECT coalesce(jsonb_agg(jsonb_build_object('start',to_char(b.bucket,'YYYY-MM-DD'),'recalls',coalesce(r.recalls,0),'hook',coalesce(r.hook,0),'on_demand',coalesce(r.on_demand,0),'injections',coalesce(d.injections,0),'positive',coalesce(d.positive,0),'negative',coalesce(d.negative,0),'mixed',coalesce(d.mixed,0)) ORDER BY b.bucket),'[]'::jsonb)
  FROM buckets b LEFT JOIN per_recall r ON r.bucket=b.bucket LEFT JOIN per_delivery d ON d.bucket=b.bucket))
