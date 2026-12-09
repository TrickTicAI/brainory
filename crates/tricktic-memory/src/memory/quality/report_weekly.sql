SELECT jsonb_build_object(
 'saves',(SELECT count(*) FROM memory_item_versions WHERE binding_id=$1 AND revision=1 AND recorded_from >= $2 AND recorded_from < $3),
 'rejections',(SELECT count(*) FROM memory_write_reviews r JOIN memory_write_candidates c ON c.id=r.candidate_id WHERE c.binding_id=$1 AND r.action IN ('reject','rejected') AND r.created_at >= $2 AND r.created_at < $3),
 'cleanup',(SELECT count(*) FROM memory_item_versions WHERE binding_id=$1 AND status IN ('archived','deleted') AND recorded_from >= $2 AND recorded_from < $3))
