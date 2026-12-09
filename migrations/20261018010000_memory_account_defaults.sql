-- EX-18: account-level model defaults. The owner makes one binding's tested
-- active assignment the account default for its surface; every binding of
-- the account then follows it, and bindings created automatically on first
-- use start with it. Defaults name no key: model calls use the account's key
-- for the provider (EX-17), never a copy per project.
CREATE TABLE memory_account_model_defaults (
 account_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 surface text NOT NULL,
 revision bigint NOT NULL CHECK(revision>0),
 assignment jsonb NOT NULL CHECK(assignment #> '{selection,credential}' IS NULL OR assignment #> '{selection,credential}'='null'::jsonb),
 source_binding_id uuid REFERENCES memory_facade_bindings(id),
 updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(account_id,surface)
);
-- The account default revision a binding's surface last followed. A later
-- per-binding change sticks until the default itself changes again.
ALTER TABLE memory_provider_assignments ADD COLUMN default_revision bigint;
