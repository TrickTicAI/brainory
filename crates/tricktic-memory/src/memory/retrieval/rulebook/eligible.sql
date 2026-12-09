SELECT v.payload
FROM ({visible} AND v.is_latest AND v.status='active' AND v.recorded_until IS NULL
      AND v.payload#>>'{{applicability,kind}}'='project'
      AND NOT v.payload ? 'durable_instruction'
      AND (
        v.payload->'tags' ?| ARRAY['correction','rule','preference','owner-rule','project-rule',
                                    'owner_rule','project_rule','owner_correction','owner-correction','user-correction',
                                    'owner-preference','owner_preference','user-preference','standing-rule']
        OR (v.payload->>'source_authority'='owner' AND v.payload->'tags' ? 'feedback')
        -- Older writers saved explicit owner corrections as ordinary project memories.
        OR concat_ws(' ',v.payload->>'title',v.payload->>'summary') ~*
           '\m(owner (explicitly )?(corrected|instructed|requires|insists|prefers)|owner.s (standing rule|correction)|user correction)\M'
        OR EXISTS (SELECT 1 FROM memory_item_receipts c
                   WHERE c.binding_id=v.binding_id AND c.lineage_id=v.lineage_id
                     AND c.operation IN ('correct','edit','owner_edit') AND v.revision>1)
        OR EXISTS (SELECT 1 FROM memory_rule_tags t
                   WHERE t.binding_id=v.binding_id AND t.lineage_id=v.lineage_id AND t.retired_at IS NULL)
      )
      AND NOT EXISTS (SELECT 1 FROM memory_item_derivations d JOIN memory_item_erasure_fences e
                      ON e.tenant_id=d.tenant_id AND e.lineage_id=d.parent
                      WHERE d.tenant_id=v.tenant_id AND d.child=v.lineage_id)
      AND NOT EXISTS (SELECT 1 FROM memory_item_sources x LEFT JOIN memory_item_erasure_fences e
                      ON e.tenant_id=x.tenant_id AND e.source_incarnation=x.incarnation_id
                      WHERE x.tenant_id=v.tenant_id AND x.item_id=v.id
                        AND (x.payload IS NULL OR x.payload->>'deleted_at' IS NOT NULL
                          OR x.payload->>'revoked'='true' OR x.payload#>>'{{metadata,revoked}}'='true'
                          OR x.payload#>>'{{metadata,deleted}}'='true' OR e.lineage_id IS NOT NULL))
) allowed
JOIN memory_item_versions v ON v.id=allowed.id AND v.tenant_id=$1 AND v.binding_id=$2
ORDER BY v.recorded_from DESC,v.id
