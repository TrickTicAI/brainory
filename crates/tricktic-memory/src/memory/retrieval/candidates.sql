WITH eligible AS NOT MATERIALIZED (
 {VISIBLE}
 AND (($4::timestamptz IS NULL AND v.is_latest AND v.recorded_from<=statement_timestamp() AND v.recorded_until IS NULL)
      OR ($4 IS NOT NULL AND v.recorded_from<=$4 AND (v.recorded_until IS NULL OR v.recorded_until>$4)))
 AND (CASE WHEN cardinality($14::text[])=0 THEN 1 ELSE memory_identifier_tier($14,v.identifiers) END)>0
 AND ($4 IS NOT NULL OR v.id NOT IN (
     SELECT fm.item_id FROM memory_feedback_misses fm
     WHERE fm.binding_id=$2 AND fm.query_cluster=$15 AND fm.negatives>=2
       AND fm.last_negative_at>statement_timestamp()-interval '168 hours'))
 AND v.status='active' AND EXISTS (
   -- Expand the small eligibility fields in one pass over the toasted payload.
   SELECT FROM jsonb_to_record(v.payload) AS m(valid_from text,valid_until text,expires_at text,
     trust_tier text,review_status text,instruction_risk text,verified_at text,entity_id text,applicability jsonb)
   WHERE (m.valid_from)::timestamptz<=$5
 AND (m.valid_until IS NULL OR (m.valid_until)::timestamptz>$5)
 AND (m.expires_at IS NULL OR (m.expires_at)::timestamptz>$5)
 AND m.trust_tier<>'derived_untrusted' AND m.review_status='approved'
 AND (m.instruction_risk<>'high' OR m.verified_at IS NOT NULL)
 AND ($6::text IS NULL OR m.entity_id=$6)
 AND (cardinality($7::text[])=0 OR v.sensitivity=ANY($7))
 AND (m.applicability#>>'{{kind}}' IN ('project','owner_preference')
   OR (m.applicability#>>'{{kind}}'='business_context' AND EXISTS (
       SELECT 1 FROM memory_capture_sources bs WHERE bs.binding_id=v.binding_id AND bs.source_kind='business'
         AND bs.business_applicability=m.applicability#>'{{scope}}'
         AND NOT bs.erased AND NOT bs.excluded AND NOT bs.internal AND NOT EXISTS (
             SELECT 1 FROM memory_item_erasure_fences bf WHERE bf.tenant_id=v.tenant_id
               AND (bf.source_incarnation=bs.incarnation OR bf.lineage_id=bs.lineage))))
   OR (m.applicability#>>'{{kind}}'='workspace' AND ($8::bool OR
       (m.applicability#>>'{{observation,workspace_id}}'=$9 AND m.applicability#>>'{{observation,id}}'=$10)))))
), prepared AS MATERIALIZED (
 SELECT e.id,e.revision,CASE WHEN cardinality($14::text[])=0 THEN 1
   ELSE memory_identifier_tier($14,v.identifiers) END AS identifier_tier
 -- Every eligible row already is this version. Only retrieve its stored
 -- identifiers when the query actually uses them to compute a tier.
 FROM eligible e LEFT JOIN memory_item_versions v ON cardinality($14::text[])>0
   AND v.tenant_id=$1 AND v.id=e.id AND v.revision=e.revision
), lexical_matches AS MATERIALIZED (
 -- Score only the visible version. Busy bindings can have many older
 -- payloads matching the same words, none of which can enter the ranking.
 SELECT v.id,v.revision,e.identifier_tier,ts_rank_cd(lex.document,to_tsquery('simple',$11)) AS score
 FROM memory_item_versions v JOIN prepared e USING(id,revision)
 CROSS JOIN LATERAL (SELECT to_tsvector('simple',coalesce(v.payload->>'title','') || ' ' || coalesce(v.payload->>'summary','') || ' ' || coalesce(v.payload->>'content','')) AS document) lex
 WHERE v.tenant_id=$1 AND v.binding_id=$2 AND v.payload IS NOT NULL
   AND lex.document @@ to_tsquery('simple',$11)
), lexical AS (
 SELECT id FROM lexical_matches ORDER BY identifier_tier DESC,score DESC,id LIMIT 100
), query_vector AS MATERIALIZED (
 SELECT memory_retrieval_fast_vector($12::double precision[]) AS value
), estimates AS MATERIALIZED (
 SELECT e.id,e.revision,e.identifier_tier,
   CASE WHEN vector_dims(v.fast_embedding)=vector_dims((SELECT value FROM query_vector))
   THEN 1 - (v.fast_embedding <=> (SELECT value FROM query_vector))
   END AS estimate
 FROM prepared e JOIN memory_retrieval_vectors v ON v.tenant_id=$1 AND v.item_id=e.id
   AND v.item_revision=e.revision AND v.model_space=$13
 WHERE $12::double precision[] IS NOT NULL
), shortlist AS (
 SELECT e.*,nth_value(estimate,100) OVER (
   PARTITION BY identifier_tier ORDER BY estimate DESC NULLS LAST
   ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS boundary
 FROM estimates e
), semantic AS (
 -- A float32 sum of <=4096 products has absolute dot-product error below
 -- 0.00025 times the norms (4096 * 2^-24). Norms and input rounding keep
 -- cosine error below 0.001 on the guarded range. Keep BOTH sides' error at
 -- the cutoff, ties, and every unestimated vector. Only exact scores rank.
 SELECT e.id,memory_retrieval_cosine(v.embedding,$12::double precision[]) AS score
 FROM shortlist e JOIN memory_retrieval_vectors v ON v.tenant_id=$1 AND v.item_id=e.id
   AND v.item_revision=e.revision AND v.model_space=$13
 WHERE e.boundary IS NULL OR e.estimate IS NULL OR e.estimate >= e.boundary - 0.002
 ORDER BY e.identifier_tier DESC,score DESC NULLS LAST,e.id LIMIT 100
), exact AS (
 SELECT id FROM prepared WHERE identifier_tier=2 ORDER BY id LIMIT 100
), chosen AS (SELECT id FROM lexical UNION SELECT id FROM semantic WHERE score IS NOT NULL UNION SELECT id FROM exact)
SELECT e.payload,s.score AS semantic,
 m.score AS fts_rank,
 coalesce(feedback.cluster_score,feedback.score,0) AS usefulness_score,
 coalesce(feedback.authoritative,false) AS authoritative_feedback,
 coalesce(feedback.positives,0)::bigint AS positives,feedback.last_used_at,
 nullif(staleness.action,'staleness_cleared') AS staleness_flag
FROM chosen c JOIN prepared p USING(id)
JOIN memory_item_versions e ON e.tenant_id=$1 AND e.id=p.id AND e.revision=p.revision
LEFT JOIN lexical_matches m ON m.id=e.id AND m.revision=e.revision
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
