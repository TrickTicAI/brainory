-- EX-108: measurement only. No historic rows are relabelled or backfilled.
CREATE TABLE memory_recall_events (
 id uuid PRIMARY KEY,
 ticket_hash text NOT NULL,
 account_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
 actor_id uuid NOT NULL,
 client_event_id uuid NOT NULL,
 automatic boolean NOT NULL,
 diagnostic boolean NOT NULL DEFAULT false,
 expected_legs integer NOT NULL CHECK(expected_legs IN (1,2)),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 acknowledged_at timestamptz,
 UNIQUE(binding_id,actor_id,client_event_id)
);
CREATE TABLE memory_recall_event_legs (
 event_id uuid NOT NULL REFERENCES memory_recall_events(id) ON DELETE CASCADE,
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
 actor_id uuid NOT NULL,
 session_id uuid,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 grant_revision bigint NOT NULL,
 binding_revision bigint NOT NULL,
 fence jsonb NOT NULL,
 PRIMARY KEY(event_id,binding_id)
);
ALTER TABLE memory_recall_observations ADD COLUMN composition_id uuid REFERENCES memory_recall_events(id);
ALTER TABLE memory_retrieval_receipts ADD COLUMN composition_id uuid REFERENCES memory_recall_events(id);
CREATE INDEX memory_recall_observation_composition ON memory_recall_observations(composition_id,binding_id);
CREATE INDEX memory_recall_receipt_composition ON memory_retrieval_receipts(composition_id,binding_id);
CREATE INDEX memory_recall_event_window ON memory_recall_events(binding_id,created_at);

-- Fail closed on current revocation, source exclusion, conflicting project
-- mappings and invalidated/withheld receipts, even after an acknowledgement.
CREATE FUNCTION memory_recall_event_safe(p_event uuid) RETURNS boolean LANGUAGE sql STABLE AS $$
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
 OR EXISTS(SELECT 1 FROM memory_causal_ab_sessions c WHERE c.binding_id=l.binding_id
 AND c.actor_id=l.actor_id AND c.session_id=l.session_id AND c.enrolled AND c.holdout)))
 AND NOT EXISTS(SELECT 1 FROM memory_retrieval_receipts r WHERE r.composition_id=e.id
 AND (r.invalidated OR r.withheld OR r.purpose<>'recall')))
$$;

CREATE FUNCTION memory_recall_event_units(p_binding uuid,p_to timestamptz)
RETURNS TABLE(event_id uuid,automatic boolean,diagnostic boolean,safe boolean,expected_legs integer,
 observed_legs bigint,failed_legs bigint,unfinished_legs bigint,degraded_legs bigint,skipped_legs bigint,
 selected_legs bigint,boundary boolean,startup boolean,state_error boolean,outside_boundary boolean,
 acknowledged boolean,outcome text) LANGUAGE sql STABLE AS $$
 WITH leg AS (
 SELECT e.id,e.automatic,e.diagnostic,e.expected_legs,e.acknowledged_at,
 l.binding_id,
 EXISTS(SELECT 1 FROM memory_recall_observations o WHERE o.composition_id=e.id AND o.created_at<p_to AND o.binding_id=l.binding_id AND o.outcome='failed' AND o.finished_at<p_to) failed,
 EXISTS(SELECT 1 FROM memory_recall_observations o WHERE o.composition_id=e.id AND o.created_at<p_to AND o.binding_id=l.binding_id AND o.outcome='degraded' AND o.finished_at<p_to) degraded,
 EXISTS(SELECT 1 FROM memory_recall_observations o WHERE o.composition_id=e.id AND o.created_at<p_to AND o.binding_id=l.binding_id AND (o.outcome IS NULL OR o.finished_at>=p_to)) pending,
 EXISTS(SELECT 1 FROM memory_retrieval_receipts r WHERE r.composition_id=e.id AND r.created_at<p_to AND r.binding_id=l.binding_id AND r.automatic_skip_reason IS NOT NULL)
 AND NOT EXISTS(SELECT 1 FROM memory_retrieval_receipts r WHERE r.composition_id=e.id AND r.created_at<p_to AND r.binding_id=l.binding_id AND r.automatic_skip_reason IS NULL) skipped,
 EXISTS(SELECT 1 FROM memory_retrieval_receipts r WHERE r.composition_id=e.id AND r.created_at<p_to AND r.binding_id=l.binding_id) receipt,
 EXISTS(SELECT 1 FROM memory_retrieval_receipts r WHERE r.composition_id=e.id AND r.created_at<p_to AND r.binding_id=l.binding_id AND jsonb_array_length(r.selection)>0 AND r.automatic_skip_reason IS NULL) selected,
 EXISTS(SELECT 1 FROM memory_recall_observations o WHERE o.composition_id=e.id AND o.created_at<p_to AND o.automatic_trigger='task_boundary'
 UNION ALL SELECT 1 FROM memory_retrieval_receipts r WHERE r.composition_id=e.id AND r.created_at<p_to AND r.automatic_trigger='task_boundary') boundary,
 EXISTS(SELECT 1 FROM memory_retrieval_receipts r WHERE r.composition_id=e.id AND r.created_at<p_to AND r.automatic_trigger='startup') startup,
 EXISTS(SELECT 1 FROM memory_retrieval_receipts r WHERE r.composition_id=e.id AND r.created_at<p_to AND r.automatic_skip_reason IN ('state_unavailable','missing_session','unsupported_trigger')) state_error,
 EXISTS(SELECT 1 FROM memory_retrieval_receipts r WHERE r.composition_id=e.id AND r.created_at<p_to AND jsonb_array_length(r.selection)>0 AND r.automatic_trigger NOT IN ('task_boundary','startup')) outside_boundary
 FROM memory_recall_events e LEFT JOIN memory_recall_event_legs l ON l.event_id=e.id AND l.created_at<p_to
 WHERE e.binding_id=p_binding AND e.created_at>=p_to-interval '24 hours' AND e.created_at<p_to
 ), totals AS (
 SELECT id,automatic,diagnostic,memory_recall_event_safe(id) safe,expected_legs,
 count(binding_id) observed,count(*) FILTER(WHERE failed) failed,
 greatest(expected_legs-count(binding_id),0)+count(*) FILTER(WHERE binding_id IS NOT NULL AND (pending OR NOT receipt AND NOT failed)) unfinished,
 count(*) FILTER(WHERE degraded) degraded,count(*) FILTER(WHERE skipped) skipped,
 count(*) FILTER(WHERE selected) selected,bool_or(boundary) boundary,bool_or(startup) startup,
 bool_or(state_error) state_error,bool_or(outside_boundary) outside_boundary,coalesce(acknowledged_at<p_to,false) acknowledged
 FROM leg GROUP BY id,automatic,diagnostic,expected_legs,acknowledged_at
 ) SELECT *,CASE WHEN NOT safe THEN 'unknown' WHEN failed>0 THEN 'failed'
 WHEN unfinished>0 THEN 'unfinished' WHEN skipped=expected_legs THEN 'skipped'
 WHEN degraded>0 THEN 'degraded' ELSE 'succeeded' END FROM totals
