-- Only opaque IDs survive a backfill. Undo appends retained successors.
CREATE TABLE memory_owner_correction_runs (
    id uuid PRIMARY KEY,
    changes jsonb NOT NULL CHECK (jsonb_typeof(changes)='array'),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    reverted_at timestamptz
);
CREATE INDEX memory_current_owner_corrections ON memory_item_versions(binding_id,tenant_id)
    WHERE is_latest AND status='active' AND payload#>>'{metadata,source}'='owner_correction';

-- Project corrections use the same account vocabulary and the same model
-- space as global rules. Only the theme names cross bindings. Never tag a
-- global copy of project text or replace owner-reviewed tags.
CREATE FUNCTION memory_project_correction_saved() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE r record; chosen text[];
BEGIN
    SELECT v.binding_id,v.lineage_id,v.revision,g.id AS vocabulary INTO r
    FROM memory_item_versions v
    JOIN memory_facade_bindings b ON b.id=v.binding_id AND b.scope_type='project'
    JOIN memory_facade_bindings g ON g.account_id=b.account_id AND g.scope_type='global_user' AND g.revoked_at IS NULL
    WHERE v.tenant_id=NEW.tenant_id AND v.id=NEW.item_id AND v.is_latest AND v.status='active'
      AND v.recorded_until IS NULL AND v.payload#>>'{metadata,source}'='owner_correction'
      AND v.payload#>>'{applicability,kind}'='project';
    IF NOT FOUND THEN RETURN NULL; END IF;
    IF EXISTS (SELECT 1 FROM memory_rule_tags t WHERE t.binding_id=r.binding_id AND t.lineage_id=r.lineage_id
               AND t.retired_at IS NULL AND (t.source<>'save' OR t.item_revision>=r.revision)) THEN
        RETURN NULL;
    END IF;
    chosen := memory_rule_vector_themes(r.vocabulary,NEW.embedding,NEW.model_space);
    IF cardinality(chosen)>0 THEN
        INSERT INTO memory_rule_tags(tenant_id,binding_id,lineage_id,item_revision,themes,source)
        VALUES (NEW.tenant_id,r.binding_id,r.lineage_id,r.revision,chosen,'save');
    END IF;
    RETURN NULL;
END $$;
CREATE TRIGGER memory_project_correction_saved AFTER INSERT OR UPDATE OF embedding ON memory_retrieval_vectors
    FOR EACH ROW EXECUTE FUNCTION memory_project_correction_saved();
