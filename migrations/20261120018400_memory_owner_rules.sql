-- EX-184: owner rules by theme, stored with the memory.
--
-- Additive only. No item version is written or changed: themes are kept
-- beside a rule, keyed by its lineage, so a correction (a new version of the
-- same lineage) keeps them and history and ids are untouched. No row in
-- memory_rule_settings means off, so applying this migration changes no
-- serving. Theme names and descriptions are the owner's own labels; a tag row
-- holds theme names only, never memory text.

-- One owner setting per global memory (the account's own scope).
CREATE TABLE memory_rule_settings (
    binding_id uuid PRIMARY KEY REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
    enabled boolean NOT NULL DEFAULT false,
    -- The rules' own allowance at a task start, apart from task memory and
    -- the standing brief.
    max_bytes integer NOT NULL DEFAULT 4000 CHECK (max_bytes BETWEEN 512 AND 4000),
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    updated_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

-- The fixed list of kinds of work. A retired theme keeps its row.
CREATE TABLE memory_rule_themes (
    id bigserial PRIMARY KEY,
    binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
    name text NOT NULL CHECK (length(btrim(name)) BETWEEN 1 AND 80 AND name !~ '[[:cntrl:]]'),
    description text NOT NULL CHECK (length(description) <= 400),
    position integer NOT NULL CHECK (position >= 0),
    receipt_id uuid,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    retired_at timestamptz,
    retired_by uuid
);
CREATE UNIQUE INDEX memory_rule_themes_current ON memory_rule_themes(binding_id, name) WHERE retired_at IS NULL;

-- Theme vectors in the binding's embedding space; rebuilt when the
-- vocabulary changes. A rule is tagged by comparing its own stored vector
-- with these, so tagging makes no provider call.
CREATE TABLE memory_rule_theme_vectors (
    binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
    name text NOT NULL,
    model_space jsonb NOT NULL,
    embedding double precision[] NOT NULL CHECK (cardinality(embedding) BETWEEN 1 AND 4096),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (binding_id, name, model_space)
);

-- A rule's themes. `save` rows come from the save path (below); `backfill`
-- rows from an owner-reviewed list, `owner` rows from the owner's own edit.
-- A reviewed row wins over a save row. Rows are retired, never deleted, so a
-- backfill receipt can be reverted and the history read.
CREATE TABLE memory_rule_tags (
    id bigserial PRIMARY KEY,
    tenant_id uuid NOT NULL,
    binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
    lineage_id uuid NOT NULL,
    item_revision bigint NOT NULL CHECK (item_revision > 0),
    themes text[] NOT NULL CHECK (cardinality(themes) BETWEEN 1 AND 4),
    source text NOT NULL CHECK (source IN ('save', 'backfill', 'owner')),
    receipt_id uuid,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    retired_at timestamptz
);
CREATE INDEX memory_rule_tags_lineage ON memory_rule_tags(binding_id, lineage_id) WHERE retired_at IS NULL;
CREATE INDEX memory_rule_tags_receipt ON memory_rule_tags(receipt_id) WHERE receipt_id IS NOT NULL;

-- The tags in force for each lineage: the newest reviewed row, else the
-- newest save row.
CREATE VIEW memory_rule_current_tags AS
SELECT DISTINCT ON (binding_id, lineage_id)
    tenant_id, binding_id, lineage_id, item_revision, themes, source, receipt_id, created_at
FROM memory_rule_tags
WHERE retired_at IS NULL
ORDER BY binding_id, lineage_id, (source <> 'save') DESC, id DESC;

-- Owner-reviewed sections that merge rules applying to every task. Proposed
-- text is delivered nowhere. Accepting one makes it an owner-designated
-- standing instruction (item_lineage), delivered by the standing brief.
CREATE TABLE memory_rule_sections (
    id uuid PRIMARY KEY,
    tenant_id uuid NOT NULL,
    binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
    name text NOT NULL CHECK (length(btrim(name)) BETWEEN 1 AND 80 AND name !~ '[[:cntrl:]]'),
    theme text,
    state text NOT NULL CHECK (state IN ('proposed', 'accepted', 'rejected', 'withdrawn')),
    proposed_text text CHECK (length(proposed_text) <= 4000),
    -- [{"lineage_id": "...", "revision": n}] as proposed, then as accepted.
    members jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(members) = 'array' AND jsonb_array_length(members) <= 200),
    accepted_members jsonb CHECK (accepted_members IS NULL OR jsonb_typeof(accepted_members) = 'array'),
    item_lineage uuid,
    erased_member boolean NOT NULL DEFAULT false,
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    receipt_id uuid,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    decided_at timestamptz
);
CREATE INDEX memory_rule_sections_binding ON memory_rule_sections(binding_id, state);
CREATE INDEX memory_rule_sections_item ON memory_rule_sections(binding_id, item_lineage) WHERE item_lineage IS NOT NULL;

-- Owner-route receipts for backfills and their reversal.
CREATE TABLE memory_rule_receipts (
    id uuid PRIMARY KEY,
    binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id) ON DELETE CASCADE,
    actor_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('backfill', 'revert')),
    -- Counts and ids only; never memory text.
    summary jsonb NOT NULL,
    reverts uuid REFERENCES memory_rule_receipts(id),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

