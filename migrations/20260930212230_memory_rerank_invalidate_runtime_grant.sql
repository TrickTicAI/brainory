-- Item/source/policy triggers execute as rs_runtime and call this invoker
-- helper. Fresh provisioning deliberately leaves new functions private, so
-- without this grant every fixture import reaching the trigger is unavailable.
-- Restore-time reprovisioning already grants invoker helpers and masked the gap.
REVOKE EXECUTE ON FUNCTION public.memory_rerank_invalidate(uuid, uuid, uuid, text) FROM PUBLIC;
DO $grant$ BEGIN
    IF EXISTS (SELECT FROM pg_roles WHERE rolname = 'rs_runtime') THEN
        GRANT EXECUTE ON FUNCTION public.memory_rerank_invalidate(uuid, uuid, uuid, text) TO rs_runtime;
    END IF;
END $grant$;
