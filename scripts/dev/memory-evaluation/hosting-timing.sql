-- Disposable hosting fixture only, after the measurement interval. Never a
-- production reader. Stage and detail spans overlap; do not add their totals.
WITH observations AS MATERIALIZED (
 SELECT timing,outcome,
 CASE WHEN timing#>>'{detail,cache_hit_miss,selection,0}' IS NULL THEN 'unknown'
      WHEN (timing#>>'{detail,cache_hit_miss,selection,0}')::integer>0 THEN 'hit'
      ELSE 'miss' END AS selection_cache
 FROM memory_recall_observations WHERE binding_id=$1
), spans AS (
 SELECT selection_cache,'total' AS kind,'total' AS name,
        (timing->>'total_ms')::double precision AS ms
 FROM observations WHERE timing->>'total_ms' IS NOT NULL
 UNION ALL
 SELECT selection_cache,'stage',s.key,s.value::double precision
 FROM observations CROSS JOIN LATERAL jsonb_each_text(timing->'stages_ms') s
 UNION ALL
 SELECT selection_cache,'detail',s.key,(s.value->>0)::double precision
 FROM observations CROSS JOIN LATERAL
 jsonb_each(timing#>'{detail,spans_ms_cancelled}') s
), summary AS (
 SELECT selection_cache,kind,name,count(*) AS samples,avg(ms) AS mean_ms,
 percentile_disc(0.50) WITHIN GROUP(ORDER BY ms) AS p50_ms,
 percentile_disc(0.95) WITHIN GROUP(ORDER BY ms) AS p95_ms,
 percentile_disc(0.99) WITHIN GROUP(ORDER BY ms) AS p99_ms,max(ms) AS max_ms
 FROM spans GROUP BY selection_cache,kind,name
), populations AS (
 SELECT selection_cache,count(*) AS observations,
 count(*) FILTER(WHERE outcome IS NULL OR timing IS NULL) AS unfinished,
 count(*) FILTER(WHERE outcome='failed') AS failed
 FROM observations GROUP BY selection_cache
)
SELECT jsonb_build_object('version','memory.hosting-timing/v1',
 'population',coalesce((SELECT jsonb_agg(to_jsonb(p) ORDER BY selection_cache)
 FROM populations p),'[]'::jsonb),
 'spans',coalesce((SELECT jsonb_agg(to_jsonb(s) ORDER BY selection_cache,kind,name)
 FROM summary s),'[]'::jsonb),
 'limitations',jsonb_build_array('disposable synthetic workload only',
 'stage and detail spans overlap; they are not additive',
 'timing ends before the bounded observation-finalization write',
 'unknown timing and unfinished observations remain in the population'));
