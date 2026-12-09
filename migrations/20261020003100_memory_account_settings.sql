-- EX-31: account-level settings. Who changed an account or a model and when,
-- and the account-wide re-index a Search model change starts.
CREATE TABLE memory_account_settings_history (
 id bigserial PRIMARY KEY,
 account_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 actor_id uuid NOT NULL,
 actor_kind text NOT NULL,
 -- The project the owner acted from; the change itself covers the account.
 binding_id uuid,
 kind text NOT NULL CHECK(kind IN ('account','model','index','worker')),
 subject text NOT NULL CHECK(length(subject) BETWEEN 1 AND 64),
 action text NOT NULL CHECK(length(action) BETWEEN 1 AND 64),
 -- Model names and counts only; never key material.
 detail jsonb NOT NULL DEFAULT '{}' CHECK(jsonb_typeof(detail)='object' AND octet_length(detail::text)<=2048),
 changed_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX memory_account_settings_history_account ON memory_account_settings_history(account_id,id DESC);

-- One run per Search model change. Each project backfills a separate index
-- and switches to it only when complete; the old index serves until then.
-- Cancelling stops the backfill and leaves every existing index in place.
CREATE TABLE memory_account_reindexes (
 id uuid PRIMARY KEY,
 account_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 revision bigint NOT NULL DEFAULT 1 CHECK(revision>0),
 state text NOT NULL DEFAULT 'running' CHECK(state IN ('running','ready','failed','cancelled')),
 -- The account's Search default this run brings every project to.
 default_revision bigint NOT NULL,
 model jsonb NOT NULL,
 actor_id uuid NOT NULL,
 started_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 finished_at timestamptz
);
CREATE UNIQUE INDEX memory_account_reindexes_running ON memory_account_reindexes(account_id) WHERE state='running';
CREATE INDEX memory_account_reindexes_account ON memory_account_reindexes(account_id,started_at DESC);
CREATE TABLE memory_account_reindex_projects (
 run_id uuid NOT NULL REFERENCES memory_account_reindexes(id) ON DELETE CASCADE,
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 state text NOT NULL DEFAULT 'waiting' CHECK(state IN ('waiting','indexing','ready','blocked','failed')),
 reason text CHECK(reason IS NULL OR length(reason)<=200),
 -- The project's current backfill (memory_embedding_reindexes), if any.
 reindex_id uuid,
 attempts integer NOT NULL DEFAULT 0,
 total bigint NOT NULL DEFAULT 0,
 indexed bigint NOT NULL DEFAULT 0,
 updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(run_id,binding_id)
);
CREATE INDEX memory_account_reindex_projects_due ON memory_account_reindex_projects(state,updated_at);
