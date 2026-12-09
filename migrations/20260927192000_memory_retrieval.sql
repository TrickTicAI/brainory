-- Retrieval-owned derived state. No provider/authority is enabled by migration.
CREATE TABLE memory_retrieval_config (
 binding_id uuid PRIMARY KEY REFERENCES memory_facade_bindings(id),
 model_space jsonb,
 provider_allowed boolean NOT NULL DEFAULT false,
 cloud_allowed boolean NOT NULL DEFAULT false,
 revision bigint NOT NULL DEFAULT 1
);
CREATE TABLE memory_retrieval_vectors (
 tenant_id uuid NOT NULL,
 item_id text NOT NULL,
 item_revision bigint NOT NULL,
 model_space jsonb NOT NULL,
 embedding double precision[] NOT NULL CHECK(cardinality(embedding) BETWEEN 1 AND 4096 AND cardinality(embedding)=(model_space->>'dimensions')::integer),
 PRIMARY KEY(tenant_id,item_id,model_space),
 FOREIGN KEY(tenant_id,item_id) REFERENCES memory_item_versions(tenant_id,id)
);
CREATE TABLE memory_retrieval_cache (
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 cache_key text NOT NULL,
 -- Only authorized IDs/revisions/scores; never query/body/source text.
 selection jsonb NOT NULL,
 expires_at timestamptz NOT NULL,
 PRIMARY KEY(binding_id,cache_key)
);
CREATE TABLE memory_retrieval_receipts (
 id uuid PRIMARY KEY,
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 actor_id uuid NOT NULL,
 purpose text NOT NULL CHECK(purpose IN ('recall','recall_test','setup','internal')),
 source_revision bigint NOT NULL,
 selection jsonb,
 invalidated boolean NOT NULL DEFAULT false,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE FUNCTION memory_retrieval_invalidate() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 DELETE FROM memory_retrieval_cache WHERE binding_id=NEW.binding_id;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_retrieval_state_changed AFTER UPDATE ON memory_item_store_state
 FOR EACH ROW EXECUTE FUNCTION memory_retrieval_invalidate();
CREATE TRIGGER memory_retrieval_config_changed AFTER UPDATE ON memory_retrieval_config
 FOR EACH ROW EXECUTE FUNCTION memory_retrieval_invalidate();
CREATE FUNCTION memory_retrieval_erasure() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 DELETE FROM memory_retrieval_cache WHERE binding_id=NEW.binding_id;
 UPDATE memory_retrieval_receipts r SET selection=coalesce((
   SELECT jsonb_agg(s) FROM jsonb_array_elements(r.selection) s
   WHERE NOT EXISTS(SELECT 1 FROM memory_item_versions v WHERE v.tenant_id=NEW.tenant_id AND v.lineage_id=NEW.lineage_id AND v.id=s->>'id')
   AND NOT EXISTS(SELECT 1 FROM memory_write_candidates c WHERE c.binding_id=NEW.binding_id AND c.id=s->>'id' AND (NEW.lineage_id=ANY(c.lineages) OR NEW.source_incarnation=ANY(c.source_incarnations)))
 ),'[]'::jsonb),invalidated=true
 WHERE r.binding_id=NEW.binding_id AND EXISTS(
   SELECT 1 FROM jsonb_array_elements(r.selection) s WHERE
   EXISTS(SELECT 1 FROM memory_item_versions v WHERE v.tenant_id=NEW.tenant_id AND v.lineage_id=NEW.lineage_id AND v.id=s->>'id')
   OR EXISTS(SELECT 1 FROM memory_write_candidates c WHERE c.binding_id=NEW.binding_id AND c.id=s->>'id' AND (NEW.lineage_id=ANY(c.lineages) OR NEW.source_incarnation=ANY(c.source_incarnations)))
 );
 DELETE FROM memory_retrieval_vectors e USING memory_item_versions v
 WHERE e.tenant_id=v.tenant_id AND e.item_id=v.id
 AND v.tenant_id=NEW.tenant_id AND v.lineage_id=NEW.lineage_id;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_retrieval_erased AFTER INSERT ON memory_item_erasure_fences
 FOR EACH ROW EXECUTE FUNCTION memory_retrieval_erasure();
CREATE FUNCTION memory_retrieval_cosine(a double precision[], b double precision[])
RETURNS double precision LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
 SELECT CASE WHEN cardinality(a)=cardinality(b) AND cardinality(a)>0 AND bool_and(x BETWEEN -1e150 AND 1e150 AND y BETWEEN -1e150 AND 1e150)
 THEN sum(x*y)/nullif(sqrt(sum(x*x))*sqrt(sum(y*y)),0) END
 FROM unnest(a,b) AS t(x,y)
$$;
CREATE INDEX memory_retrieval_lexical ON memory_item_versions USING gin
 (to_tsvector('simple',coalesce(payload->>'title','') || ' ' || coalesce(payload->>'summary','') || ' ' || coalesce(payload->>'content','')))
 WHERE payload IS NOT NULL;
-- A rebuilt/replaced vector is a new retrieval snapshot even when its item
-- version and requested model name are unchanged.
CREATE FUNCTION memory_retrieval_vector_changed() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE row_tenant uuid; row_item text;
BEGIN
 IF TG_OP='DELETE' THEN row_tenant=OLD.tenant_id; row_item=OLD.item_id;
 ELSE row_tenant=NEW.tenant_id; row_item=NEW.item_id; END IF;
 UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1
 WHERE binding_id IN (SELECT binding_id FROM memory_item_versions WHERE tenant_id=row_tenant AND id=row_item);
 RETURN NULL;
END $$;
CREATE TRIGGER memory_retrieval_vector_changed AFTER INSERT OR UPDATE OR DELETE ON memory_retrieval_vectors
 FOR EACH ROW EXECUTE FUNCTION memory_retrieval_vector_changed();
CREATE FUNCTION memory_retrieval_config_revision() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN NEW.revision=greatest(NEW.revision,OLD.revision+1); RETURN NEW; END $$;
CREATE TRIGGER memory_retrieval_config_revision BEFORE UPDATE ON memory_retrieval_config
 FOR EACH ROW EXECUTE FUNCTION memory_retrieval_config_revision();
CREATE FUNCTION memory_retrieval_vector_source() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS(SELECT 1 FROM memory_item_versions v
   WHERE v.tenant_id=NEW.tenant_id AND v.id=NEW.item_id AND v.revision=NEW.item_revision
   AND v.payload IS NOT NULL AND v.status<>'deleted'
   AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id))
 THEN RAISE EXCEPTION 'memory vector source unavailable' USING ERRCODE='23514'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER memory_retrieval_vector_source BEFORE INSERT OR UPDATE ON memory_retrieval_vectors
 FOR EACH ROW EXECUTE FUNCTION memory_retrieval_vector_source();