-- The save path's themes for one stored vector: those within 0.03 of the
-- closest, at most two. `every task` is never assigned automatically; only
-- the owner's reviewed list assigns it.
CREATE FUNCTION memory_rule_vector_themes(p_binding uuid, p_vector double precision[], p_space jsonb)
RETURNS text[] LANGUAGE sql STABLE AS $$
    WITH scored AS (
        SELECT t.name, memory_retrieval_cosine(tv.embedding, p_vector) AS score
        FROM memory_rule_themes t
        JOIN memory_rule_theme_vectors tv ON tv.binding_id = t.binding_id AND tv.name = t.name AND tv.model_space = p_space
        WHERE t.binding_id = p_binding AND t.retired_at IS NULL AND t.name <> 'every task'
    ), best AS (SELECT max(score) AS top FROM scored)
    SELECT array_agg(name ORDER BY score DESC, name)
    FROM (SELECT s.name, s.score FROM scored s, best b
          WHERE s.score IS NOT NULL AND s.score >= b.top - 0.03
          ORDER BY s.score DESC, s.name LIMIT 2) chosen
$$;

-- Tag one current owner rule from its stored vector, unless reviewed themes
-- already cover its lineage or a row exists for this revision. Nothing is
-- written until the owner has stored a vocabulary (it has theme vectors).
-- Returns whether a row was written.
CREATE FUNCTION memory_rule_tag_item(p_tenant uuid, p_item text, p_space jsonb, p_vector double precision[])
RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE r record; chosen text[];
BEGIN
    SELECT v.binding_id, v.lineage_id, v.revision INTO r
    FROM memory_item_versions v
    JOIN memory_facade_bindings b ON b.id = v.binding_id AND b.scope_type = 'global_user'
    WHERE v.tenant_id = p_tenant AND v.id = p_item AND v.is_latest AND v.status = 'active'
      AND v.recorded_until IS NULL AND v.payload IS NOT NULL
      AND v.payload #>> '{applicability,kind}' = 'owner_preference';
    IF NOT FOUND THEN RETURN false; END IF;
    IF EXISTS (SELECT 1 FROM memory_rule_tags t WHERE t.binding_id = r.binding_id AND t.lineage_id = r.lineage_id
               AND t.retired_at IS NULL AND (t.source <> 'save' OR t.item_revision >= r.revision)) THEN
        RETURN false;
    END IF;
    chosen := memory_rule_vector_themes(r.binding_id, p_vector, p_space);
    IF chosen IS NULL OR cardinality(chosen) = 0 THEN RETURN false; END IF;
    INSERT INTO memory_rule_tags(tenant_id, binding_id, lineage_id, item_revision, themes, source)
    VALUES (p_tenant, r.binding_id, r.lineage_id, r.revision, chosen, 'save');
    RETURN true;
