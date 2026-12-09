-- EXUSE-40, adapted to tenant-bound immutable versions.
create function memory_extract_identifiers(body text) returns text[]
language sql immutable parallel safe set search_path = pg_catalog, public as $fn$
with unit_ids as (
  select (m)[1] as value from regexp_matches(coalesce(body,''),
    '\m([A-Z][A-Z0-9]+(-[A-Z][A-Z0-9]*)*-[0-9]+[A-Z]?)\M', 'g') m
), paths as (
  select rtrim(regexp_replace((m)[1], '^\./', ''), '.') as value
  from regexp_matches(coalesce(body,''),
    '((\./)?[A-Za-z0-9_@.-]+(/[A-Za-z0-9_@.-]+)+)', 'g') m
), named as (
  select lower((m)[1]) as kind, lower((m)[2]) as value
  from regexp_matches(coalesce(body,''),
    '\m(project|product|repo|repository|host|hostname)\s+[`"'']?([a-z][a-z0-9_-]*)', 'gi') m
), ids as (
  select (case when value like 'ADR-%' then 'adr:' else 'unit:' end) || value as id from unit_ids
  union
  select 'pr:' || coalesce(nullif(ltrim((m)[3], '0'), ''), '0')
  from regexp_matches(coalesce(body,''),
    '(#|\mPR\s+#?|\m(pull request|issue)\s+#?)([0-9]+)\M', 'gi') m
  union
  select 'path:' || value from paths
  where split_part(value,'/',1) in ('apps','crates','packages','docs','scripts','migrations','src','tests','infra','orchestration')
     or (regexp_replace(value, '^.*/', '') like '%.%' and value not like '%.git')
  union
  select (case when kind in ('host','hostname') then 'host:' else 'project:' end) || value from named
  where value not in ('is','the','a','an','names','name','path','root','scope','memory')
  union
  select 'project:' || replace(lower((m)[1]), ' ', '-')
  from regexp_matches(coalesce(body,''), '\m(metrix|example[ -]project|hermes|tricktic)\M', 'gi') m
  union
  select 'host:' || split_part(lower((m)[1]), '.', 1)
  from regexp_matches(coalesce(body,''), '\m(build-server|workstation-wsl|workstation|vps-example|[a-z][a-z0-9-]*\.tail[a-z0-9]+\.ts\.net)\M', 'gi') m
)
select coalesce(array_agg(distinct id order by id), '{}'::text[]) from ids
$fn$;

-- Highest-specificity requested family; common project prose cannot rescue a
-- different ticket. Multiple IDs explicitly requested in that family are a union.
create function memory_identifier_tier(requested text[], actual text[]) returns integer
language sql immutable parallel safe set search_path = pg_catalog, public as $fn$
with family as (
  select kind from unnest(array['unit:','pr:','adr:','path:','host:','project:']) with ordinality f(kind,n)
  where exists(select 1 from unnest(requested) q where starts_with(q,kind))
  order by n limit 1
)
select coalesce((select case
  when exists(select 1 from unnest(requested) q where starts_with(q,kind) and q=any(actual)) then 2
  when exists(select 1 from unnest(actual) a where starts_with(a,kind)) then 0
  else 1 end from family),1)
$fn$;

-- Derived keys follow every immutable version and are cleared on erasure.
ALTER TABLE memory_item_versions ADD COLUMN identifiers text[] NOT NULL DEFAULT '{}';
CREATE FUNCTION memory_version_identifiers() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 NEW.identifiers := memory_extract_identifiers(concat_ws(E'\n', NEW.payload->>'title', NEW.payload->>'summary', NEW.payload->>'content'));
 RETURN NEW;
END $$;
CREATE TRIGGER memory_version_identifiers BEFORE INSERT OR UPDATE OF payload, identifiers
 ON memory_item_versions FOR EACH ROW EXECUTE FUNCTION memory_version_identifiers();
UPDATE memory_item_versions SET identifiers=memory_extract_identifiers(concat_ws(E'\n',payload->>'title',payload->>'summary',payload->>'content'));
CREATE INDEX memory_version_identifiers_gin ON memory_item_versions USING gin(identifiers);
