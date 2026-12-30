-- EX-300: rate more of the memories agents were shown, with fewer calls per
-- rated memory. Automatic grading keeps its current switch position.

-- A memory version that was graded, or waits for its grade, is not queued again
-- within this time. Zero restores one grade per memory and session. A "didn't
-- help" grade covers one day at most: archiving needs five separate misses.
ALTER TABLE memory_usefulness_grading
    ADD COLUMN regrade_after interval NOT NULL DEFAULT interval '7 days'
    CHECK (regrade_after >= interval '0');

-- The sessions a delivery belongs to. A host derives one session id per
-- binding, so the global half of a lookup carries another id than the project
-- half. Both halves share the composition the service made for that lookup.
CREATE FUNCTION memory_receipt_sessions(r memory_retrieval_receipts) RETURNS TABLE(session_id uuid)
LANGUAGE sql STABLE AS $$
 SELECT r.session_id WHERE r.session_id IS NOT NULL
 UNION ALL
 SELECT p.session_id FROM memory_retrieval_receipts p
  JOIN memory_facade_bindings pb ON pb.id=p.binding_id AND pb.scope_type='project'
  JOIN memory_facade_bindings gb ON gb.id=r.binding_id AND gb.scope_type='global_user' AND gb.account_id=pb.account_id
  WHERE r.composition_id IS NOT NULL AND p.composition_id=r.composition_id AND p.actor_id=r.actor_id
   AND p.purpose='recall' AND NOT p.invalidated AND p.session_id IS NOT NULL
   AND p.session_id IS DISTINCT FROM r.session_id
$$;

-- Whether a delivery may ask for a grade now. An unfinished request covers the
-- memory version. A finished one covers it only while its verdict still counts:
-- an excluded or erased handoff frees the memory for a new grade.
CREATE FUNCTION memory_grade_due(p_account uuid, p_item text, p_revision bigint) RETURNS boolean
LANGUAGE sql STABLE AS $$
 SELECT coalesce((SELECT g.regrade_after=interval '0' OR NOT EXISTS(
   SELECT 1 FROM memory_feedback_judge_queue q
   JOIN memory_facade_bindings b ON b.id=q.binding_id AND b.account_id=p_account
   WHERE q.item_id=p_item AND q.item_revision=p_revision
    AND (q.state IN ('pending','submitted')
     OR (q.state='completed' AND EXISTS(SELECT 1 FROM memory_feedback_eligible f
      WHERE f.tenant_id=p_account AND f.receipt_id=q.receipt_id AND f.item_id=q.item_id
       AND f.item_revision=q.item_revision AND f.source='judged.v1' AND f.recorded_at>statement_timestamp()
        -CASE WHEN f.signal='negative' THEN least(g.regrade_after,interval '1 day') ELSE g.regrade_after END))))
  FROM memory_usefulness_grading g WHERE g.singleton),true)
$$;
CREATE INDEX memory_feedback_judge_item ON memory_feedback_judge_queue(item_id,item_revision);

-- A grade counts when its final handoff belongs to one of those sessions. Only
-- that clause changes: the rest of the view is kept as the previous migration
-- left it, and anything unexpected stops here. The plain comparison comes first,
-- so lookups call the function only for a linked delivery.
DO $$
DECLARE
 definition text := pg_get_viewdef('memory_feedback_eligible'::regclass);
 clause constant text := '(h.id = f.handoff_id) AND (s.actor_id = r.actor_id) AND (s.session_id = r.session_id) AND';
BEGIN
 IF cardinality(string_to_array(definition,clause))<>2 THEN
  RAISE EXCEPTION 'memory_feedback_eligible has no single handoff session clause';
 END IF;
 EXECUTE 'CREATE OR REPLACE VIEW memory_feedback_eligible AS '||replace(definition,clause,
  '(h.id = f.handoff_id) AND (s.actor_id = r.actor_id) AND (s.session_id = r.session_id
    OR (s.session_id IN (SELECT x.session_id FROM memory_receipt_sessions(r) x)
     AND NOT EXISTS(SELECT 1 FROM memory_capture_sources o WHERE o.binding_id=s.binding_id
      AND o.session_id=s.session_id AND (o.internal OR o.excluded OR o.erased)))) AND');
END $$;

-- A cached ranking must be computed again when a vote in it ends or returns.
-- memory_feedback_source_changed (memory_session_attribution) already does that
-- for a source that becomes restricted, by its own binding and session. It stays
-- as it is. The triggers below add what it cannot see: votes tied to the session
-- by a linked handoff or by the safety of a confirmed automatic lookup, sources
-- registered already restricted, lifted restrictions and invalid project
-- receipts. Each statement moves a binding once here, and a binding without such
-- a vote is neither locked nor moved. Sources and receipts are updated often for
-- other reasons, so every trigger first looks for a change.
CREATE INDEX memory_feedback_handoff ON memory_feedback(handoff_id,binding_id) WHERE handoff_id IS NOT NULL;
CREATE INDEX memory_recall_leg_session ON memory_recall_event_legs(session_id,actor_id) WHERE session_id IS NOT NULL;

