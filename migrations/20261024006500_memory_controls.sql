-- EX-65: capture policy at account, project and session level, the
-- connected-computer inventory with owner approval, and scope promotions.
-- ADR 0007, docs/specs/memory-controls-v1.md.

-- What the owner asked for at each level. The service applies the effective
-- account/project result to each project's own store state (mode, pause and a
-- new policy epoch), so every existing gate keeps enforcing it. No row: the
-- level has never been saved; a project then keeps its provisioned mode.
CREATE TABLE memory_control_policies (
 id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
 account_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 level text NOT NULL CHECK (level IN ('account','project','session')),
 binding_id uuid REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
 session_id text CHECK (session_id IS NULL OR length(session_id) BETWEEN 1 AND 200),
 mode text NOT NULL CHECK (mode IN ('inherit','learn','read_only','off')),
 paused boolean NOT NULL DEFAULT false,
 -- A pause with an end; NULL with paused means until resumed.
 paused_until timestamptz,
 -- Where models may process memory: a subset of local and cloud. NULL inherits.
 allowed_processing_locations text[]
   CHECK (allowed_processing_locations IS NULL OR allowed_processing_locations <@ ARRAY['local','cloud']::text[]),
 -- Whether a sensitive memory may be used in every project. NULL inherits.
 promote_sensitive boolean,
 revision bigint NOT NULL DEFAULT 1 CHECK (revision>0),
 updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 updated_by uuid,
 CHECK (paused_until IS NULL OR paused),
 CHECK ((level='account' AND binding_id IS NULL AND session_id IS NULL AND mode<>'inherit')
     OR (level='project' AND binding_id IS NOT NULL AND session_id IS NULL)
     OR (level='session' AND binding_id IS NOT NULL AND session_id IS NOT NULL
         AND allowed_processing_locations IS NULL AND promote_sensitive IS NULL))
);
CREATE UNIQUE INDEX memory_control_policies_level ON memory_control_policies
 (account_id,level,coalesce(binding_id,'00000000-0000-0000-0000-000000000000'::uuid),coalesce(session_id,''));
CREATE INDEX memory_control_policies_pause_end ON memory_control_policies(paused_until) WHERE paused_until IS NOT NULL;

-- The never-capture list shares the existing exclusion rules, so document
-- admission and local memory-file sync keep enforcing every rule and a change
-- moves the account or project policy epoch (memory_document_exclusion_epoch).
-- A glob rule keeps its pattern as written and the anchored regular expression
-- the service derived from it.
ALTER TABLE memory_document_exclusions DROP CONSTRAINT memory_document_exclusions_match_kind_check;
ALTER TABLE memory_document_exclusions ADD CONSTRAINT memory_document_exclusions_match_kind_check
 CHECK (match_kind IN ('exact','prefix','glob'));
ALTER TABLE memory_document_exclusions ADD COLUMN pattern_regex text;
ALTER TABLE memory_document_exclusions ADD CONSTRAINT memory_document_exclusions_glob_regex
 CHECK ((match_kind='glob') = (pattern_regex IS NOT NULL));

-- Connected computers. A host credential is this inventory's row: the
-- installer reports its computer's name, client version and agents; requests
-- keep it current. A credential from the Connected agents page waits for the
-- owner's approval; every credential issued before this change, by an
-- operator or by the first-run guide is approved when issued.
ALTER TABLE memory_host_credentials
 ADD COLUMN approved_at timestamptz DEFAULT clock_timestamp(),
 ADD COLUMN created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 ADD COLUMN hostname text CHECK (hostname IS NULL OR length(hostname) BETWEEN 1 AND 255),
 ADD COLUMN client_version text CHECK (client_version IS NULL OR length(client_version) BETWEEN 1 AND 64),
 ADD COLUMN agents jsonb NOT NULL DEFAULT '{}',
 ADD COLUMN report_state text CHECK (report_state IS NULL OR report_state IN ('healthy','misconfigured','unsupported')),
 ADD COLUMN reported_at timestamptz,
 ADD COLUMN last_seen_at timestamptz,
 ADD COLUMN last_capture_at timestamptz;
ALTER TABLE memory_host_install_codes ADD COLUMN requires_approval boolean NOT NULL DEFAULT false;

-- A scope promotion is previewed like an applicability change.
ALTER TABLE memory_item_previews DROP CONSTRAINT memory_item_previews_kind_check;
ALTER TABLE memory_item_previews ADD CONSTRAINT memory_item_previews_kind_check
 CHECK (kind IN ('applicability','erasure','local_resync','scope_promotion'));

-- A scope promotion: the owner's decision to use one memory in every project.
-- The successor version keeps the lineage, predecessor link and sources; this
-- row is its write decision.
CREATE TABLE memory_scope_promotions (
 id uuid PRIMARY KEY,
 tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 source_binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 target_binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL,
 lineage_id uuid NOT NULL,
 source_item_id text NOT NULL,
 result_item_id text NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE (tenant_id,source_item_id)
);
CREATE INDEX memory_scope_promotions_lineage ON memory_scope_promotions(tenant_id,lineage_id);
