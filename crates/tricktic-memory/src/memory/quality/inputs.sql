WITH account AS (
 SELECT account_id FROM memory_facade_bindings WHERE id=$1
), window_7d AS MATERIALIZED (
 -- EX-309: every check below is asked once per lookup, session or receipt. Asked
 -- per receipt and shown item, a large project took longer than the time limit.
 SELECT r.id,r.binding_id,r.actor_id,r.session_id,r.created_at,r.hook,r.selection,r.emitted_positions,r.confirmed_at,
  r.injection_bytes,r.automatic_skip_reason,r.rerank_timeout,b.scope_type='global_user' AS is_global,
  e.id AS event_id,e.binding_id AS event_binding,e.diagnostic
 FROM memory_facade_bindings b JOIN memory_retrieval_receipts r ON r.binding_id=b.id
 LEFT JOIN memory_recall_events e ON e.id=r.composition_id
 WHERE b.account_id=(SELECT account_id FROM account) AND r.traffic IS NULL
 AND r.created_at >= $3-interval '7 days' AND r.created_at < $3
 AND NOT r.invalidated AND NOT r.withheld AND r.purpose='recall'
), safe_events AS MATERIALIZED (
 SELECT id FROM (SELECT DISTINCT event_id AS id FROM window_7d WHERE hook AND event_binding=$1 AND NOT diagnostic) asked
 WHERE (SELECT true FROM memory_recall_safe_events v WHERE v.id=asked.id)
), own_sessions AS MATERIALIZED (
 SELECT actor_id,session_id FROM (SELECT DISTINCT actor_id,session_id FROM window_7d
  WHERE session_id IS NOT NULL AND (NOT hook OR event_id IS NULL) AND (binding_id=$1 OR is_global)) asked
 WHERE memory_session_binding((SELECT account_id FROM account),actor_id,session_id,$3)=$1
), receipts_7d AS MATERIALIZED (
 -- What memory_output_items(receipt,$3) returns: the receipts here are neither
 -- invalidated nor withheld, and an automatic lookup is a safe one.
 SELECT r.*,CASE WHEN NOT r.hook THEN r.selection
   WHEN r.confirmed_at < $3 AND r.selection IS NOT NULL
   THEN (SELECT coalesce(jsonb_agg(r.selection->(pos-1) ORDER BY pos),'[]'::jsonb) FROM unnest(r.emitted_positions) pos) END AS emitted
 FROM window_7d r
 WHERE (r.hook AND r.event_binding=$1 AND NOT r.diagnostic AND r.event_id IN (SELECT id FROM safe_events)
   OR (NOT r.hook OR r.event_id IS NULL) AND (r.binding_id=$1 OR r.is_global)
     AND (r.session_id IS NULL AND r.binding_id=$1 OR (r.actor_id,r.session_id) IN (SELECT actor_id,session_id FROM own_sessions)))
 AND NOT EXISTS(SELECT 1 FROM memory_capture_sources s JOIN memory_facade_bindings b ON b.id=s.binding_id WHERE b.account_id=(SELECT account_id FROM account) AND s.actor_id=r.actor_id AND s.session_id=r.session_id AND (s.internal OR s.excluded OR s.erased))
), verdicts AS MATERIALIZED (
 -- The view is read by receipt. OFFSET 0 keeps the planner from turning that around.
 SELECT r.id AS receipt_id,r.actor_id,r.session_id,r.created_at,f.id,f.item_id,f.item_revision,f.source,f.signal,f.recorded_at
 FROM receipts_7d r CROSS JOIN LATERAL (
  SELECT e.id,e.item_id,e.item_revision,e.source,e.signal,e.recorded_at FROM memory_feedback_eligible e
  WHERE e.receipt_id=r.id AND e.source IN ('explicit.v1','judged.v1') AND e.recorded_at<$3 OFFSET 0) f
), receipts AS (
 SELECT * FROM receipts_7d WHERE created_at >= $2
), automatic_items AS (
 SELECT r.id AS receipt_id,r.binding_id,r.actor_id,r.session_id,item->>'id' AS item_id,(item->>'revision')::bigint AS item_revision,
   r.is_global,r.created_at >= $2 AS today
 FROM receipts_7d r CROSS JOIN LATERAL jsonb_array_elements(r.emitted) item WHERE r.hook
), automatic_votes AS (
 -- Seven days of automatic items with their one verdict, the same window as judged_7d.
 SELECT i.*,vote.signal FROM automatic_items i
 LEFT JOIN (
   SELECT DISTINCT ON (receipt_id,item_id,item_revision) receipt_id,item_id,item_revision,signal FROM verdicts
   ORDER BY receipt_id,item_id,item_revision,(source='explicit.v1') DESC,recorded_at DESC,id DESC
 ) vote USING(receipt_id,item_id,item_revision)
), automatic AS (
 SELECT jsonb_build_object(
   'skipped',(SELECT count(*) FROM receipts WHERE hook AND automatic_skip_reason IS NOT NULL),
   'lookups',count(*),
   'confirmed',count(emitted),'unknown',count(*)-count(emitted),
   'injection_rate',count(*) FILTER(WHERE jsonb_array_length(emitted)>0)::float8/nullif(count(emitted),0),
   'empty_share',count(*) FILTER(WHERE jsonb_array_length(emitted)=0)::float8/nullif(count(emitted),0),
   'average_items',avg(jsonb_array_length(emitted)),
   'average_bytes',avg(injection_bytes),
   'byte_coverage',count(injection_bytes)::float8/nullif(count(*),0),
   'injected_items',(SELECT count(*) FROM automatic_items WHERE today),
   'global_share',(SELECT count(*) FILTER(WHERE is_global)::float8/nullif(count(*),0) FROM automatic_items WHERE today),
   'bytes_definition','Server selection before client formatting, excluding fixed header'
 ) AS metrics FROM receipts WHERE hook AND automatic_skip_reason IS NULL
), sessions AS (
 SELECT actor_id,session_id FROM memory_capture_sources current_source WHERE binding_id=$1 AND session_id IS NOT NULL AND memory_session_binding((SELECT account_id FROM account),actor_id,session_id,$3)=$1 AND registered_at >= $2 AND registered_at < $3 AND NOT internal AND NOT excluded AND NOT erased
 AND NOT EXISTS(SELECT 1 FROM memory_capture_sources other JOIN memory_facade_bindings b ON b.id=other.binding_id
 WHERE b.account_id=(SELECT account_id FROM account) AND other.actor_id=current_source.actor_id AND other.session_id=current_source.session_id AND (other.internal OR other.excluded OR other.erased))
 UNION SELECT actor_id,session_id FROM receipts WHERE session_id IS NOT NULL
), unrecorded AS (
 SELECT DISTINCT r.actor_id,r.session_id FROM receipts r WHERE r.session_id IS NOT NULL
 AND NOT EXISTS(SELECT 1 FROM memory_capture_sources s JOIN memory_facade_bindings b ON b.id=s.binding_id
 WHERE b.account_id=(SELECT account_id FROM account) AND s.actor_id=r.actor_id AND s.session_id=r.session_id AND s.registered_at<$3)
), injection AS (
 SELECT (SELECT count(*) FROM receipts_7d WHERE hook AND emitted IS NULL) AS unknown_receipts,
 count(*) AS injected,count(DISTINCT item_id) AS distinct_items,
 count(DISTINCT (actor_id,session_id)) FILTER(WHERE session_id IS NOT NULL) AS distinct_sessions,
 count(*) FILTER(WHERE session_id IS NULL) AS missing_session_items,count(*) FILTER(WHERE signal='positive') AS positive,count(*) FILTER(WHERE signal='mixed') AS mixed,
 count(*) FILTER(WHERE signal='negative') AS negative,count(*) FILTER(WHERE signal='unknown') AS cant_tell
 FROM automatic_votes
), judged AS (
 -- `judged` counts decided verdicts; can't tell (`unknown`) is counted, never scored.
 SELECT count(*) FILTER(WHERE signal<>'unknown') AS judged,count(*) FILTER(WHERE signal='positive') AS positive,count(*) FILTER(WHERE signal='mixed') AS mixed,
 count(*) FILTER(WHERE signal='negative') AS negative,count(*) FILTER(WHERE signal='unknown') AS cant_tell
 FROM verdicts WHERE source='judged.v1'
), deliberate AS (
 SELECT actor_id,session_id FROM receipts WHERE NOT hook AND session_id IS NOT NULL
 UNION SELECT actor_id,session_id FROM verdicts
 WHERE source='explicit.v1' AND recorded_at >= $2 AND created_at >= $2 AND session_id IS NOT NULL
 UNION SELECT s.actor_id,s.session_id FROM memory_write_candidates c JOIN memory_capture_sources s
 ON s.binding_id=c.binding_id AND s.actor_id=c.actor_id AND s.incarnation=ANY(c.source_incarnations)
 WHERE c.binding_id=$1 AND c.created_at >= $2 AND c.created_at < $3 AND c.payload IS NOT NULL
 AND c.payload#>>'{proposal,record,created_by_actor_type}' IN ('agent','user')
 AND NOT s.internal AND NOT s.excluded AND NOT s.erased AND s.session_id IS NOT NULL
 AND memory_session_binding((SELECT account_id FROM account),s.actor_id,s.session_id,$3)=$1
), corpus AS (
 SELECT count(*) FILTER(WHERE recorded_from >= $2 AND recorded_from < $3 AND revision=1) AS added,
 count(*) FILTER(WHERE recorded_from >= $2 AND recorded_from < $3 AND status IN ('archived','deleted')) AS removed
 FROM memory_item_versions WHERE binding_id=$1
)
SELECT jsonb_build_object(
 'sessions',(SELECT count(*) FROM sessions),
 'sessions_without_capture',(SELECT count(*) FROM unrecorded),
 'internal_recalls',(SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1 AND purpose='internal' AND created_at >= $2 AND created_at < $3),
 'judged_7d',(SELECT to_jsonb(j) FROM judged j),
 'injection_7d',(SELECT to_jsonb(i) FROM injection i),
 'live_quality',jsonb_build_object('daily',jsonb_build_object(
 'automatic',(SELECT metrics FROM automatic),
 'sessions_with_nonempty_recall',(SELECT count(DISTINCT (actor_id,session_id)) FROM receipts WHERE session_id IS NOT NULL AND jsonb_array_length(emitted)>0),
 'injected_rate',(SELECT count(*) FILTER(WHERE jsonb_array_length(emitted)>0)::float8/nullif(count(emitted),0) FROM receipts WHERE automatic_skip_reason IS NULL),
 'deliberate_use',jsonb_build_object('sessions_with_deliberate_use',(SELECT count(*) FROM deliberate)),
 'rerank',(SELECT jsonb_build_object('timeout_share',count(*) FILTER(WHERE rerank_timeout)::float8/nullif(count(*),0),'timeouts',count(*) FILTER(WHERE rerank_timeout),'lookups',count(*)) FROM receipts WHERE automatic_skip_reason IS NULL)),
 'causal_ab',coalesce((SELECT report FROM memory_quality_runs WHERE binding_id=$1 AND kind='causal_ab' AND (created_at < $3 OR (report->>'contract_version'='memory.causal-ab/v1' AND jsonb_typeof(report->'window_end_unix')='number' AND report->'window_end_unix' <= to_jsonb(extract(epoch FROM $3)))) ORDER BY day DESC,created_at DESC LIMIT 1),' {"status":"no_data","conclusion":"no_data"}'::jsonb)),
 'corpus',(SELECT jsonb_build_object('added',added,'removed',removed,'net_growth',added-removed) FROM corpus),
 'improvement_evidence',jsonb_build_object(
 'thresholds',(SELECT jsonb_build_object('state',state,'report',report) FROM memory_quality_runs WHERE binding_id=$1 AND kind='thresholds' AND day=($2 AT TIME ZONE 'UTC')::date),
 'audit',(SELECT jsonb_build_object('state',state,'report',report) FROM memory_quality_runs WHERE binding_id=$1 AND kind='promotion_audit' AND day=($2 AT TIME ZONE 'UTC')::date),
 'audit_job',(SELECT jsonb_build_object('state',state,'reason',reason) FROM memory_jobs WHERE binding_id=$1 AND kind='memory.auto_promotion_audit' AND created_at >= $2 AND created_at < $3 ORDER BY created_at DESC,id DESC LIMIT 1),
 'live',(SELECT jsonb_build_object('state',state,'report',report) FROM memory_quality_runs WHERE binding_id=$1 AND kind='live_v1' AND day=($2 AT TIME ZONE 'UTC')::date),
 'prior',(SELECT jsonb_build_object('state',state,'report',report) FROM memory_quality_runs WHERE binding_id=$1 AND kind='live_v1' AND day=($2 AT TIME ZONE 'UTC')::date-7),
 'archive_judged_misses',EXISTS(SELECT 1 FROM memory_maintenance_evidence WHERE binding_id=$1 AND action='archive_judged_misses' AND created_at >= $2 AND created_at < $3),
 'pulse_today',EXISTS(SELECT 1 FROM memory_quality_runs WHERE binding_id=$1 AND kind='pulse' AND state='completed' AND day=($2 AT TIME ZONE 'UTC')::date),
 'old_alarms',coalesce((SELECT jsonb_agg(code ORDER BY code) FROM (SELECT DISTINCT ON(code) code,active,first_seen FROM memory_quality_alarm_events WHERE binding_id=$1 AND changed_at<$3 ORDER BY code,changed_at DESC,id DESC) history WHERE active AND first_seen<$3-interval '7 days'),'[]'::jsonb)))
