-- Fast ordering for ordinary embeddings. Historical arrays outside this
-- numerical range take the original double-precision scoring path.
CREATE FUNCTION memory_retrieval_fast_vector(a double precision[])
RETURNS vector LANGUAGE SQL IMMUTABLE STRICT PARALLEL SAFE AS $$
 SELECT CASE WHEN array_ndims(a) = 1 AND cardinality(a) BETWEEN 1 AND 4096
   AND 1.0 >= ALL(a) AND -1.0 <= ALL(a)
   AND (0.0001 <= ANY(a) OR -0.0001 >= ANY(a))
 THEN a::vector END
$$;
REVOKE EXECUTE ON FUNCTION memory_retrieval_fast_vector(double precision[]) FROM PUBLIC;
DO $$
BEGIN
 IF EXISTS (SELECT FROM pg_roles WHERE rolname='rs_runtime') THEN
   GRANT EXECUTE ON FUNCTION memory_retrieval_fast_vector(double precision[]) TO rs_runtime;
 END IF;
END $$;
