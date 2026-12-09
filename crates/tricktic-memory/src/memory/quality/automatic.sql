-- Receipt alarm remains a 20 eligible-receipt rule; new callbacks deduplicate
-- by authorized event + leg. The event denominator is reported separately.
WITH account AS (SELECT account_id FROM memory_facade_bindings WHERE id=$1), eligible AS (
 SELECT DISTINCT ON (coalesce(r.composition_id,r.id),r.binding_id) r.*
 FROM memory_retrieval_receipts r JOIN memory_facade_bindings b ON b.id=r.binding_id
 LEFT JOIN memory_recall_events e ON e.id=r.composition_id
 WHERE b.account_id=(SELECT account_id FROM account)
 AND r.created_at >= $2-interval '24 hours' AND r.created_at < $2
 AND r.hook AND r.purpose='recall' AND NOT r.invalidated AND NOT r.withheld
 AND ((r.composition_id IS NOT NULL AND e.binding_id=$1 AND NOT e.diagnostic AND memory_recall_event_safe(e.id))
 OR (r.composition_id IS NULL AND (r.binding_id=$1 OR b.scope_type='global_user')
 AND (r.session_id IS NULL AND r.binding_id=$1 OR memory_session_binding(b.account_id,r.actor_id,r.session_id,$2)=$1)))
 AND NOT EXISTS(SELECT 1 FROM memory_capture_sources s JOIN memory_facade_bindings sb ON sb.id=s.binding_id
 WHERE sb.account_id=b.account_id AND s.actor_id=r.actor_id AND s.session_id=r.session_id
 AND (s.erased OR s.excluded OR s.internal))
 ORDER BY coalesce(r.composition_id,r.id),r.binding_id,(r.automatic_skip_reason IS NULL) DESC,r.created_at,r.id
)
SELECT count(*) FILTER(WHERE automatic_skip_reason IS NULL),
 count(*) FILTER(WHERE automatic_skip_reason IS NULL AND jsonb_array_length(selection)>0),
 count(*) FILTER(WHERE automatic_skip_reason IS NOT NULL) FROM eligible