END $$;

-- The save path: a rule is tagged when its vector is written, which happens
-- after every save and every correction (a new version gets a new vector).
CREATE FUNCTION memory_rule_vector_saved() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM memory_rule_tag_item(NEW.tenant_id, NEW.item_id, NEW.model_space, NEW.embedding);
    RETURN NULL;
END $$;
CREATE TRIGGER memory_rule_vector_saved AFTER INSERT OR UPDATE OF embedding ON memory_retrieval_vectors
    FOR EACH ROW EXECUTE FUNCTION memory_rule_vector_saved();

-- Rules saved before the theme vectors existed are tagged when they are
-- stored; returns how many rows were written.
CREATE FUNCTION memory_rule_tag_untagged(p_binding uuid, p_space jsonb) RETURNS integer LANGUAGE plpgsql AS $$
DECLARE n integer := 0; r record;
BEGIN
    FOR r IN
        SELECT v.tenant_id, v.id, e.embedding
        FROM memory_item_versions v
        JOIN memory_retrieval_vectors e ON e.tenant_id = v.tenant_id AND e.item_id = v.id
             AND e.item_revision = v.revision AND e.model_space = p_space
        WHERE v.binding_id = p_binding AND v.is_latest AND v.status = 'active' AND v.payload IS NOT NULL
          AND v.payload #>> '{applicability,kind}' = 'owner_preference'
          AND NOT EXISTS (SELECT 1 FROM memory_rule_tags t WHERE t.binding_id = v.binding_id
                          AND t.lineage_id = v.lineage_id AND t.retired_at IS NULL
                          AND (t.source <> 'save' OR t.item_revision >= v.revision))
        ORDER BY v.id
        LIMIT 2000
    LOOP
        IF memory_rule_tag_item(r.tenant_id, r.id, p_space, r.embedding) THEN n := n + 1; END IF;
    END LOOP;
    RETURN n;
END $$;

-- Erasure reaches everything derived from a rule: a proposed section loses
-- its text, an accepted one is withheld from the standing brief until the
-- owner reviews it, and the rule's tags are retired.
CREATE FUNCTION memory_rule_erasure() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE member jsonb := jsonb_build_array(jsonb_build_object('lineage_id', NEW.lineage_id::text));
BEGIN
    UPDATE memory_rule_sections s
       SET erased_member = true,
           proposed_text = NULL,
           state = CASE WHEN s.state = 'proposed' THEN 'withdrawn' ELSE s.state END,
           revision = s.revision + 1
     WHERE s.tenant_id = NEW.tenant_id AND (s.members @> member OR coalesce(s.accepted_members, '[]') @> member);
    UPDATE memory_rule_tags SET retired_at = clock_timestamp()
     WHERE tenant_id = NEW.tenant_id AND lineage_id = NEW.lineage_id AND retired_at IS NULL;
    RETURN NEW;
END $$;
CREATE TRIGGER memory_rule_erased AFTER INSERT ON memory_item_erasure_fences
    FOR EACH ROW EXECUTE FUNCTION memory_rule_erasure();

REVOKE EXECUTE ON FUNCTION memory_rule_vector_themes(uuid, double precision[], jsonb),
    memory_rule_tag_item(uuid, text, jsonb, double precision[]),
    memory_rule_tag_untagged(uuid, jsonb) FROM PUBLIC;
DO $grant$ BEGIN
    -- Creator-only test databases have no runtime role.
    IF EXISTS (SELECT FROM pg_roles WHERE rolname = 'rs_runtime') THEN
        GRANT EXECUTE ON FUNCTION memory_rule_vector_themes(uuid, double precision[], jsonb),
            memory_rule_tag_item(uuid, text, jsonb, double precision[]),
            memory_rule_tag_untagged(uuid, jsonb) TO rs_runtime;
    END IF;
END $grant$;
