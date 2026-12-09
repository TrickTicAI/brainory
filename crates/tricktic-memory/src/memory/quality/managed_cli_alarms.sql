INSERT INTO memory_quality_alarms(binding_id,code,active)
SELECT b.id,'managed_cli_check_stale',
       coalesce(bool_or(c.account_id IS NOT NULL AND
         coalesce((c.state->>'checked')::bigint,extract(epoch FROM b.registered_at)::bigint)
         < extract(epoch FROM clock_timestamp())::bigint-10800),false)
FROM memory_facade_bindings b
JOIN memory_facade_accounts a ON a.id=b.account_id AND a.revoked_at IS NULL
JOIN memory_item_store_state s ON s.binding_id=b.id AND s.fixture_only=$1 AND s.restore_ready
LEFT JOIN memory_managed_clis c ON c.account_id=b.account_id
WHERE b.revoked_at IS NULL
  AND (c.account_id IS NOT NULL OR EXISTS(
    SELECT 1 FROM memory_quality_alarms q WHERE q.binding_id=b.id AND q.code='managed_cli_check_stale'))
GROUP BY b.id
ON CONFLICT(binding_id,code) DO UPDATE SET
 active=excluded.active,
 first_seen=CASE WHEN NOT memory_quality_alarms.active AND excluded.active
                 THEN clock_timestamp() ELSE memory_quality_alarms.first_seen END,
 changed_at=clock_timestamp()
WHERE memory_quality_alarms.active<>excluded.active
