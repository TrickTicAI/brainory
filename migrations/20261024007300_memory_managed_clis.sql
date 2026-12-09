-- CLI policy and qualification survive service/worker restarts. No credentials.
CREATE TABLE memory_managed_clis (
    account_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
    tool text NOT NULL CHECK (tool IN ('codex','claude')),
    state jsonb NOT NULL DEFAULT '{}',
    PRIMARY KEY (account_id, tool)
);
