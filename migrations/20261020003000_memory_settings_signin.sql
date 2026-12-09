-- EX-30: owner sign-in for the settings site, which has its own listener.
-- These are browser credentials only. They are separate tables from agent
-- grants, ADE service credentials and host credentials, and nothing here is
-- accepted on the agent API. No password, session token or setup code is
-- stored: only an Argon2id password hash and SHA-256 hashes of random secrets.
CREATE TABLE memory_settings_owners (
 account_id uuid PRIMARY KEY REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 password_hash text NOT NULL CHECK(password_hash LIKE '$argon2id$%'),
 -- Advances on every password change; sessions of an older revision are dead.
 password_revision bigint NOT NULL DEFAULT 1 CHECK(password_revision>0),
 password_set_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 failed_attempts integer NOT NULL DEFAULT 0 CHECK(failed_attempts>=0),
 failed_since timestamptz,
 locked_until timestamptz
);
-- One-time codes issued by `memory-service settings-setup-code`. A code sets
-- the first password only: it is refused while the account has a password.
CREATE TABLE memory_settings_setup_codes (
 id uuid PRIMARY KEY,
 account_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 code_hash text NOT NULL UNIQUE,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 expires_at timestamptz NOT NULL,
 used_at timestamptz
);
CREATE INDEX memory_settings_setup_codes_account ON memory_settings_setup_codes(account_id);
-- Removing the owner row (password reset) removes every session with it.
CREATE TABLE memory_settings_sessions (
 id uuid PRIMARY KEY,
 account_id uuid NOT NULL REFERENCES memory_settings_owners(account_id) ON DELETE CASCADE,
 token_hash text NOT NULL UNIQUE,
 password_revision bigint NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 last_seen_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 expires_at timestamptz NOT NULL,
 revoked_at timestamptz
);
CREATE INDEX memory_settings_sessions_account ON memory_settings_sessions(account_id);
