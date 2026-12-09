-- EX-39: the first-run guide of the settings site.
-- An account with a row here has finished (or left) the guide; the site then
-- opens on its ordinary pages. An install that already has an owner password
-- was set up before the guide existed, so it starts finished.
CREATE TABLE memory_first_run (
 account_id uuid PRIMARY KEY REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 finished_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
INSERT INTO memory_first_run(account_id) SELECT account_id FROM memory_settings_owners;

-- How the owner reaches this install from other devices (decision of
-- 12 October 2026 in docs/plans/memory-settings-ui.md). No row: this computer
-- only, as installed. The certificate and its key are files on the host, never
-- rows here.
CREATE TABLE memory_site_address (
 only_row boolean PRIMARY KEY DEFAULT true CHECK(only_row),
 mode text NOT NULL CHECK(mode IN ('local','address','certificate')),
 -- The HTTPS address of the settings site, and of the agent API for coding
 -- agents on other computers.
 site_origin text,
 agent_origin text,
 -- Certificate mode: the ports Memory serves HTTPS on itself.
 site_port integer CHECK(site_port BETWEEN 1 AND 65535),
 agent_port integer CHECK(agent_port BETWEEN 1 AND 65535),
 -- Set when the signed-in owner opens the site through site_origin.
 verified_at timestamptz,
 updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 CHECK(mode='local' OR site_origin IS NOT NULL),
 CHECK(mode<>'certificate' OR (site_port IS NOT NULL AND agent_port IS NOT NULL AND agent_origin IS NOT NULL))
);

-- One-time codes the site shows inside the copyable install step for a coding
-- agent's computer. The installer exchanges the code for that computer's host
-- credential, so no long-lived secret is shown in a browser. Only the SHA-256
-- of the code is stored.
CREATE TABLE memory_host_install_codes (
 id uuid PRIMARY KEY,
 account_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 code_hash text NOT NULL UNIQUE,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 expires_at timestamptz NOT NULL,
 used_at timestamptz,
 host_credential_id uuid REFERENCES memory_host_credentials(id) ON DELETE SET NULL,
 -- The installer's own report, sent with the new credential once it finished.
 reported_at timestamptz,
 report jsonb
);
CREATE INDEX memory_host_install_codes_account ON memory_host_install_codes(account_id, created_at DESC);
