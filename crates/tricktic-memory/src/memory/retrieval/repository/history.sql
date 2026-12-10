-- The closest earlier tasks with an admitted working set. Return paths and session
-- keys so multiple checkpoints in one session count as a single vote.
WITH recent AS MATERIALIZED (
    SELECT session_id, created_at, lower(regexp_replace(
        split_part(query_text, E'\n', 1), '^Work on (board )?card [^ :]+: ', '', 'i')) AS title
    FROM memory_retrieval_receipts
    WHERE binding_id=$1 AND actor_id=$2 AND created_at < $3
      AND created_at >= $3 - interval '30 days'
      AND session_id IS NOT NULL AND session_id IS DISTINCT FROM $4
      AND automatic_trigger='task_boundary' AND automatic_skip_reason IS NULL
      AND NOT invalidated AND NOT withheld AND query_text IS NOT NULL
    ORDER BY created_at DESC,id DESC LIMIT 128
), matches AS (
    SELECT r.*, cardinality(ARRAY(SELECT unnest($5::text[]) INTERSECT
        SELECT regexp_split_to_table(r.title,'[^[:alnum:]]+'))) AS shared
    FROM recent r
), neighbors AS (
    SELECT * FROM matches WHERE shared >= least(2, cardinality($5::text[]))
    ORDER BY shared DESC,created_at DESC,session_id LIMIT 6
)
SELECT DISTINCT p.path, n.session_id FROM neighbors n
JOIN memory_capture_sources s ON s.binding_id=$1 AND s.actor_id=$2 AND s.session_id=n.session_id
JOIN memory_capture_handoffs h ON h.source_id=s.id AND h.created_at >= n.created_at AND h.created_at < $3
CROSS JOIN LATERAL jsonb_array_elements_text(h.payload#>'{handoff,files_touched}') p(path)
WHERE NOT(s.erased OR s.internal OR s.excluded) AND h.payload->>'applicability'='workspace'
  AND NOT EXISTS (SELECT FROM memory_document_exclusions x
    JOIN memory_facade_bindings b ON b.id=s.binding_id AND b.account_id=x.tenant_id
    WHERE x.scope_id IN (b.account_id,b.id) AND x.source_kind='path' AND
      ((x.match_kind='exact' AND x.pattern=p.path) OR (x.match_kind='prefix' AND starts_with(p.path,x.pattern))
       OR (x.match_kind='glob' AND p.path ~ x.pattern_regex)))
  AND s.repository_id=$6 AND (s.binding_wide OR (s.workspace_id=$7 AND h.observation->>'id'=$8))
  AND NOT EXISTS (SELECT FROM recent later WHERE later.session_id=n.session_id
                  AND later.created_at>n.created_at AND later.created_at<=h.created_at)
ORDER BY p.path,n.session_id LIMIT 960
