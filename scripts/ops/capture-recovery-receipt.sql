-- IDs and statuses only. The backup, immutable predecessor versions and exact job links
-- distinguish a newly added memory from a replacement or extra source on an older one.
WITH parts AS (
    SELECT * FROM memory_capture_recovery_parts WHERE run_id='RUN_UUID'::uuid
), jobs AS (
    SELECT p.part_id,r.job_id,r.root_job,r.dispatch_refused,j.kind,j.state,j.reason
    FROM parts p JOIN memory_capture_recovery_jobs r USING(part_id) LEFT JOIN memory_jobs j ON j.id=r.job_id
), decisions AS (
    SELECT j.part_id,d.job_id,d.id AS decision_id,d.ordinal,d.operation,d.reason,
           d.target_id,c.id AS candidate_id,c.status AS candidate_status,c.result_id
    FROM jobs j JOIN memory_consolidation_decisions d USING(job_id)
    LEFT JOIN memory_write_candidates c ON c.id=d.candidate_id WHERE j.root_job
), versions AS (
    SELECT DISTINCT d.part_id,v.id,v.lineage_id,v.revision,v.predecessor_id,previous.revision AS predecessor_revision,
           v.is_latest,v.status
    FROM decisions d JOIN memory_item_versions v ON v.id=d.result_id
      JOIN parts p ON p.part_id=d.part_id AND p.binding_id=v.binding_id
      LEFT JOIN memory_item_versions previous ON previous.tenant_id=v.tenant_id AND previous.id=v.predecessor_id
    WHERE v.payload->>'originating_candidate_id'=d.candidate_id
       OR v.payload->>'created_by_actor_id'=d.job_id::text
), added_sources AS (
    SELECT j.part_id,s.item_id,s.id AS source_id,s.incarnation_id
    FROM jobs j JOIN memory_item_sources s ON s.payload#>>'{metadata,job_id}'=j.job_id::text
    JOIN parts p ON p.part_id=j.part_id JOIN memory_item_versions v
      ON v.tenant_id=s.tenant_id AND v.id=s.item_id AND v.binding_id=p.binding_id WHERE j.root_job
)
SELECT json_build_object('run',r.id,'cap',r.call_cap,'charged',r.calls_charged,
 'manifest_sha256',r.manifest_sha256,'backup_sha256',r.backup_sha256,
 'parts',coalesce((SELECT json_agg(to_jsonb(p)||jsonb_build_object('queue_state',q.state) ORDER BY part_id)
                     FROM parts p LEFT JOIN memory_learning_queue q ON q.id=p.queue_id),'[]'),
 'refusals',coalesce((SELECT json_agg(to_jsonb(f) ORDER BY part_id) FROM memory_capture_recovery_refusals f
                       WHERE f.run_id=r.id),'[]'),
 'jobs',coalesce((SELECT json_agg(to_jsonb(j) ORDER BY part_id,job_id) FROM jobs j),'[]'),
 'decisions',coalesce((SELECT json_agg(to_jsonb(d) ORDER BY part_id,ordinal) FROM decisions d),'[]'),
 'versions',coalesce((SELECT json_agg(to_jsonb(v) ORDER BY part_id,id) FROM versions v),'[]'),
 'added_sources',coalesce((SELECT json_agg(to_jsonb(s) ORDER BY part_id,item_id,source_id) FROM added_sources s),'[]'))
FROM memory_capture_recovery_runs r WHERE id='RUN_UUID'::uuid;
