WITH observations AS (
 SELECT *, outcome IS NULL AND deadline_at<clock_timestamp() AS expired
 FROM memory_recall_observations WHERE binding_id=$1 AND created_at>=$2 AND created_at<$3
), recalls AS (
 SELECT count(*) AS requests, count(*) FILTER(WHERE outcome='failed') AS failed,
 count(*) FILTER(WHERE outcome='degraded') AS degraded,
 count(*) FILTER(WHERE outcome IN ('succeeded','degraded','failed')) AS completed,
 count(*) FILTER(WHERE expired) AS interrupted,
 count(*) FILTER(WHERE outcome IS NULL AND NOT expired) AS pending
 FROM observations
), provider_rows AS (
 SELECT surface,state,coalesce(failure->>'class',CASE WHEN state IN ('reserved','dispatched') AND expires_at<clock_timestamp() THEN 'interrupted' ELSE 'unrecorded' END) AS class,
 state IN ('failed','unknown','cancelled') OR (state IN ('reserved','dispatched') AND expires_at<clock_timestamp()) AS failed
 FROM memory_provider_usage WHERE binding_id=$1 AND created_at>=$2 AND created_at<$3
 AND purpose='recall' AND surface IN ('memory.embedding','memory.rerank','memory.learned_rerank')
), classes AS (
 SELECT surface,class,count(*) AS failures FROM provider_rows WHERE failed GROUP BY surface,class
), providers AS (
 SELECT s.surface,count(p.*) AS calls,count(p.*) FILTER(WHERE p.failed) AS failed,
 count(p.*) FILTER(WHERE p.state='succeeded' OR p.failed) AS completed
 FROM (VALUES ('memory.embedding'),('memory.rerank'),('memory.learned_rerank')) s(surface)
 LEFT JOIN provider_rows p USING(surface) GROUP BY s.surface
)
SELECT jsonb_build_object('window_start',$2::timestamptz,'window_end',$3::timestamptz,
 'requests',r.requests,'completed',r.completed,'failed',r.failed,'degraded',r.degraded,
 'interrupted',r.interrupted,'pending',r.pending,
 'failure_rate',r.failed::float8/nullif(r.completed,0),
 'degraded_rate',r.degraded::float8/nullif(r.completed-r.failed,0),
 'providers',(SELECT jsonb_object_agg(p.surface,jsonb_build_object('calls',p.calls,'completed',p.completed,'failed',p.failed,
 'failure_rate',p.failed::float8/nullif(p.completed,0),'failure_classes',
 coalesce((SELECT jsonb_object_agg(c.class,jsonb_build_object('count',c.failures,'rate',c.failures::float8/nullif(p.completed,0))) FROM classes c WHERE c.surface=p.surface),'{}'::jsonb))) FROM providers p)) FROM recalls r
