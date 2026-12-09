-- Consolidation source/grant triggers invoke this helper as rs_runtime.
-- Invoker functions created by rs_migrator deliberately have no default
-- PUBLIC EXECUTE, so grant only this helper's exact signature.
REVOKE EXECUTE ON FUNCTION public.memory_consolidation_invalidate(uuid, uuid, uuid, uuid) FROM PUBLIC;
DO $grant$ BEGIN
    -- Creator-only tests and pre-role installations do not have rs_runtime.
    IF EXISTS (SELECT FROM pg_roles WHERE rolname = 'rs_runtime') THEN
        GRANT EXECUTE ON FUNCTION public.memory_consolidation_invalidate(uuid, uuid, uuid, uuid) TO rs_runtime;
    END IF;
END $grant$;
