-- Semantic recall scores vectors with memory_retrieval_cosine while serving as
-- rs_runtime, and functions created by rs_migrator deliberately have no default
-- PUBLIC EXECUTE. 20260927192000_memory_retrieval.sql created the function
-- without a runtime grant, so every recall that reached the semantic stage
-- failed with "permission denied" (surfaced as Unavailable).
REVOKE EXECUTE ON FUNCTION public.memory_retrieval_cosine(double precision[], double precision[]) FROM PUBLIC;
DO $grant$ BEGIN
    -- Creator-only test databases and pre-role installations have no runtime
    -- role. The serving migration runner requires it before applying migrations.
    IF EXISTS (SELECT FROM pg_roles WHERE rolname = 'rs_runtime') THEN
        GRANT EXECUTE ON FUNCTION public.memory_retrieval_cosine(double precision[], double precision[]) TO rs_runtime;
    END IF;
END $grant$;
