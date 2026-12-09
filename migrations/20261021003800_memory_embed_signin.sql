-- EX-38: sign-in for the memory pages shown inside the ADE's Memory window.
-- The ADE's service credential buys a one-time ticket on the agent API; the
-- framed page spends it once on the settings listener for a short session.
-- Like the owner's sign-in these are browser credentials in their own tables:
-- nothing here is accepted on the agent API, and only SHA-256 hashes of the
-- random secrets are stored. A session carries the account and the actor of
-- the grant that bought the ticket, so it reaches exactly the memory that
-- actor's own owner grants reach and creates no grant of its own.
CREATE TABLE memory_settings_embed_tickets (
 id uuid PRIMARY KEY,
 account_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 actor_id uuid NOT NULL,
 -- The one page origin allowed to frame the pages with this ticket.
 embed_origin text NOT NULL CHECK(embed_origin ~ '^https?://[^/?#@]+$'),
 ticket_hash text NOT NULL UNIQUE,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 expires_at timestamptz NOT NULL,
 used_at timestamptz
);
CREATE INDEX memory_settings_embed_tickets_account ON memory_settings_embed_tickets(account_id);
CREATE TABLE memory_settings_embed_sessions (
 id uuid PRIMARY KEY,
 account_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 actor_id uuid NOT NULL,
 embed_origin text NOT NULL,
 token_hash text NOT NULL UNIQUE,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 expires_at timestamptz NOT NULL,
 revoked_at timestamptz
);
CREATE INDEX memory_settings_embed_sessions_account ON memory_settings_embed_sessions(account_id);
