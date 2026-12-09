-- Actual use only. Internal replays and capture boundary heartbeats must not
-- make an otherwise idle binding eligible for another daily evaluation.
CREATE FUNCTION memory_first_quality_activity(project uuid, since_at timestamptz, through_at timestamptz)
RETURNS timestamptz LANGUAGE sql STABLE AS $$
 SELECT least(
   (SELECT min(created_at) FROM memory_recall_observations
    WHERE binding_id = project AND created_at BETWEEN since_at AND through_at),
   (SELECT min(h.created_at) FROM memory_capture_sources s
    JOIN memory_capture_handoffs h ON h.source_id = s.id
    WHERE s.binding_id = project AND h.created_at BETWEEN since_at AND through_at)
 )
$$;
