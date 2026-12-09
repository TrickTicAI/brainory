-- Opaque host IDs and configured roots, never executable commands.
CREATE TABLE memory_operational_hosts (
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id), host_id uuid NOT NULL,
 repository_id uuid NOT NULL, workspace_id uuid NOT NULL, observation_id uuid NOT NULL,
 resolver_actor_id uuid NOT NULL, root text NOT NULL, revision bigint NOT NULL DEFAULT 1,
 enabled boolean NOT NULL DEFAULT true, PRIMARY KEY(binding_id,host_id,workspace_id)
);
CREATE TABLE memory_pointer_commands (
 id uuid PRIMARY KEY, binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 tenant_id uuid NOT NULL, item_id text NOT NULL, item_revision bigint NOT NULL,
 host_id uuid NOT NULL, workspace_id uuid NOT NULL, observation_id uuid NOT NULL,
 resolver_actor_id uuid NOT NULL, host_revision bigint NOT NULL,
 state text NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','matched','missing','wrong_type','offline','failed','expired')),
 request jsonb, result jsonb, expires_at timestamptz NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(), completed_at timestamptz,
 FOREIGN KEY(tenant_id,item_id) REFERENCES memory_item_versions(tenant_id,id)
);
CREATE TABLE memory_procedure_outcomes (
 id uuid PRIMARY KEY, binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 tenant_id uuid NOT NULL, item_id text NOT NULL, item_revision bigint NOT NULL,
 actor_id uuid NOT NULL, outcome text NOT NULL CHECK(outcome IN ('success','failure','unknown')),
 evidence jsonb, created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 FOREIGN KEY(tenant_id,item_id) REFERENCES memory_item_versions(tenant_id,id)
);
CREATE TABLE memory_procedure_references (
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 kind text NOT NULL CHECK(kind IN ('skill_version','workflow')), id text NOT NULL,
 revision text NOT NULL, active boolean NOT NULL DEFAULT true,
 PRIMARY KEY(binding_id,kind,id)
);
CREATE FUNCTION memory_operational_erasure() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE memory_pointer_commands c SET request=NULL,result=NULL,state='expired' FROM memory_item_versions v
 WHERE v.tenant_id=NEW.tenant_id AND v.lineage_id=NEW.lineage_id AND c.tenant_id=v.tenant_id AND c.item_id=v.id;
 UPDATE memory_procedure_outcomes o SET evidence=NULL FROM memory_item_versions v
 WHERE v.tenant_id=NEW.tenant_id AND v.lineage_id=NEW.lineage_id AND o.tenant_id=v.tenant_id AND o.item_id=v.id;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_operational_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_operational_erasure();