-- Feedback that votes once its delivery is eligible: the filter of
-- memory_feedback_votes, without the eligibility that is changing here.
CREATE VIEW memory_feedback_castable AS
 SELECT receipt_id,binding_id,tenant_id,handoff_id FROM memory_feedback
 WHERE NOT excluded AND signal<>'unknown' AND source NOT IN ('implicit.v2','repeat_recall.v1','implicit.v1.retired');

-- The bindings with votes that depend on this session, in the three ways the
-- eligibility view reads it: the delivery's own session, the other session whose
-- handoff graded it, and any session of its confirmed automatic lookup.
CREATE FUNCTION memory_session_vote_bindings(p_binding uuid, p_actor uuid, p_session uuid) RETURNS TABLE(binding_id uuid)
LANGUAGE sql STABLE AS $$
 SELECT f.binding_id FROM memory_facade_bindings src
  JOIN memory_retrieval_receipts r ON r.actor_id=p_actor AND r.session_id=p_session
  JOIN memory_feedback_castable f ON f.receipt_id=r.id AND f.tenant_id=src.account_id
  WHERE src.id=p_binding
 UNION
 SELECT f.binding_id FROM memory_facade_bindings src
  JOIN memory_capture_sources s ON s.binding_id=src.id AND s.session_id=p_session
  JOIN memory_capture_handoffs h ON h.source_id=s.id
  JOIN memory_feedback_castable f ON f.handoff_id=h.id AND f.tenant_id=src.account_id
  JOIN memory_retrieval_receipts r ON r.id=f.receipt_id AND r.session_id IS DISTINCT FROM p_session
  WHERE src.id=p_binding
 UNION
 SELECT f.binding_id FROM memory_facade_bindings src
  JOIN memory_recall_event_legs l ON l.actor_id=p_actor AND l.session_id=p_session
  JOIN memory_recall_events e ON e.id=l.event_id AND e.account_id=src.account_id
  JOIN memory_retrieval_receipts r ON r.composition_id=e.id AND r.hook
  JOIN memory_feedback_castable f ON f.receipt_id=r.id AND f.tenant_id=src.account_id
  WHERE src.id=p_binding
$$;

-- A source may be registered already restricted, next to one that was graded.
CREATE FUNCTION memory_vote_source_added() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS(SELECT 1 FROM added n WHERE n.erased OR n.internal OR n.excluded) THEN RETURN NULL; END IF;
 UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1
 WHERE binding_id IN (SELECT v.binding_id FROM added n
  CROSS JOIN LATERAL memory_session_vote_bindings(n.binding_id,n.actor_id,n.session_id) v
  WHERE n.erased OR n.internal OR n.excluded);
 RETURN NULL;
END $$;
CREATE TRIGGER memory_vote_source_added AFTER INSERT ON memory_capture_sources
 REFERENCING NEW TABLE AS added FOR EACH STATEMENT EXECUTE FUNCTION memory_vote_source_added();

CREATE FUNCTION memory_vote_source_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS(SELECT 1 FROM after_change n JOIN before_change o ON o.id=n.id
  WHERE (n.erased OR n.internal OR n.excluded)<>(o.erased OR o.internal OR o.excluded)) THEN RETURN NULL; END IF;
 UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1
 WHERE binding_id IN (SELECT v.binding_id FROM after_change n JOIN before_change o ON o.id=n.id
  CROSS JOIN LATERAL memory_session_vote_bindings(n.binding_id,n.actor_id,n.session_id) v
  WHERE (n.erased OR n.internal OR n.excluded)<>(o.erased OR o.internal OR o.excluded));
 RETURN NULL;
END $$;
CREATE TRIGGER memory_vote_source_changed AFTER UPDATE ON memory_capture_sources
 REFERENCING OLD TABLE AS before_change NEW TABLE AS after_change
 FOR EACH STATEMENT EXECUTE FUNCTION memory_vote_source_changed();

-- An invalid project receipt makes its whole automatic lookup unsafe, and it no
-- longer links a grade to the global half of the lookup.
CREATE FUNCTION memory_vote_receipt_invalidated() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS(SELECT 1 FROM after_change p JOIN before_change o ON o.id=p.id
  WHERE p.invalidated AND NOT o.invalidated AND p.composition_id IS NOT NULL) THEN RETURN NULL; END IF;
 UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1
 WHERE binding_id IN (SELECT f.binding_id FROM after_change p JOIN before_change o ON o.id=p.id
  JOIN memory_facade_bindings pb ON pb.id=p.binding_id AND pb.scope_type='project'
  JOIN memory_retrieval_receipts r ON r.composition_id=p.composition_id
  JOIN memory_facade_bindings gb ON gb.id=r.binding_id AND gb.scope_type='global_user' AND gb.account_id=pb.account_id
  JOIN memory_feedback_castable f ON f.receipt_id=r.id AND f.tenant_id=gb.account_id
  WHERE p.invalidated AND NOT o.invalidated
   AND (r.hook OR (f.handoff_id IS NOT NULL AND r.session_id IS DISTINCT FROM p.session_id)));
 RETURN NULL;
END $$;
CREATE TRIGGER memory_vote_receipt_invalidated AFTER UPDATE ON memory_retrieval_receipts
 REFERENCING OLD TABLE AS before_change NEW TABLE AS after_change
 FOR EACH STATEMENT EXECUTE FUNCTION memory_vote_receipt_invalidated();
