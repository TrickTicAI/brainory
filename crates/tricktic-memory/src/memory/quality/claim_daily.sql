WITH due AS (
    SELECT pending.binding_id
    FROM memory_scorecard_schedule pending
    JOIN memory_item_store_state state USING (binding_id)
    JOIN memory_facade_bindings b ON b.id = pending.binding_id
    WHERE state.fixture_only = $1 AND state.restore_ready AND b.revoked_at IS NULL
      AND pending.next_at <= $2 AND pending.day < ($2 AT TIME ZONE 'UTC')::date
      AND memory_first_quality_activity(pending.binding_id,
            $2::timestamptz - interval '30 days', $2) IS NOT NULL
    ORDER BY pending.next_at, pending.binding_id
    LIMIT 64 FOR UPDATE OF pending SKIP LOCKED
)
UPDATE memory_scorecard_schedule q
SET generation = generation + 1, next_at = $2 + interval '5 minutes', last_state = 'running'
FROM due WHERE q.binding_id = due.binding_id
-- Keep eligible days missed during downtime. When the cursor points into an
-- idle interval, jump to the first subsequent use (at most yesterday, the
-- latest complete day). A failed attempt leaves the stored cursor intact.
RETURNING q.binding_id, greatest(q.day, least(
    (memory_first_quality_activity(q.binding_id,
        ((q.day + 1)::timestamp AT TIME ZONE 'UTC') - interval '30 days', $2)
        AT TIME ZONE 'UTC')::date,
    ($2 AT TIME ZONE 'UTC')::date - 1)), q.generation
