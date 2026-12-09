-- Memory-only provider custody and admission. Does not activate an authority.
CREATE TABLE memory_provider_credentials (
 id uuid PRIMARY KEY,
 tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id),
 binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 surface text NOT NULL,
 revision bigint NOT NULL DEFAULT 1,
 sealed bytea,
 revoked boolean NOT NULL DEFAULT false,
 CHECK(revoked = (sealed IS NULL))
);
CREATE TABLE memory_provider_assignments (
 binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 surface text NOT NULL,
 revision bigint NOT NULL DEFAULT 1,
 active_revision bigint NOT NULL DEFAULT 0,
 active jsonb NOT NULL,
 draft jsonb,
 health text NOT NULL DEFAULT 'unverified',
 checked_at timestamptz,
 active_health text NOT NULL DEFAULT 'unverified',
 active_checked_at timestamptz,
 verified_context jsonb,
 PRIMARY KEY(binding_id,surface)
);
CREATE TABLE memory_provider_history (
 id bigserial PRIMARY KEY,
 binding_id uuid NOT NULL,
 surface text NOT NULL,
 revision bigint NOT NULL,
 active jsonb NOT NULL,
 changed_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE(binding_id,surface,revision)
);
-- One tenant cap AND one project cap apply; neither can increase the other.
CREATE TABLE memory_provider_policies (
 tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id),
 scope_id uuid PRIMARY KEY,
 revision bigint NOT NULL DEFAULT 1,
 policy jsonb NOT NULL
);
-- A dispatch intent survives timeouts/crashes. Unknown costs retain the full
-- reservation; expiry releases concurrency but never refunds unknown spend.
CREATE TABLE memory_provider_usage (
 id uuid PRIMARY KEY,
 tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id),
 -- The worker holds the item-store state FOR UPDATE across model dispatch.
 -- Referencing that row from an independent admission transaction would wait
 -- on its own caller. The authenticated binding row uses compatible share locks.
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL,
 surface text NOT NULL,
 assignment_revision bigint NOT NULL,
 assignment jsonb NOT NULL,
 state text NOT NULL CHECK(state IN ('reserved','dispatched','succeeded','failed','cancelled')),
 purpose text NOT NULL,
 attempts integer NOT NULL DEFAULT 0,
 requests_reserved integer NOT NULL CHECK(requests_reserved BETWEEN 1 AND 3),
 reserved_microusd bigint NOT NULL CHECK(reserved_microusd>=0),
 cost jsonb NOT NULL DEFAULT '{"source":"unknown"}',
 observed_model text,
 observed_revision text,
 lineages uuid[] NOT NULL,
 incarnations uuid[] NOT NULL,
 response jsonb,
 request_mac text,
 expires_at timestamptz NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 CHECK(octet_length(response::text)<=65536)
);
CREATE INDEX memory_provider_usage_budget ON memory_provider_usage(tenant_id,created_at);
CREATE INDEX memory_provider_usage_binding ON memory_provider_usage(binding_id,created_at);
CREATE INDEX memory_provider_usage_inflight ON memory_provider_usage(tenant_id,expires_at)
 WHERE state IN ('reserved','dispatched');
CREATE TABLE memory_provider_mutations (
 binding_id uuid NOT NULL, actor_id uuid NOT NULL, request_key text NOT NULL,
 request_mac text NOT NULL, receipt_id uuid NOT NULL, response jsonb NOT NULL,
 PRIMARY KEY(binding_id,actor_id,request_key)
);
CREATE FUNCTION memory_provider_erased() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_provider_usage SET response=NULL,request_mac=NULL,state=CASE WHEN state='succeeded' THEN state ELSE 'cancelled' END
 WHERE binding_id=NEW.binding_id AND (NEW.lineage_id=ANY(lineages) OR NEW.source_incarnation=ANY(incarnations));
 RETURN NEW;
END $$;
CREATE TRIGGER memory_provider_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_provider_erased();
CREATE FUNCTION memory_provider_policy_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF (NEW.policy_epochs,NEW.permission_revision,NEW.deletion_watermark,NEW.mode,NEW.paused,NEW.restore_ready)
 IS DISTINCT FROM (OLD.policy_epochs,OLD.permission_revision,OLD.deletion_watermark,OLD.mode,OLD.paused,OLD.restore_ready) THEN
 UPDATE memory_provider_usage SET response=NULL,request_mac=NULL,
 state=CASE WHEN state='succeeded' THEN state ELSE 'cancelled' END WHERE binding_id=NEW.binding_id;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_provider_policy_changed AFTER UPDATE ON memory_item_store_state
 FOR EACH ROW EXECUTE FUNCTION memory_provider_policy_changed();
CREATE FUNCTION memory_provider_grant_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_provider_usage SET response=NULL,request_mac=NULL,
 state=CASE WHEN state='succeeded' THEN state ELSE 'cancelled' END
 WHERE binding_id=NEW.binding_id AND actor_id=NEW.actor_id;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_provider_grant_changed AFTER UPDATE ON memory_facade_grants
 FOR EACH ROW EXECUTE FUNCTION memory_provider_grant_changed();
