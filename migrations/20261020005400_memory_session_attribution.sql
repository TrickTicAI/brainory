-- EX-54: content-free ownership for a session across global/project receipts.
-- Prefer its project capture, then a project lookup, then its global binding.
-- Ties are deterministic and include actor/account, never session UUID alone.
CREATE FUNCTION memory_session_binding(p_account uuid, p_actor uuid, p_session uuid, p_before timestamptz)
RETURNS uuid LANGUAGE sql STABLE AS $$
 SELECT binding_id FROM (
  SELECT s.binding_id,b.scope_type,0 AS source,s.registered_at AS at
  FROM memory_capture_sources s JOIN memory_facade_bindings b ON b.id=s.binding_id
  WHERE b.account_id=p_account AND s.actor_id=p_actor AND s.session_id=p_session AND s.registered_at<p_before
  UNION ALL
  SELECT r.binding_id,b.scope_type,1,r.created_at
  FROM memory_retrieval_receipts r JOIN memory_facade_bindings b ON b.id=r.binding_id
  WHERE b.account_id=p_account AND r.actor_id=p_actor AND r.session_id=p_session AND r.created_at<p_before
   AND r.purpose='recall' AND NOT r.invalidated
 ) candidates ORDER BY (scope_type='project') DESC,source,at,binding_id LIMIT 1
$$;
CREATE INDEX memory_retrieval_session_actor ON memory_retrieval_receipts(actor_id,session_id,created_at) WHERE session_id IS NOT NULL;
CREATE INDEX memory_capture_session_actor ON memory_capture_sources(actor_id,session_id,registered_at);

CREATE OR REPLACE VIEW memory_feedback_eligible AS
 SELECT f.*,r.query_cluster,r.session_id,r.created_at AS injected_at
 FROM memory_feedback f JOIN memory_retrieval_receipts r ON r.id=f.receipt_id AND r.binding_id=f.binding_id
 JOIN memory_item_versions v ON v.tenant_id=f.tenant_id AND v.id=f.item_id AND v.binding_id=f.binding_id
 WHERE NOT f.excluded AND NOT r.invalidated AND r.learning_allowed AND NOT r.withheld
 AND r.purpose='recall' AND f.source<>'implicit.v1.retired' AND v.payload IS NOT NULL
 AND v.status<>'deleted' AND v.revision=f.item_revision
 AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=v.tenant_id AND e.lineage_id=v.lineage_id)
 AND (r.session_id IS NULL OR NOT EXISTS(SELECT 1 FROM memory_capture_sources s
    JOIN memory_facade_bindings b ON b.id=s.binding_id WHERE b.account_id=f.tenant_id AND s.actor_id=r.actor_id AND s.session_id=r.session_id AND (s.internal OR s.excluded OR s.erased)))
 AND (f.handoff_id IS NULL OR EXISTS(SELECT 1 FROM memory_capture_handoffs h
    JOIN memory_capture_sources s ON s.id=h.source_id WHERE h.id=f.handoff_id
    AND s.actor_id=r.actor_id AND s.session_id=r.session_id AND EXISTS(SELECT 1 FROM memory_facade_bindings b JOIN memory_facade_bindings rb ON rb.id=r.binding_id WHERE b.id=s.binding_id AND b.account_id=f.tenant_id AND (b.id=rb.id OR (b.scope_type='project' AND rb.scope_type='global_user' AND rb.account_id=b.account_id))) AND h.payload IS NOT NULL AND NOT s.internal AND NOT s.excluded AND NOT s.erased));

-- A global item's erasure must also scrub the project job containing its
-- evidence. Ordinary same-binding erasure is still handled by existing hooks.
CREATE FUNCTION memory_global_feedback_erased() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_jobs j SET state=CASE WHEN state='succeeded' THEN state ELSE 'cancelled' END,
 reason='policy',payload=NULL,reference=NULL,request_mac=NULL,lease=NULL,lease_until=NULL
 WHERE j.kind='memory.usefulness_judge'
 AND j.binding_id IN (SELECT id FROM memory_facade_bindings WHERE account_id=NEW.tenant_id)
 AND (NEW.lineage_id=ANY(j.lineages) OR NEW.source_incarnation=ANY(j.incarnations));
 UPDATE memory_provider_usage SET response=NULL,request_mac=NULL,
 state=CASE WHEN state='succeeded' THEN state ELSE 'cancelled' END
 WHERE tenant_id=NEW.tenant_id AND surface='memory.usefulness_judge'
 AND (NEW.lineage_id=ANY(lineages) OR NEW.source_incarnation=ANY(incarnations));
 UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1
 WHERE binding_id IN (SELECT DISTINCT r.binding_id FROM memory_retrieval_receipts r
 JOIN memory_facade_bindings b ON b.id=r.binding_id JOIN memory_capture_sources s
 ON s.actor_id=r.actor_id AND s.session_id=r.session_id
 WHERE b.account_id=NEW.tenant_id AND s.binding_id=NEW.binding_id
 AND (s.lineage=NEW.lineage_id OR s.incarnation=NEW.source_incarnation));
 RETURN NEW;
END $$;
CREATE TRIGGER memory_global_feedback_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_global_feedback_erased();

CREATE OR REPLACE FUNCTION memory_feedback_source_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.erased OR NEW.internal OR NEW.excluded THEN
  UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1
  WHERE binding_id=NEW.binding_id OR binding_id IN (
   SELECT r.binding_id FROM memory_retrieval_receipts r
   JOIN memory_facade_bindings b ON b.id=r.binding_id
   JOIN memory_facade_bindings src ON src.id=NEW.binding_id AND src.account_id=b.account_id
   WHERE r.actor_id=NEW.actor_id AND r.session_id=NEW.session_id);
 END IF;
 RETURN NEW;
END $$;
