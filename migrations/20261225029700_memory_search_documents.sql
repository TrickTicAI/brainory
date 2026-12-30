-- Everything a lookup must read for every visible memory, in one narrow row:
-- the text search document, a cheap upper bound for its rank and the fields
-- that decide eligibility. Payloads stay the only source; this table is derived.
-- Function bodies name their schema: pg_restore runs with an empty search_path.
-- Compiling the backfill costs more than it saves.
SET LOCAL jit=off;

-- A term's slot in the sparse count vector. CRC-32 is a fixed standard, unlike
-- PostgreSQL's internal hashes, so stored vectors survive a major upgrade.
CREATE FUNCTION public.memory_search_slot(lexeme text) RETURNS integer
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
 SELECT (pg_catalog.crc32(pg_catalog.convert_to(lexeme,'UTF8')) % 1000000000 + 1)::integer
$$;

-- Occurrences per term. Two terms in one slot add up, so an inner product with
-- the query's slots is never below the number of matched positions.
-- NULL (over pgvector's 16,000 entries) means: no estimate, always rank exactly.
CREATE FUNCTION public.memory_search_terms(document tsvector) RETURNS public.sparsevec
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
 SELECT CASE WHEN count(*)<=16000
   THEN ('{' || coalesce(string_agg(slot || ':' || n, ','),'') || '}/1000000000')::public.sparsevec END
 FROM (SELECT public.memory_search_slot(lexeme) AS slot, sum(greatest(cardinality(positions),1)) AS n
       FROM pg_catalog.unnest(document) GROUP BY 1) terms
$$;

-- The query's own lexemes, read from the parsed tsquery itself.
CREATE FUNCTION public.memory_search_query_terms(query tsquery) RETURNS public.sparsevec
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
 SELECT ('{' || coalesce(string_agg(slot || ':1', ','),'') || '}/1000000000')::public.sparsevec
 FROM (SELECT DISTINCT public.memory_search_slot(replace(replace(m[1],'''''',''''),'\\','\')) AS slot
       FROM pg_catalog.regexp_matches(query::text,'''((?:[^'']|'''')+)''','g') m) terms
$$;

-- Half-precision copy for the first pass over every vector. NULL (outside the
-- guarded range, or too short for the rounding bound in candidates.sql) means:
-- no estimate, always score exactly.
CREATE FUNCTION public.memory_search_vector(embedding double precision[]) RETURNS public.halfvec
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
 SELECT CASE WHEN public.vector_norm(v)>=0.1 THEN v::public.halfvec END
 FROM (SELECT public.memory_retrieval_fast_vector(embedding) AS v) guarded
$$;

CREATE FUNCTION public.memory_search_norm(embedding double precision[]) RETURNS double precision
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
 SELECT sqrt(sum(x*x)) FROM pg_catalog.unnest(embedding) x
$$;

-- PostgreSQL moves the longest columns of a row over 2 KB out of line, even a
-- 40-byte ID. Every column a scan reads is pinned to the row; only the full
-- document (and the full embedding below) may move out.
CREATE TABLE memory_search_documents (
 tenant_id uuid NOT NULL,
 binding_id uuid NOT NULL,
 item_id text STORAGE PLAIN NOT NULL,
 terms public.sparsevec STORAGE MAIN,
 valid_from timestamptz,
 valid_until timestamptz,
 expires_at timestamptz,
 trust_tier text,
 review_status text,
 instruction_risk text,
 verified boolean NOT NULL,
 entity_id text STORAGE MAIN,
 applicability_kind text,
 -- Only the kinds whose scope is compared during a lookup.
 applicability jsonb,
 document tsvector NOT NULL
);

CREATE FUNCTION public.memory_search_document(p_tenant uuid, p_binding uuid, p_id text, payload jsonb)
RETURNS public.memory_search_documents LANGUAGE sql STABLE SET timezone='UTC' AS $$
 SELECT p_tenant,p_binding,p_id,public.memory_search_terms(d.document),
  -- An unreadable date can never make a memory eligible.
  CASE WHEN d.readable THEN m.valid_from::timestamptz END,
  CASE WHEN d.readable THEN m.valid_until::timestamptz END,
  CASE WHEN d.readable THEN m.expires_at::timestamptz END,
  m.trust_tier,m.review_status,m.instruction_risk,m.verified_at IS NOT NULL,m.entity_id,m.applicability->>'kind',
  CASE WHEN m.applicability->>'kind' IN ('business_context','workspace') THEN m.applicability END,
  d.document
 -- One pass over the payload instead of expanding it for every field.
 FROM jsonb_to_record(payload) AS m(title text,summary text,content text,valid_from text,valid_until text,
   expires_at text,trust_tier text,review_status text,instruction_risk text,verified_at text,entity_id text,applicability jsonb)
 CROSS JOIN LATERAL (SELECT
   to_tsvector('simple',coalesce(m.title,'') || ' ' || coalesce(m.summary,'') || ' ' || coalesce(m.content,'')) AS document,
   coalesce(pg_input_is_valid(m.valid_from,'timestamptz'),true)
   AND coalesce(pg_input_is_valid(m.valid_until,'timestamptz'),true)
   AND coalesce(pg_input_is_valid(m.expires_at,'timestamptz'),true) AS readable) d
$$;

INSERT INTO memory_search_documents
SELECT d.* FROM (SELECT * FROM memory_item_versions i WHERE payload IS NOT NULL AND NOT EXISTS (
  SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=i.tenant_id AND f.lineage_id=i.lineage_id)
 ORDER BY binding_id,created_at,id) v
CROSS JOIN LATERAL public.memory_search_document(v.tenant_id,v.binding_id,v.id,v.payload) d;
ALTER TABLE memory_search_documents ADD PRIMARY KEY(tenant_id,item_id),
 ADD FOREIGN KEY(tenant_id,item_id) REFERENCES memory_item_versions(tenant_id,id);
CREATE INDEX memory_search_binding ON memory_search_documents(binding_id);

-- Versions are immutable except for erasure, which clears the payload.
CREATE FUNCTION memory_search_document_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_OP='UPDATE' THEN
  DELETE FROM memory_search_documents WHERE tenant_id=OLD.tenant_id AND item_id=OLD.id;
 END IF;
 IF NEW.payload IS NOT NULL AND NOT EXISTS (SELECT 1 FROM memory_item_erasure_fences f
   WHERE f.tenant_id=NEW.tenant_id AND f.lineage_id=NEW.lineage_id) THEN
  INSERT INTO memory_search_documents
  SELECT * FROM public.memory_search_document(NEW.tenant_id,NEW.binding_id,NEW.id,NEW.payload);
 END IF;
 RETURN NULL;
END $$;
CREATE TRIGGER memory_search_document_changed AFTER INSERT OR UPDATE OF payload ON memory_item_versions
 FOR EACH ROW EXECUTE FUNCTION memory_search_document_changed();

-- A fence hides its lineage at once and for good; payloads are cleared later.
-- Like vectors, the derived document goes with the fence, not with the payload.
CREATE FUNCTION memory_search_document_fenced() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 DELETE FROM memory_search_documents d USING memory_item_versions v
 WHERE v.tenant_id=NEW.tenant_id AND v.lineage_id=NEW.lineage_id
  AND d.tenant_id=v.tenant_id AND d.item_id=v.id;
 RETURN NULL;
END $$;
CREATE TRIGGER memory_search_document_fenced AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_search_document_fenced();

ALTER TABLE memory_retrieval_vectors ALTER item_id SET STORAGE MAIN, ALTER model_space SET STORAGE MAIN;
ALTER TABLE memory_retrieval_vectors
 ADD COLUMN scan_embedding public.halfvec STORAGE MAIN
  GENERATED ALWAYS AS (public.memory_search_vector(embedding)) STORED,
 ADD COLUMN embedding_norm double precision
  GENERATED ALWAYS AS (public.memory_search_norm(embedding)) STORED;

-- Lookups ask which memories this exact question marked wrong before.
CREATE INDEX memory_retrieval_query_cluster ON memory_retrieval_receipts(binding_id,query_cluster)
 WHERE query_cluster IS NOT NULL;

-- Usually empty, but planning its views took a third of every lookup's planning.
-- The plan is kept per connection and always starts from the index above.
CREATE FUNCTION memory_feedback_missed(p_binding uuid, p_cluster text) RETURNS TABLE(item_id text)
LANGUAGE plpgsql STABLE SET plan_cache_mode=force_generic_plan AS $$
#variable_conflict use_column
BEGIN
 RETURN QUERY SELECT fm.item_id FROM memory_feedback_misses fm
 WHERE fm.binding_id=p_binding AND fm.query_cluster=p_cluster AND fm.negatives>=2
   AND fm.last_negative_at>statement_timestamp()-interval '168 hours';
END $$;

-- The body of memory_recall_event_safe (memory_standing_holdout), unchanged,
-- as a view: a query that checks many receipts then plans it once instead of
-- starting the function for each. The function keeps its name and meaning.
CREATE VIEW memory_recall_safe_events AS
 SELECT e.id,e.diagnostic FROM memory_recall_events e WHERE EXISTS(SELECT 1 FROM memory_recall_event_legs l WHERE l.event_id=e.id AND l.binding_id=e.binding_id AND l.actor_id=e.actor_id)
 AND NOT EXISTS(SELECT 1 FROM memory_recall_event_legs l
 LEFT JOIN memory_facade_bindings b ON b.id=l.binding_id
 LEFT JOIN memory_facade_accounts a ON a.id=b.account_id
 LEFT JOIN memory_facade_authorities v ON v.id=a.authority_id
 LEFT JOIN memory_facade_grants g ON g.binding_id=l.binding_id AND g.actor_id=l.actor_id
 LEFT JOIN memory_item_store_state st ON st.binding_id=l.binding_id
 WHERE l.event_id=e.id AND (
 b.account_id IS DISTINCT FROM e.account_id OR b.revoked_at IS NOT NULL OR b.revision<>l.binding_revision
 OR a.revoked_at IS NOT NULL OR v.revoked_at IS NOT NULL
 OR g.id IS NULL OR g.revoked_at IS NOT NULL OR g.revision<>l.grant_revision
 OR NOT security_authority_current(g.security_generation)
 OR st.mode='off'
 OR to_jsonb(st.policy_epochs) IS DISTINCT FROM l.fence->'policy_epochs'
 OR to_jsonb(st.permission_revision) IS DISTINCT FROM l.fence->'permission_revision'
 OR to_jsonb(st.deletion_watermark) IS DISTINCT FROM l.fence->'deletion_watermark'
 OR EXISTS(SELECT 1 FROM memory_capture_sources s JOIN memory_facade_bindings sb ON sb.id=s.binding_id
 WHERE sb.account_id=e.account_id AND s.actor_id=l.actor_id AND s.session_id=l.session_id
 AND (s.erased OR s.excluded OR s.internal OR (sb.scope_type='project' AND sb.id<>e.binding_id)))
 OR EXISTS(SELECT 1 FROM memory_retrieval_receipts r JOIN memory_facade_bindings rb ON rb.id=r.binding_id
 WHERE rb.account_id=e.account_id AND r.actor_id=l.actor_id AND r.session_id=l.session_id
 AND rb.scope_type='project' AND rb.id<>e.binding_id)
 OR e.automatic AND EXISTS(SELECT 1 FROM memory_causal_ab_sessions c WHERE c.binding_id=l.binding_id
 AND c.actor_id=l.actor_id AND c.session_id=l.session_id AND c.enrolled AND c.holdout
 AND NOT (e.standing_only AND c.policy_version='standing-only-vs-task/v2'))))
 AND NOT EXISTS(SELECT 1 FROM memory_retrieval_receipts r WHERE r.composition_id=e.id
 AND (r.invalidated OR r.withheld OR r.purpose<>'recall'));
CREATE OR REPLACE FUNCTION memory_recall_event_safe(p_event uuid) RETURNS boolean LANGUAGE sql STABLE AS $$
 SELECT EXISTS(SELECT 1 FROM memory_recall_safe_events e WHERE e.id=p_event)
$$;

-- Same rows as before (confirmed_briefings): "was this item in the confirmed
-- output?" no longer rebuilds the whole output for every vote. It equals
-- memory_output_items(r) @> [{id,revision}] for a hook receipt that is neither
-- invalidated nor withheld, which the other conditions already require.
CREATE OR REPLACE VIEW memory_feedback_eligible AS
 SELECT f.*,r.query_cluster,r.session_id,r.created_at AS injected_at
 FROM memory_feedback f JOIN memory_retrieval_receipts r ON r.id=f.receipt_id AND r.binding_id=f.binding_id
 JOIN memory_item_versions v ON v.tenant_id=f.tenant_id AND v.id=f.item_id AND v.binding_id=f.binding_id
 WHERE (NOT r.hook OR (r.confirmed_at<'infinity' AND r.selection IS NOT NULL
   AND EXISTS(SELECT 1 FROM unnest(r.emitted_positions) pos WHERE r.selection->(pos-1) @> jsonb_build_object('id',f.item_id,'revision',f.item_revision))
   -- A scalar subquery: EXISTS could be planned as a check of every event ever.
   AND (r.composition_id IS NULL OR (SELECT NOT e.diagnostic FROM memory_recall_safe_events e WHERE e.id=r.composition_id))))
 AND NOT f.excluded AND NOT r.invalidated AND r.learning_allowed AND NOT r.withheld
 AND r.purpose='recall' AND f.source<>'implicit.v1.retired' AND v.payload IS NOT NULL
 AND v.status<>'deleted' AND v.revision=f.item_revision
 AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=v.tenant_id AND e.lineage_id=v.lineage_id)
 AND (r.session_id IS NULL OR NOT EXISTS(SELECT 1 FROM memory_capture_sources s
    JOIN memory_facade_bindings b ON b.id=s.binding_id WHERE b.account_id=f.tenant_id AND s.actor_id=r.actor_id AND s.session_id=r.session_id AND (s.internal OR s.excluded OR s.erased)))
 AND (f.handoff_id IS NULL OR EXISTS(SELECT 1 FROM memory_capture_handoffs h
    JOIN memory_capture_sources s ON s.id=h.source_id WHERE h.id=f.handoff_id
    AND s.actor_id=r.actor_id AND s.session_id=r.session_id AND EXISTS(SELECT 1 FROM memory_facade_bindings b JOIN memory_facade_bindings rb ON rb.id=r.binding_id WHERE b.id=s.binding_id AND b.account_id=f.tenant_id AND (b.id=rb.id OR (b.scope_type='project' AND rb.scope_type='global_user' AND rb.account_id=b.account_id))) AND h.payload IS NOT NULL AND NOT s.internal AND NOT s.excluded AND NOT s.erased));

-- Statistics on whole vectors cost seconds and help no plan. Without them an
-- ANALYZE of these tables is cheap enough to run after 2% of changes, so the
-- planner keeps up with a project that grows quickly.
ALTER TABLE memory_search_documents SET (autovacuum_analyze_scale_factor=0.02);
ALTER TABLE memory_retrieval_vectors SET (autovacuum_analyze_scale_factor=0.02);
ALTER TABLE memory_search_documents ALTER terms SET STATISTICS 0, ALTER document SET STATISTICS 0;
ALTER TABLE memory_retrieval_vectors ALTER embedding SET STATISTICS 0,
 ALTER fast_embedding SET STATISTICS 0, ALTER scan_embedding SET STATISTICS 0;
ANALYZE memory_search_documents;
ANALYZE memory_retrieval_vectors;
