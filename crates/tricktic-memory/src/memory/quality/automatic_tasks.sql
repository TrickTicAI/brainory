-- Count each task prompt once across its project/global legs, including failed
-- attempts. Older clients have no event identity and are explicitly unmeasured.
WITH account AS (SELECT account_id FROM memory_facade_bindings WHERE id=$1), events AS (
 SELECT r.binding_id,r.actor_id,r.session_id,r.created_at,r.automatic_event_id,
 r.automatic_trigger,r.automatic_skip_reason,jsonb_array_length(r.selection)>0 AS nonempty
 FROM memory_retrieval_receipts r
 WHERE r.composition_id IS NULL AND r.hook AND r.purpose='recall' AND NOT r.invalidated AND NOT r.withheld
 AND r.created_at >= $2-interval '24 hours' AND r.created_at < $2
 UNION ALL
 SELECT o.binding_id,o.actor_id,o.session_id,o.created_at,o.automatic_event_id,
 o.automatic_trigger,NULL::text,false
 FROM memory_recall_observations o
 WHERE o.composition_id IS NULL AND o.automatic AND o.automatic_trigger IN ('task_prompt','task_boundary','startup')
 AND o.created_at >= $2-interval '24 hours' AND o.created_at < $2
 AND NOT EXISTS(SELECT 1 FROM memory_retrieval_receipts r
 WHERE r.binding_id=o.binding_id AND r.actor_id=o.actor_id
 AND r.session_id IS NOT DISTINCT FROM o.session_id AND r.automatic_event_id=o.automatic_event_id
 AND (r.purpose<>'recall' OR r.invalidated OR r.withheld))
), eligible AS (
 SELECT e.* FROM events e JOIN memory_facade_bindings b ON b.id=e.binding_id
 WHERE b.account_id=(SELECT account_id FROM account)
 AND (e.binding_id=$1 OR b.scope_type='global_user')
 AND (e.session_id IS NULL AND e.binding_id=$1 OR memory_session_binding(b.account_id,e.actor_id,e.session_id,$2)=$1)
 AND NOT EXISTS(SELECT 1 FROM memory_causal_ab_sessions c JOIN memory_facade_bindings cb ON cb.id=c.binding_id
 WHERE cb.account_id=b.account_id AND c.actor_id=e.actor_id AND c.session_id=e.session_id AND c.enrolled AND c.holdout)
 AND NOT EXISTS(SELECT 1 FROM memory_capture_sources s JOIN memory_facade_bindings sb ON sb.id=s.binding_id
 WHERE sb.account_id=b.account_id AND s.actor_id=e.actor_id AND s.session_id=e.session_id
 AND (s.erased OR s.excluded OR s.internal))
), totals AS (
 SELECT count(DISTINCT (actor_id,session_id,automatic_event_id)) FILTER(WHERE automatic_event_id IS NOT NULL AND automatic_trigger='task_prompt') AS task_prompts,
 count(DISTINCT (actor_id,session_id,automatic_event_id)) FILTER(WHERE automatic_event_id IS NOT NULL AND automatic_trigger='task_prompt' AND nonempty) AS task_nonempty,
 count(DISTINCT (actor_id,session_id,automatic_event_id)) FILTER(WHERE automatic_event_id IS NOT NULL AND automatic_trigger='startup') AS startup_events,
 count(DISTINCT (actor_id,session_id,automatic_event_id)) FILTER(WHERE automatic_event_id IS NOT NULL AND automatic_trigger='task_boundary') AS boundary_events,
 count(DISTINCT (actor_id,session_id,automatic_event_id)) FILTER(WHERE automatic_event_id IS NOT NULL AND automatic_trigger='task_boundary' AND nonempty) AS boundary_nonempty,
 count(*) FILTER(WHERE automatic_skip_reason IN ('state_unavailable','missing_session','unsupported_trigger')) AS boundary_state_failures,
 count(*) FILTER(WHERE nonempty AND automatic_trigger IS DISTINCT FROM 'task_boundary' AND automatic_trigger IS DISTINCT FROM 'startup') AS out_of_boundary_injections,
 count(*) FILTER(WHERE automatic_event_id IS NULL OR automatic_trigger IS NULL) AS unclassified_receipts
 FROM eligible
)
SELECT memory_recall_event_health($1,$2) || to_jsonb(t) || jsonb_build_object('task_injection_rate',task_nonempty::float8/nullif(task_prompts,0),
 'boundary_injection_rate',boundary_nonempty::float8/nullif(boundary_events,0),
 'legacy_boundary_events',boundary_events,
 'boundary_state_failures',boundary_state_failures+coalesce((memory_recall_event_health($1,$2)->>'composed_state_errors')::bigint,0),
 'out_of_boundary_injections',out_of_boundary_injections+coalesce((memory_recall_event_health($1,$2)->>'composed_outside_boundary')::bigint,0),
 'boundary_events',boundary_events+coalesce((memory_recall_event_health($1,$2)->>'eligible_boundaries')::bigint,0),
 'legacy_attribution','actor_session_v1_selection_not_output',
 'legacy_unknown_events',(SELECT count(*) FROM memory_recall_observations o WHERE o.binding_id=$1 AND o.automatic AND o.composition_id IS NULL AND o.created_at >= $2-interval '24 hours' AND o.created_at < $2)) FROM totals t
