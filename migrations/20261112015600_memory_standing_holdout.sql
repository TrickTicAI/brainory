-- EX-156: additive only; existing studies and assignments retain v1 semantics.
ALTER TABLE memory_causal_ab_settings ADD COLUMN policy_version text NOT NULL DEFAULT 'all-memory/v1'
 CHECK (policy_version IN ('all-memory/v1','standing-only-vs-task/v2'));
ALTER TABLE memory_causal_ab_sessions ADD COLUMN policy_version text NOT NULL DEFAULT 'all-memory/v1'
 CHECK (policy_version IN ('all-memory/v1','standing-only-vs-task/v2'));
ALTER TABLE memory_retrieval_receipts ADD COLUMN delivery_accounting jsonb;
ALTER TABLE memory_recall_events ADD COLUMN standing_only boolean NOT NULL DEFAULT false;
-- Preserve reports when an owner explicitly transitions a disabled study.
CREATE TABLE memory_causal_ab_report_history (
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 revision bigint NOT NULL, day date NOT NULL, report jsonb NOT NULL,
 PRIMARY KEY(binding_id,revision,day)
);
CREATE OR REPLACE FUNCTION memory_recall_event_safe(p_event uuid) RETURNS boolean LANGUAGE sql STABLE AS $$
 SELECT EXISTS(SELECT 1 FROM memory_recall_events e WHERE e.id=p_event
 AND EXISTS(SELECT 1 FROM memory_recall_event_legs l WHERE l.event_id=e.id AND l.binding_id=e.binding_id AND l.actor_id=e.actor_id)
 AND NOT EXISTS(SELECT 1 FROM memory_recall_event_legs l
 LEFT JOIN memory_facade_bindings b ON b.id=l.binding_id
 LEFT JOIN memory_facade_accounts a ON a.id=b.account_id
 LEFT JOIN memory_facade_authorities v ON v.id=a.authority_id
 LEFT JOIN memory_facade_grants g ON g.binding_id=l.binding_id AND g.actor_id=l.actor_id
 LEFT JOIN memory_item_store_state st ON st.binding_id=l.binding_id
 WHERE l.event_id=e.id AND (
 b.account_id IS DISTINCT FROM e.account_id OR b.revoked_at IS NOT NULL OR b.revision<>l.binding_revision
 OR a.revoked_at IS NOT NULL OR v.revoked_at IS NOT NULL
 OR g.id IS NULL OR g.revoked_at IS NOT NULL OR g.revision<>l.grant_revision
 OR NOT security_authority_current(g.security_generation)
 OR st.mode='off'
 OR to_jsonb(st.policy_epochs) IS DISTINCT FROM l.fence->'policy_epochs'
 OR to_jsonb(st.permission_revision) IS DISTINCT FROM l.fence->'permission_revision'
 OR to_jsonb(st.deletion_watermark) IS DISTINCT FROM l.fence->'deletion_watermark'
 OR EXISTS(SELECT 1 FROM memory_capture_sources s JOIN memory_facade_bindings sb ON sb.id=s.binding_id
 WHERE sb.account_id=e.account_id AND s.actor_id=l.actor_id AND s.session_id=l.session_id
 AND (s.erased OR s.excluded OR s.internal OR (sb.scope_type='project' AND sb.id<>e.binding_id)))
 OR EXISTS(SELECT 1 FROM memory_retrieval_receipts r JOIN memory_facade_bindings rb ON rb.id=r.binding_id
 WHERE rb.account_id=e.account_id AND r.actor_id=l.actor_id AND r.session_id=l.session_id
 AND rb.scope_type='project' AND rb.id<>e.binding_id)
 OR e.automatic AND EXISTS(SELECT 1 FROM memory_causal_ab_sessions c WHERE c.binding_id=l.binding_id
 AND c.actor_id=l.actor_id AND c.session_id=l.session_id AND c.enrolled AND c.holdout
 AND NOT (e.standing_only AND c.policy_version='standing-only-vs-task/v2'))))
 AND NOT EXISTS(SELECT 1 FROM memory_retrieval_receipts r WHERE r.composition_id=e.id
 AND (r.invalidated OR r.withheld OR r.purpose<>'recall')))
$$;
