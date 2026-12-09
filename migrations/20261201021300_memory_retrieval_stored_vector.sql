-- pg_restore validates generated expressions with an empty search_path.
-- Resolve the extension type even when this function runs during restore.
CREATE OR REPLACE FUNCTION public.memory_retrieval_fast_vector(a double precision[])
RETURNS public.vector LANGUAGE SQL IMMUTABLE STRICT PARALLEL SAFE AS $$
 SELECT CASE WHEN array_ndims(a) = 1 AND cardinality(a) BETWEEN 1 AND 4096
   AND 1.0 >= ALL(a) AND -1.0 <= ALL(a)
   AND (0.0001 <= ANY(a) OR -0.0001 >= ANY(a))
 THEN a::public.vector END
$$;

-- A lookup only needs the double-precision array for exact finalists and
-- legacy values. Keep the guarded float32 conversion current on every write.
ALTER TABLE memory_retrieval_vectors ADD COLUMN fast_embedding public.vector
    GENERATED ALWAYS AS (public.memory_retrieval_fast_vector(embedding)) STORED;
