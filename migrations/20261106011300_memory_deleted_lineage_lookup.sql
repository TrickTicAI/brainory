-- The visibility anti-join checks every lineage for a deleted version. After
-- ANALYZE, a corpus with no tombstones could choose a full-table scan for every
-- candidate. Keep this mandatory fence cheap without changing its predicate.
CREATE INDEX memory_item_deleted_lineage
 ON memory_item_versions(tenant_id,lineage_id) WHERE status='deleted';
