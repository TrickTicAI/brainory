-- EX-17: one sealed model credential per account and provider, shared by
-- every project's model surfaces. Replacing it reseals the same row under a
-- new revision, so every project uses the new key on its next call. The
-- ciphertext is bound to tenant, provider, ID and revision.
CREATE TABLE memory_provider_account_credentials (
 id uuid PRIMARY KEY,
 tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id),
 provider text NOT NULL CHECK(provider ~ '^[a-z][a-z0-9-]{0,63}$'),
 revision bigint NOT NULL DEFAULT 1 CHECK(revision>0),
 sealed bytea,
 revoked boolean NOT NULL DEFAULT false,
 -- Set when the stored key passed a live provider test; NULL when it was
 -- adopted from usage evidence or saved before any model used the provider.
 verified_at timestamptz,
 replaced_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 CHECK(revoked = (sealed IS NULL)),
 UNIQUE(tenant_id,provider)
);
-- Per-project copies are retired. Existing rows stay for provenance until the
-- adoption step revokes and erases them; no new sealed copy can be stored.
CREATE FUNCTION memory_provider_credentials_retired() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.sealed IS NOT NULL AND (TG_OP='INSERT' OR OLD.sealed IS DISTINCT FROM NEW.sealed) THEN
  RAISE EXCEPTION 'per-project provider credentials are retired; use the account credential'
   USING ERRCODE='check_violation';
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_provider_credentials_retired BEFORE INSERT OR UPDATE ON memory_provider_credentials
 FOR EACH ROW EXECUTE FUNCTION memory_provider_credentials_retired();
