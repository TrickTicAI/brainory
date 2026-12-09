WITH votes AS MATERIALIZED (
 SELECT * FROM memory_feedback_votes WHERE $4::timestamptz IS NULL AND binding_id=$2
), misses AS (
 SELECT binding_id,item_id,query_cluster,count(DISTINCT receipt_id) AS negatives,max(recorded_at) AS last_negative_at
 FROM votes WHERE source='judged.v1' AND signal='negative' AND query_cluster=$15
 GROUP BY binding_id,item_id,query_cluster
), source_votes AS (
 SELECT binding_id,item_id,source,avg(score) AS score,memory_feedback_weight(source) AS weight,
 bool_or(signal IN ('positive','negative')) AS decisive FROM votes GROUP BY binding_id,item_id,source
), feedback_scores AS (
 SELECT binding_id,item_id,sum(score*weight)/nullif(sum(weight),0) AS score,
 bool_or(source IN ('explicit.v1','judged.v1') AND decisive) AS authoritative
 FROM source_votes GROUP BY binding_id,item_id
), cluster_votes AS (
 SELECT item_id,source,avg(score) AS score,memory_feedback_weight(source) AS weight
 FROM votes WHERE query_cluster=$15 AND signal IN ('positive','negative')
 AND source IN ('explicit.v1','judged.v1') GROUP BY item_id,source
), cluster_scores AS (
 SELECT item_id,sum(score*weight)/nullif(sum(weight),0) AS score FROM cluster_votes GROUP BY item_id
), signals AS (
 SELECT item_id,count(*) FILTER(WHERE signal='positive') AS positives,max(injected_at) AS last_used_at
 FROM votes GROUP BY item_id
), eligible AS MATERIALIZED ({VISIBLE} AND ($4::timestamptz IS NULL AND v.is_latest AND v.recorded_from<=clock_timestamp() AND v.recorded_until IS NULL OR $4 IS NOT NULL AND v.recorded_from<=$4 AND (v.recorded_until IS NULL OR v.recorded_until>$4)) AND memory_identifier_tier($14::text[],v.identifiers)>0 AND ($4::timestamptz IS NOT NULL OR NOT EXISTS(SELECT 1 FROM misses fm WHERE fm.binding_id=v.binding_id AND fm.item_id=v.id AND fm.query_cluster=$15 AND fm.negatives>=2 AND fm.last_negative_at>clock_timestamp()-interval '168 hours')) AND v.status='active' AND (v.payload->>'valid_from')::timestamptz<=$5 AND (v.payload->>'valid_until' IS NULL OR (v.payload->>'valid_until')::timestamptz>$5) AND (v.payload->>'expires_at' IS NULL OR (v.payload->>'expires_at')::timestamptz>$5) AND v.payload->>'trust_tier'<>'derived_untrusted' AND v.payload->>'review_status'='approved' AND (v.payload->>'instruction_risk'<>'high' OR v.payload->>'verified_at' IS NOT NULL) AND ($6::text IS NULL OR v.payload->>'entity_id'=$6) AND (cardinality($7::text[])=0 OR v.sensitivity=ANY($7)) AND (v.payload#>>'{{applicability,kind}}' IN ('project','owner_preference') OR (v.payload#>>'{{applicability,kind}}'='business_context' AND EXISTS(SELECT 1 FROM memory_capture_sources bs WHERE bs.binding_id=v.binding_id AND bs.source_kind='business' AND bs.business_applicability=v.payload#>'{{applicability,scope}}' AND NOT bs.erased AND NOT bs.excluded AND NOT bs.internal AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences bf WHERE bf.tenant_id=v.tenant_id AND (bf.source_incarnation=bs.incarnation OR bf.lineage_id=bs.lineage)))) OR (v.payload#>>'{{applicability,kind}}'='workspace' AND ($8::bool OR (v.payload#>>'{{applicability,observation,workspace_id}}'=$9 AND v.payload#>>'{{applicability,observation,id}}'=$10))))), prepared AS MATERIALIZED (
 SELECT e.*,memory_identifier_tier($14::text[],v.identifiers) AS identifier_tier,
 to_tsvector('simple',coalesce(e.payload->>'title','') || ' ' || coalesce(e.payload->>'summary','') || ' ' || coalesce(e.payload->>'content','')) AS search_document
 FROM eligible e JOIN memory_item_versions v ON v.tenant_id=$1 AND v.binding_id=$2 AND v.id=e.id AND v.revision=e.revision
), lexical AS (
 SELECT id FROM prepared WHERE search_document @@ to_tsquery('simple',$11)
 ORDER BY identifier_tier DESC,ts_rank_cd(search_document,to_tsquery('simple',$11)) DESC,id LIMIT 100
), semantic AS (
 SELECT e.id,memory_retrieval_cosine(v.embedding,$12::double precision[]) AS score
 FROM prepared e JOIN memory_retrieval_vectors v ON v.tenant_id=$1 AND v.item_id=e.id
 AND v.item_revision=e.revision AND v.model_space=$13
 WHERE $12::double precision[] IS NOT NULL
 ORDER BY e.identifier_tier DESC,score DESC NULLS LAST,e.id LIMIT 100
), exact AS (
 SELECT id FROM prepared WHERE identifier_tier=2 ORDER BY id LIMIT 100
), chosen AS (SELECT id FROM lexical UNION SELECT id FROM semantic WHERE score IS NOT NULL UNION SELECT id FROM exact)
SELECT e.payload,s.score AS semantic,
 CASE WHEN e.search_document @@ to_tsquery('simple',$11)
 THEN ts_rank_cd(e.search_document,to_tsquery('simple',$11)) END AS fts_rank,coalesce(cluster.score,f.score,0) AS usefulness_score,
 coalesce(f.authoritative,false) AS authoritative_feedback,coalesce(signals.positives,0) AS positives,
 signals.last_used_at,nullif(staleness.action,'staleness_cleared') AS staleness_flag
FROM prepared e JOIN chosen c USING(id)
LEFT JOIN semantic s ON s.id=e.id
LEFT JOIN feedback_scores f ON f.binding_id=$2 AND f.item_id=e.id AND $4::timestamptz IS NULL
LEFT JOIN cluster_scores cluster ON cluster.item_id=e.id
LEFT JOIN signals ON signals.item_id=e.id
LEFT JOIN LATERAL (SELECT action FROM memory_maintenance_evidence
 WHERE $4::timestamptz IS NULL AND binding_id=$2 AND item_id=e.id AND action IN ('stale','contradicted','staleness_cleared')
 ORDER BY created_at DESC LIMIT 1) staleness ON true
ORDER BY e.id
