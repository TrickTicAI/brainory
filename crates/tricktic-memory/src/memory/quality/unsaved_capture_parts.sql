-- Keep the owner alarm active until every affected handoff is processed.
-- A successful sibling part from the same session cannot clear this alarm.
SELECT EXISTS (
    SELECT 1 FROM memory_jobs failed
    CROSS JOIN LATERAL jsonb_array_elements(failed.reference->'sources') part
    WHERE failed.binding_id=$1 AND failed.kind='memory.consolidate'
      AND failed.state='failed'
      AND part->>'family'='capture'
      AND NOT EXISTS (
          SELECT 1 FROM memory_jobs saved
          WHERE saved.binding_id=failed.binding_id AND saved.kind='memory.consolidate'
            AND saved.state='succeeded' AND saved.reference->'sources' @> jsonb_build_array(part)
      )
)
