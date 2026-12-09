-- Rerank invalidation runs inside memory triggers fired by serving writes as
-- rs_runtime, and functions created by rs_migrator deliberately have no default
-- PUBLIC EXECUTE. 20260930141526_memory_rerank_artifacts.sql created the helper
-- without a runtime grant, so every item-store write that fired those triggers
-- failed with "permission denied" (surfaced as Unavailable).
REVOKE EXECUTE ON FUNCTION public.memory_rerank_invalidate(uuid, uuid, uuid, text) FROM PUBLIC;
DO $grant$ BEGIN
    -- Creator-only test databases and pre-role installations have no runtime
    -- role. The serving migration runner requires it before applying migrations.
    IF EXISTS (SELECT FROM pg_roles WHERE rolname = 'rs_runtime') THEN
        GRANT EXECUTE ON FUNCTION public.memory_rerank_invalidate(uuid, uuid, uuid, text) TO rs_runtime;
    END IF;
END $grant$;
