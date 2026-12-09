-- ADR 0224. Additive registry and extension seams; no scheduler or run store.
CREATE TABLE specialist_contexts (
 id uuid PRIMARY KEY, user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
 customer_id uuid REFERENCES hosted_customers(customer_id) ON DELETE CASCADE,
 operator_id uuid NOT NULL REFERENCES operators(id),
 revision bigint NOT NULL CHECK(revision>0), parent_id uuid REFERENCES specialist_contexts(id),
 kind text NOT NULL CHECK(kind IN ('personal','business','client')),
 spec bytea NOT NULL, archived boolean NOT NULL DEFAULT false,
 CHECK(parent_id IS NULL OR parent_id<>id)
);
CREATE INDEX specialist_context_owner ON specialist_contexts(user_id,customer_id,operator_id,id);
CREATE TABLE specialist_context_grants (
 context_id uuid NOT NULL REFERENCES specialist_contexts(id) ON DELETE CASCADE,
 operator_id uuid NOT NULL REFERENCES operators(id), revision bigint NOT NULL CHECK(revision>0),
 capabilities jsonb NOT NULL DEFAULT '[]', revoked boolean NOT NULL DEFAULT false,
 security_generation bigint NOT NULL DEFAULT security_issue_generation(),
 PRIMARY KEY(context_id,operator_id)
);
CREATE TABLE specialists (
 id uuid PRIMARY KEY, context_id uuid NOT NULL REFERENCES specialist_contexts(id) ON DELETE CASCADE,
 revision bigint NOT NULL CHECK(revision>0), current_version_id uuid NOT NULL,
 archived boolean NOT NULL DEFAULT false, UNIQUE(id,context_id)
);
CREATE TABLE specialist_config_versions (
 id uuid PRIMARY KEY, specialist_id uuid NOT NULL REFERENCES specialists(id) ON DELETE CASCADE,
 revision bigint NOT NULL CHECK(revision>0), config bytea NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(), UNIQUE(specialist_id,revision), UNIQUE(specialist_id,id)
);
ALTER TABLE specialists ADD CONSTRAINT specialist_current_version
 FOREIGN KEY(id,current_version_id) REFERENCES specialist_config_versions(specialist_id,id) DEFERRABLE INITIALLY DEFERRED;
CREATE FUNCTION specialist_version_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE EXCEPTION 'immutable specialist configuration'; END $$;
CREATE TRIGGER specialist_version_immutable BEFORE UPDATE ON specialist_config_versions
 FOR EACH ROW EXECUTE FUNCTION specialist_version_immutable();

-- The existing memory authority owns corpus, source incarnations and erasure.
-- Business bindings have a real context, no synthetic repository or global fallback.
ALTER TABLE memory_facade_bindings ADD COLUMN business_context_id uuid REFERENCES specialist_contexts(id);
ALTER TABLE memory_facade_bindings DROP CONSTRAINT memory_facade_bindings_scope_type_check;
ALTER TABLE memory_facade_bindings DROP CONSTRAINT memory_facade_bindings_check;
ALTER TABLE memory_facade_bindings ADD CONSTRAINT memory_binding_applicability CHECK (
 (scope_type='project' AND repository_id IS NOT NULL AND business_context_id IS NULL) OR
 (scope_type='global_user' AND repository_id IS NULL AND business_context_id IS NULL) OR
 (scope_type='business_context' AND repository_id IS NULL AND business_context_id IS NOT NULL
  AND upstream_project_id=business_context_id::text));
CREATE UNIQUE INDEX memory_facade_business_binding ON memory_facade_bindings(account_id,business_context_id)
 WHERE scope_type='business_context';
CREATE FUNCTION memory_business_binding_owner() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.business_context_id IS NOT NULL AND NOT EXISTS(
  SELECT 1 FROM specialist_contexts c JOIN memory_facade_accounts a
  ON a.user_id=c.user_id AND a.customer_id IS NOT DISTINCT FROM c.customer_id
  WHERE c.id=NEW.business_context_id AND a.id=NEW.account_id AND NOT c.archived AND a.revoked_at IS NULL
 ) THEN RAISE EXCEPTION 'business binding owner mismatch'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_business_binding_owner BEFORE INSERT OR UPDATE ON memory_facade_bindings
 FOR EACH ROW EXECUTE FUNCTION memory_business_binding_owner();