$$;
CREATE FUNCTION memory_recall_event_health(p_binding uuid,p_to timestamptz) RETURNS jsonb LANGUAGE sql STABLE AS $$
 SELECT jsonb_build_object('event_contract','memory.recall-event/v1',
 'composed_events',count(*) FILTER(WHERE NOT diagnostic),
 'diagnostic_events',count(*) FILTER(WHERE diagnostic),
 'composed_failed',count(*) FILTER(WHERE NOT diagnostic AND outcome='failed'),
 'composed_unfinished',count(*) FILTER(WHERE NOT diagnostic AND outcome='unfinished'),
 'composed_unknown',count(*) FILTER(WHERE NOT diagnostic AND outcome='unknown'),
 'composed_skipped',count(*) FILTER(WHERE NOT diagnostic AND outcome='skipped'),
 'composed_successful',count(*) FILTER(WHERE NOT diagnostic AND outcome IN ('succeeded','degraded')),
 'composed_degraded',count(*) FILTER(WHERE NOT diagnostic AND outcome='degraded'),
 'output_acknowledged',count(*) FILTER(WHERE NOT diagnostic AND safe AND acknowledged AND outcome IN ('succeeded','degraded')),
 'selected_without_ack',count(*) FILTER(WHERE NOT diagnostic AND safe AND selected_legs>0 AND NOT acknowledged),
 'leg_observed',coalesce(sum(observed_legs) FILTER(WHERE safe AND NOT diagnostic),0),
 'leg_skipped',coalesce(sum(skipped_legs) FILTER(WHERE safe AND NOT diagnostic),0),
 'leg_selected',coalesce(sum(selected_legs) FILTER(WHERE safe AND NOT diagnostic),0),
 'leg_failed',coalesce(sum(failed_legs) FILTER(WHERE safe AND NOT diagnostic),0),
 'leg_unfinished',coalesce(sum(unfinished_legs) FILTER(WHERE safe AND NOT diagnostic),0),
 'leg_degraded',coalesce(sum(degraded_legs) FILTER(WHERE safe AND NOT diagnostic),0),
 'composed_state_errors',count(*) FILTER(WHERE safe AND NOT diagnostic AND state_error),
 'composed_outside_boundary',count(*) FILTER(WHERE safe AND NOT diagnostic AND outside_boundary),
 'eligible_boundaries',count(*) FILTER(WHERE safe AND NOT diagnostic AND boundary AND outcome<>'skipped'),
 'acknowledged_nonempty_boundaries',count(*) FILTER(WHERE safe AND NOT diagnostic AND boundary AND acknowledged AND selected_legs>0 AND outcome IN ('succeeded','degraded')))
 FROM memory_recall_event_units(p_binding,p_to) WHERE automatic
$$;
