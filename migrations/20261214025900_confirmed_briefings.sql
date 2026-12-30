-- Positions are one-based references into this receipt's original selection.
-- No second ID store survives erasure. NULL is unmeasured, {} confirmed empty.
ALTER TABLE memory_retrieval_receipts
 ADD COLUMN emitted_positions integer[],
 ADD COLUMN confirmed_at timestamptz,
 ADD CONSTRAINT memory_output_pair CHECK ((emitted_positions IS NULL) = (confirmed_at IS NULL));

-- Keep deliberate recall semantics. Recheck current attribution even for a
-- previously confirmed composition. Historical windows exclude late acks.
CREATE FUNCTION memory_output_items(r memory_retrieval_receipts, cutoff timestamptz DEFAULT 'infinity')
RETURNS jsonb LANGUAGE sql STABLE AS $$
 SELECT CASE WHEN r.invalidated OR r.withheld THEN NULL
   WHEN NOT r.hook THEN r.selection
   WHEN r.confirmed_at < cutoff AND r.selection IS NOT NULL
    AND (r.composition_id IS NULL OR EXISTS(SELECT 1 FROM memory_recall_events e WHERE e.id=r.composition_id AND NOT e.diagnostic AND memory_recall_event_safe(e.id)))
   THEN (SELECT coalesce(jsonb_agg(r.selection->(pos-1) ORDER BY pos),'[]'::jsonb)
         FROM unnest(r.emitted_positions) pos) END
$$;

-- Preserve all eligibility fences and diagnostic history. Automatic ratings
-- need an exact appearance. Proxy observations never cast ranking votes.
CREATE OR REPLACE VIEW memory_feedback_eligible AS
 SELECT f.*,r.query_cluster,r.session_id,r.created_at AS injected_at
 FROM memory_feedback f JOIN memory_retrieval_receipts r ON r.id=f.receipt_id AND r.binding_id=f.binding_id
 JOIN memory_item_versions v ON v.tenant_id=f.tenant_id AND v.id=f.item_id AND v.binding_id=f.binding_id
 WHERE (NOT r.hook OR memory_output_items(r) @> jsonb_build_array(jsonb_build_object('id',f.item_id,'revision',f.item_revision)))
 AND NOT f.excluded AND NOT r.invalidated AND r.learning_allowed AND NOT r.withheld
 AND r.purpose='recall' AND f.source<>'implicit.v1.retired' AND v.payload IS NOT NULL
 AND v.status<>'deleted' AND v.revision=f.item_revision
 AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=v.tenant_id AND e.lineage_id=v.lineage_id)
 AND (r.session_id IS NULL OR NOT EXISTS(SELECT 1 FROM memory_capture_sources s
    JOIN memory_facade_bindings b ON b.id=s.binding_id WHERE b.account_id=f.tenant_id AND s.actor_id=r.actor_id AND s.session_id=r.session_id AND (s.internal OR s.excluded OR s.erased)))
 AND (f.handoff_id IS NULL OR EXISTS(SELECT 1 FROM memory_capture_handoffs h
    JOIN memory_capture_sources s ON s.id=h.source_id WHERE h.id=f.handoff_id
    AND s.actor_id=r.actor_id AND s.session_id=r.session_id AND EXISTS(SELECT 1 FROM memory_facade_bindings b JOIN memory_facade_bindings rb ON rb.id=r.binding_id WHERE b.id=s.binding_id AND b.account_id=f.tenant_id AND (b.id=rb.id OR (b.scope_type='project' AND rb.scope_type='global_user' AND rb.account_id=b.account_id))) AND h.payload IS NOT NULL AND NOT s.internal AND NOT s.excluded AND NOT s.erased));

CREATE OR REPLACE VIEW memory_feedback_votes AS
 SELECT f.* FROM memory_feedback_eligible f WHERE f.source NOT IN ('implicit.v2','repeat_recall.v1') AND f.signal<>'unknown'
 AND NOT EXISTS(SELECT 1 FROM memory_feedback_eligible stronger
 WHERE stronger.source NOT IN ('implicit.v2','repeat_recall.v1') AND stronger.binding_id=f.binding_id AND stronger.receipt_id=f.receipt_id
 AND stronger.item_id=f.item_id AND stronger.signal<>'unknown'
 AND memory_feedback_weight(stronger.source)>memory_feedback_weight(f.source));

-- An event-level v1 acknowledgement alone cannot certify a nonempty output.
CREATE OR REPLACE FUNCTION memory_recall_event_health(p_binding uuid,p_to timestamptz) RETURNS jsonb LANGUAGE sql STABLE AS $$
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
 'acknowledged_nonempty_boundaries',count(*) FILTER(WHERE safe AND NOT diagnostic AND boundary AND acknowledged AND EXISTS(
    SELECT 1 FROM memory_retrieval_receipts r WHERE r.composition_id=u.event_id
    AND r.confirmed_at<p_to AND cardinality(r.emitted_positions)>0) AND outcome IN ('succeeded','degraded')))
 FROM memory_recall_event_units(p_binding,p_to) u WHERE automatic
$$;
