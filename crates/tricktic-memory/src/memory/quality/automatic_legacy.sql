-- One project's eligible hook receipts, including attributed global lookups.
-- Holdout, replay, internal/excluded/erased sessions are not failed injections.
WITH account AS (SELECT account_id FROM memory_facade_bindings WHERE id=$1)
SELECT count(*) FILTER(WHERE r.automatic_skip_reason IS NULL),
 count(*) FILTER(WHERE r.automatic_skip_reason IS NULL AND jsonb_array_length(r.selection)>0),
 count(*) FILTER(WHERE r.automatic_skip_reason IS NOT NULL)
FROM memory_retrieval_receipts r JOIN memory_facade_bindings b ON b.id=r.binding_id
WHERE b.account_id=(SELECT account_id FROM account)
AND (r.binding_id=$1 OR b.scope_type='global_user')
AND (r.session_id IS NULL AND r.binding_id=$1 OR memory_session_binding(b.account_id,r.actor_id,r.session_id,$2)=$1)
AND r.created_at >= $2-interval '24 hours' AND r.created_at < $2
AND r.hook AND r.purpose='recall' AND NOT r.invalidated AND NOT r.withheld
AND NOT EXISTS(SELECT 1 FROM memory_capture_sources s JOIN memory_facade_bindings sb ON sb.id=s.binding_id
 WHERE sb.account_id=b.account_id AND s.actor_id=r.actor_id AND s.session_id=r.session_id
 AND (s.erased OR s.excluded OR s.internal))
