-- The likely duplicates of a save: only memories that share enough words with it, in
-- the order of the ranking ($4 sensitivity, $5 applicability, $6 content). $7 holds
-- words every duplicate has, $8 groups of words of which it has at least one whole
-- (candidates/words.rs). Without usable words every memory is ranked, as before.
-- With $9 only the very same text counts.
WITH asked AS (
 -- Only what PostgreSQL finds in the save itself: it leaves out tags, comments and
 -- scripts, and so it does in a memory with the same text. The space stands for the
 -- title before the content: at the start of a text `~word` would be a path.
 SELECT part,string_agg('(' || plainto_tsquery('simple',' ' || word)::text || ')','&')::tsquery AS query
 FROM (SELECT 0::bigint AS part,unnest($7::text[]) AS word
  UNION ALL SELECT part,unnest(string_to_array(words,' ')) FROM unnest($8::text[]) WITH ORDINALITY g(words,part)) w
 WHERE CASE WHEN to_tsvector('simple',word)<>''::tsvector
  THEN (SELECT to_tsvector('simple',' ' || $6)) @@ plainto_tsquery('simple',' ' || word) END
 GROUP BY part
), wanted AS MATERIALIZED (
 -- A group without a word left asks for nothing, so any memory could have it.
 SELECT CASE
  -- Asked directly: a question of many thousand words is not made from text again.
  WHEN $9 THEN CASE WHEN to_tsvector('simple',' ' || $6)<>''::tsvector THEN plainto_tsquery('simple',' ' || $6) END
  ELSE (CASE WHEN count(*) FILTER (WHERE part>0)<cardinality($8::text[]) OR cardinality($8::text[])=0
   THEN min(query::text) FILTER (WHERE part=0)
   ELSE concat_ws('&',min('(' || query::text || ')') FILTER (WHERE part=0),
    '(' || string_agg('(' || query::text || ')','|') FILTER (WHERE part>0) || ')') END)::tsquery END AS query
 FROM asked
), near AS MATERIALIZED (
 SELECT id,payload->>'content'=$6 AS same,ts_rank(to_tsvector('simple',payload->>'content'),plainto_tsquery('simple',$6)) AS rank
 FROM (
  SELECT v.id,v.payload FROM memory_item_versions v WHERE {ELIGIBLE}
   AND to_tsvector('simple',coalesce(v.payload->>'title','') || ' ' || coalesce(v.payload->>'summary','') || ' ' || coalesce(v.payload->>'content',''))
    @@ (SELECT query FROM wanted)
  UNION ALL
  SELECT v.id,v.payload FROM memory_item_versions v WHERE (SELECT query IS NULL FROM wanted) AND {ELIGIBLE}
 ) likely
 WHERE NOT $9 OR payload->>'content'=$6
 ORDER BY same DESC,rank DESC,id LIMIT 200
)
-- Every erasure and visibility rule again, for exactly these memories. The number of
-- the project's snapshot belongs to them, and comes alone when there are none.
SELECT s.snapshot_revision,found.same,found.payload
FROM memory_item_store_state s LEFT JOIN (
 SELECT near.same,near.rank,near.id,seen.payload FROM near JOIN LATERAL ({VISIBLE} AND v.id=near.id) seen ON true
) found ON true
WHERE s.binding_id=$2
ORDER BY found.same DESC,found.rank DESC,found.id
