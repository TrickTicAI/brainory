-- EX-21: recover only session evidence retained by the original request.
-- Applying this to live receipts is part of an owner-approved install only.
-- No timestamp, workspace, actor-only or nearest-session inference is allowed.
UPDATE memory_retrieval_receipts r
SET session_id = s.session_id
FROM memory_capture_sources s
WHERE r.session_id IS NULL
  AND r.purpose = 'recall' AND NOT r.invalidated AND NOT r.withheld
  AND s.binding_id = r.binding_id AND s.actor_id = r.actor_id
  AND NOT s.erased AND NOT s.internal AND NOT s.excluded
  AND s.session_id = CASE
    WHEN r.recall_request->>'session_id' ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
    THEN (r.recall_request->>'session_id')::uuid
    ELSE NULL END
  AND NOT EXISTS (
    SELECT 1 FROM memory_capture_sources blocked
    WHERE blocked.binding_id = r.binding_id AND blocked.session_id = s.session_id
      AND (blocked.erased OR blocked.internal OR blocked.excluded)
  );
