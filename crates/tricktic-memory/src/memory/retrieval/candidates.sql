WITH missed AS MATERIALIZED (
 SELECT m.item_id FROM memory_feedback_missed($2,$15) m WHERE $4::timestamptz IS NULL
), wanted AS MATERIALIZED (
 -- memory_identifier_tier with its per-query half done once: only the most
 -- specific requested kind counts.
 SELECT f.kind,(SELECT array_agg(q) FROM unnest($14::text[]) q WHERE starts_with(q,f.kind)) AS identifiers
 FROM unnest(array['unit:','pr:','adr:','path:','host:','project:']) WITH ORDINALITY f(kind,n)
 WHERE EXISTS(SELECT 1 FROM unnest($14::text[]) q WHERE starts_with(q,f.kind)) ORDER BY n LIMIT 1
), named AS MATERIALIZED (
 -- Tier 2: names one of them.
 SELECT v.id FROM memory_item_versions v WHERE cardinality($14::text[])>0
   AND v.tenant_id=$1 AND v.binding_id=$2 AND v.identifiers && (SELECT identifiers FROM wanted)
), eligible AS NOT MATERIALIZED (
 {VISIBLE}
 AND (($4::timestamptz IS NULL AND v.is_latest AND v.recorded_from<=statement_timestamp() AND v.recorded_until IS NULL)
      OR ($4 IS NOT NULL AND v.recorded_from<=$4 AND (v.recorded_until IS NULL OR v.recorded_until>$4)))
 -- Tier 0 names only others of that kind and is left out; everything else is tier 1.
 AND (cardinality($14::text[])=0 OR v.id IN (SELECT id FROM named)
   OR coalesce(strpos(E'\n' || array_to_string(v.identifiers,E'\n'),(SELECT E'\n' || kind FROM wanted)),0)=0)
 AND NOT EXISTS (SELECT FROM missed WHERE missed.item_id=v.id)
 AND v.status='active' AND (cardinality($7::text[])=0 OR v.sensitivity=ANY($7))
), query_terms AS MATERIALIZED (
 SELECT q.query,memory_search_query_terms(q.query) AS slots FROM (SELECT to_tsquery('simple',$11) AS query) q
), visible AS MATERIALIZED (
 -- Both sides of the next join are materialized on purpose: the planner cannot
 -- see that they describe the same project, expects a tenth of the rows and
 -- would otherwise look up thousands of documents one by one.
 SELECT e.id,e.revision,
   CASE WHEN e.id IN (SELECT id FROM named) THEN 2 ELSE 1 END AS identifier_tier
 FROM eligible e
), documents AS MATERIALIZED (
 -- memory_search_documents holds these fields outside the payload, so an
 -- ineligible or unranked memory never has its payload expanded.
 SELECT m.item_id AS id,coalesce(-(m.terms <#> (SELECT slots FROM query_terms)),'Infinity') AS positions
 FROM memory_search_documents m WHERE m.tenant_id=$1 AND m.binding_id=$2
 AND m.valid_from<=$5
 AND (m.valid_until IS NULL OR m.valid_until>$5)
 AND (m.expires_at IS NULL OR m.expires_at>$5)
 AND m.trust_tier<>'derived_untrusted' AND m.review_status='approved'
 AND (m.instruction_risk<>'high' OR m.verified)
 AND ($6::text IS NULL OR m.entity_id=$6)
 AND (m.applicability_kind IN ('project','owner_preference')
   OR (m.applicability_kind='business_context' AND EXISTS (
       SELECT 1 FROM memory_capture_sources bs WHERE bs.binding_id=$2 AND bs.source_kind='business'
         AND bs.business_applicability=m.applicability#>'{{scope}}'
         AND NOT bs.erased AND NOT bs.excluded AND NOT bs.internal AND NOT EXISTS (
             SELECT 1 FROM memory_item_erasure_fences bf WHERE bf.tenant_id=$1
               AND (bf.source_incarnation=bs.incarnation OR bf.lineage_id=bs.lineage))))
   OR (m.applicability_kind='workspace' AND ($8::bool OR
       (m.applicability#>>'{{observation,workspace_id}}'=$9 AND m.applicability#>>'{{observation,id}}'=$10))))
), prepared AS MATERIALIZED (
 SELECT id,revision,identifier_tier,positions FROM visible JOIN documents USING(id)
), lexical_first AS MATERIALIZED (
 -- ts_rank_cd adds at most 0.1 for each matched position, so `positions` bounds
 -- it from above. Rank the 100 highest bounds of each tier exactly; the lowest
 -- of those 100 scores is a floor that any other member must be able to reach.
 -- The subqueries keep this at one index lookup per ranked memory.
 SELECT p.id,p.identifier_tier,
   (SELECT ts_rank_cd(d.document,q.query) FROM memory_search_documents d,query_terms q
    WHERE d.tenant_id=$1 AND d.item_id=p.id AND d.document @@ q.query) AS score
 FROM (SELECT *,row_number() OVER (PARTITION BY identifier_tier ORDER BY positions DESC) AS place
       FROM prepared WHERE positions>0) p
 WHERE p.place<=100
), lexical_scores AS MATERIALIZED (
 SELECT id,identifier_tier,score FROM lexical_first
 UNION ALL
 SELECT p.id,p.identifier_tier,
   (SELECT ts_rank_cd(d.document,q.query) FROM memory_search_documents d,query_terms q
    WHERE d.tenant_id=$1 AND d.item_id=p.id AND d.document @@ q.query)
 FROM prepared p LEFT JOIN (SELECT identifier_tier,min(score) AS score FROM lexical_first
   GROUP BY identifier_tier HAVING count(score)=100) floor USING(identifier_tier)
 -- 0.1001 covers the float rounding of the accumulated rank.
 WHERE p.positions>0 AND (floor.score IS NULL OR p.positions*0.1001>=floor.score)
   AND p.id NOT IN (SELECT id FROM lexical_first)
), lexical AS (
 SELECT id FROM lexical_scores WHERE score IS NOT NULL ORDER BY identifier_tier DESC,score DESC,id LIMIT 100
), query_vector AS MATERIALIZED (
 SELECT memory_search_vector($12::double precision[]) AS value,memory_search_norm($12::double precision[]) AS norm
), estimates AS MATERIALIZED (
 -- `embedding` is only a pointer too: exact scoring reads it for finalists.
 SELECT e.id,e.identifier_tier,v.embedding,v.embedding_norm,
   CASE WHEN vector_dims(v.scan_embedding)=vector_dims((SELECT value FROM query_vector))
   THEN 1 - (v.scan_embedding <=> (SELECT value FROM query_vector))
   END AS estimate
 FROM prepared e JOIN memory_retrieval_vectors v ON v.tenant_id=$1 AND v.item_id=e.id
   AND v.item_revision=e.revision AND v.model_space=$13
 WHERE $12::double precision[] IS NOT NULL
), semantic_first AS MATERIALIZED (
 -- memory_retrieval_cosine with both norms computed once. An estimate means
 -- equal dimensions and guarded ranges, so the double-precision result is the
 -- same to the last bit.
 SELECT id,identifier_tier,(SELECT sum(x*y) FROM unnest(e.embedding,$12::double precision[]) AS t(x,y))
   /nullif(e.embedding_norm*(SELECT norm FROM query_vector),0) AS score
 FROM (SELECT *,row_number() OVER (PARTITION BY identifier_tier ORDER BY estimate DESC) AS place
       FROM estimates WHERE estimate IS NOT NULL) e
 WHERE place<=100
), semantic AS (
 -- Half precision moves a component by at most 2^-11 of itself plus 2^-25.
 -- With <=4096 dimensions and a norm of at least 0.1 that turns each vector by
 -- less than 0.00052, so the cosine moves by less than 0.00104; the float32
 -- arithmetic adds less than 0.001. Score exactly everything within 0.0025 of
 -- the 100th exact score, and every vector without an estimate. Only exact
 -- scores rank.
 SELECT id,score FROM (
  SELECT id,identifier_tier,score FROM semantic_first
  UNION ALL
  SELECT e.id,e.identifier_tier,memory_retrieval_cosine(e.embedding,$12::double precision[])
  FROM estimates e LEFT JOIN (SELECT identifier_tier,min(score) AS score FROM semantic_first
    GROUP BY identifier_tier HAVING count(score)=100) floor USING(identifier_tier)
  WHERE (floor.score IS NULL OR e.estimate IS NULL OR e.estimate>=floor.score-0.0025)
    AND e.id NOT IN (SELECT id FROM semantic_first)
 ) scored ORDER BY identifier_tier DESC,score DESC NULLS LAST,id LIMIT 100
), exact AS (
 SELECT id FROM prepared WHERE identifier_tier=2 ORDER BY id LIMIT 100
), chosen AS MATERIALIZED (SELECT id FROM lexical UNION SELECT id FROM semantic WHERE score IS NOT NULL UNION SELECT id FROM exact)
SELECT e.payload,s.score AS semantic,
 coalesce(m.score,(SELECT ts_rank_cd(d.document,q.query) FROM memory_search_documents d,query_terms q
    WHERE d.tenant_id=$1 AND d.item_id=e.id AND d.document @@ q.query)) AS fts_rank,
 coalesce(feedback.cluster_score,feedback.score,0) AS usefulness_score,
 coalesce(feedback.authoritative,false) AS authoritative_feedback,
 coalesce(feedback.positives,0)::bigint AS positives,feedback.last_used_at,
 nullif(staleness.action,'staleness_cleared') AS staleness_flag
FROM chosen c
JOIN memory_item_versions e ON e.tenant_id=$1 AND e.id=c.id
LEFT JOIN lexical_scores m ON m.id=e.id
LEFT JOIN semantic s ON s.id=e.id
LEFT JOIN LATERAL (
 SELECT sum(score*weight)/nullif(sum(weight),0) AS score,
   sum(cluster_score*weight)/nullif(sum(weight) FILTER (WHERE cluster_score IS NOT NULL),0) AS cluster_score,
   bool_or(source IN ('explicit.v1','judged.v1') AND decisive) AS authoritative,
   sum(positives) AS positives,max(last_used_at) AS last_used_at
 FROM (
   SELECT source,memory_feedback_weight(source) AS weight,avg(score) AS score,
     avg(score) FILTER (WHERE query_cluster=$15 AND signal IN ('positive','negative')
       AND source IN ('explicit.v1','judged.v1')) AS cluster_score,
     bool_or(signal IN ('positive','negative')) AS decisive,
     count(*) FILTER (WHERE signal='positive') AS positives,max(injected_at) AS last_used_at
   FROM memory_feedback_votes
   WHERE $4::timestamptz IS NULL AND binding_id=$2 AND item_id=e.id GROUP BY source
 ) votes
) feedback ON true
LEFT JOIN LATERAL (SELECT action FROM memory_maintenance_evidence
 WHERE $4::timestamptz IS NULL AND binding_id=$2 AND item_id=e.id AND action IN ('stale','contradicted','staleness_cleared')
 ORDER BY created_at DESC LIMIT 1) staleness ON true
ORDER BY e.id
