-- Owned identity anchors for the unchanged memory schema. No ADE login APIs.
CREATE EXTENSION IF NOT EXISTS pgcrypto;
CREATE EXTENSION IF NOT EXISTS vector;
CREATE TABLE users (id uuid PRIMARY KEY DEFAULT gen_random_uuid(), display_name text NOT NULL, created_at timestamptz NOT NULL DEFAULT now());
CREATE TABLE hosted_customers (customer_id uuid PRIMARY KEY, status text NOT NULL DEFAULT 'active');
CREATE TABLE operators (id uuid PRIMARY KEY, disabled_at timestamptz);
CREATE TABLE security_state (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    -- Pinned from the independent fence at first bind. NULL = never provisioned.
    namespace uuid,
    deployment_binding uuid,
    -- JSON array of the owner's recovery public keys (RecoveryKeyRecord), so a
    -- register rewritten under another key is rejected, not adopted.
    recovery_keys jsonb NOT NULL DEFAULT '[]'::jsonb,
    -- Once true, a missing or unreadable fence is a closed gate, never a
    -- first-run bootstrap.
    fence_required boolean NOT NULL DEFAULT false,
    generation bigint NOT NULL DEFAULT 0 CHECK (generation >= 0),
    mode text NOT NULL DEFAULT 'active' CHECK (mode IN ('active', 'locked', 'recovering')),
    incident_id uuid,
    applied_register_seq bigint NOT NULL DEFAULT 0 CHECK (applied_register_seq >= 0),
    -- Post-incident admin authority is bound to a reviewed configuration, so
    -- re-reading the pre-incident environment cannot re-enable it. Ignored at
    -- generation 0, where the configured admin token keeps working as before.
    admin_binding_digest text,
    loopback_admin boolean NOT NULL DEFAULT false,
    google_issuance boolean NOT NULL DEFAULT true,
    locked_at timestamptz,
    resumed_at timestamptz,
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((mode = 'active') = (incident_id IS NULL))
);

INSERT INTO security_state DEFAULT VALUES;

-- The register is monotonic: no transition may lower the generation, skip the
-- review step on the way out of a hold, forget the installation it belongs to,
-- or disappear. These rules bind the serving role; they are not the fence.
CREATE FUNCTION security_state_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'security_state cannot be deleted' USING ERRCODE = 'restrict_violation';
    END IF;
    IF NEW.generation < OLD.generation THEN
        RAISE EXCEPTION 'security generation cannot decrease' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.applied_register_seq < OLD.applied_register_seq THEN
        RAISE EXCEPTION 'applied register sequence cannot decrease' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.namespace IS NOT NULL AND NEW.namespace IS DISTINCT FROM OLD.namespace THEN
        RAISE EXCEPTION 'installation namespace is immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.fence_required AND NOT NEW.fence_required THEN
        RAISE EXCEPTION 'the restore fence cannot be made optional again' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.mode = 'active' AND OLD.mode = 'locked' THEN
        RAISE EXCEPTION 'a hold is left only through recovery' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.mode = 'active' AND OLD.mode <> 'active' AND NEW.generation <> OLD.generation THEN
        RAISE EXCEPTION 'resume cannot change the generation' USING ERRCODE = 'check_violation';
    END IF;
    NEW.updated_at := now();
    RETURN NEW;
END $$;

CREATE TRIGGER security_state_guard
    BEFORE UPDATE OR DELETE ON security_state
    FOR EACH ROW EXECUTE FUNCTION security_state_guard();

CREATE FUNCTION security_lock_key() RETURNS bigint
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$ SELECT 5932189945426042673::bigint $$;

-- Every function below names `public.` explicitly: a column default runs under
-- the caller's search_path, and nothing a caller puts on that path may ever be
-- mistaken for the security state.
--
-- The generation a row written *now* belongs to. While a hold is in force the
-- answer is -1, which no generation ever equals: a request admitted before the
-- cutoff that writes after it produces authority that was never valid. The
-- only exception is a recovery-grant redemption, which opts in per transaction
-- and stamps the staged post-incident generation. A legacy writer that omits
-- the column gets the same default, so a rollback binary cannot mint authority
-- across a hold either.
CREATE FUNCTION security_issue_generation() RETURNS bigint
LANGUAGE sql VOLATILE AS $$
    SELECT CASE
        WHEN s.mode = 'active' THEN s.generation
        WHEN s.mode = 'recovering'
             AND current_setting('remote_session.recovery_issuance', true) = 'on'
            THEN s.generation
        ELSE -1
    END
    FROM public.security_state s WHERE s.singleton
$$;

-- True only for authority issued in the current generation while no hold is in
-- force. NULL and unknown generations are denied, never assumed.
CREATE FUNCTION security_authority_current(row_generation bigint) RETURNS boolean
LANGUAGE plpgsql VOLATILE AS $$
BEGIN
    PERFORM pg_advisory_xact_lock_shared(public.security_lock_key());
    RETURN row_generation IS NOT NULL AND EXISTS (
        SELECT 1 FROM public.security_state s
        WHERE s.singleton AND s.mode = 'active' AND s.generation = row_generation
    );
END $$;
