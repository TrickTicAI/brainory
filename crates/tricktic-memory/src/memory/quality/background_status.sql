WITH waiting AS (
 SELECT created_at FROM memory_jobs WHERE binding_id=$1 AND state IN ('queued','running') AND reference->>'purpose'='learning'
 AND (kind<>'memory.usefulness_judge' OR (SELECT enabled FROM memory_usefulness_grading WHERE singleton))
 UNION ALL SELECT created_at FROM memory_learning_queue WHERE binding_id=$1 AND state='pending' AND expires_at>clock_timestamp()
 UNION ALL SELECT created_at FROM memory_feedback_judge_queue WHERE binding_id=$1 AND state='pending'
 AND (SELECT enabled FROM memory_usefulness_grading WHERE singleton)
), last_call AS (
 SELECT max(created_at) last_success FROM memory_provider_usage
 WHERE binding_id=$1 AND purpose='learning' AND state='succeeded'
)
SELECT jsonb_build_object(
 'waiting',(SELECT count(*) FROM waiting),
 'last_success_at',last_success,
 'stalled',EXISTS(SELECT 1 FROM waiting WHERE created_at<clock_timestamp()-interval '1 hour')
     AND (last_success IS NULL OR last_success<clock_timestamp()-interval '1 hour'),
 'paused_accounts',(SELECT coalesce(jsonb_agg(jsonb_build_object('provider',p.provider,'until',p.paused_until,'reset_known',p.reset_known)),'[]')
   FROM memory_background_accounts p JOIN memory_facade_bindings b ON b.account_id=p.tenant_id
   LEFT JOIN memory_provider_account_credentials c ON c.tenant_id=p.tenant_id AND c.provider=p.provider
   WHERE b.id=$1 AND p.paused_until IS NOT NULL AND p.credential_revision=coalesce(c.revision,0) AND NOT coalesce(c.revoked,false)))
FROM last_call
