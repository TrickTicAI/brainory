-- D5 derived reference copies, separate from experiential item lifecycle.
CREATE TABLE memory_reference_sources (
    id uuid PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id),
    binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
    repository_id uuid NOT NULL,
    identity jsonb,
    revision bigint NOT NULL DEFAULT 1 CHECK (revision>0),
    incarnation uuid NOT NULL,
    lineage uuid NOT NULL,
    sensitivity text NOT NULL DEFAULT 'internal',
    excluded_paths text[] NOT NULL DEFAULT '{}',
    observed jsonb,
    observed_at timestamptz,
    observed_available boolean NOT NULL DEFAULT false,
    excluded boolean NOT NULL DEFAULT false,
    UNIQUE(binding_id,repository_id)
);
CREATE TABLE memory_reference_snapshots (
    id uuid PRIMARY KEY,
    source_id uuid NOT NULL REFERENCES memory_reference_sources(id),
    source_revision bigint NOT NULL,
    incarnation uuid NOT NULL,
    lineage uuid NOT NULL,
    commits jsonb NOT NULL,
    sections jsonb,
    coverage jsonb,
    indexed_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    published boolean NOT NULL DEFAULT false,
    deletion_watermark bigint NOT NULL
);
CREATE UNIQUE INDEX memory_reference_published ON memory_reference_snapshots(source_id) WHERE published;
CREATE TABLE memory_reference_entries (
    snapshot_id uuid NOT NULL REFERENCES memory_reference_snapshots(id) ON DELETE CASCADE,
    key text NOT NULL,
    kind text NOT NULL CHECK(kind IN ('row','edge')),
    source_path text NOT NULL,
    payload jsonb NOT NULL,
    PRIMARY KEY(snapshot_id,kind,key)
);
CREATE TABLE memory_reference_staging (
    job_id uuid PRIMARY KEY REFERENCES memory_jobs(id) ON DELETE CASCADE,
    snapshot_id uuid NOT NULL REFERENCES memory_reference_snapshots(id) ON DELETE CASCADE,
    next_page bigint NOT NULL DEFAULT 0
);
CREATE INDEX memory_reference_source_entries ON memory_reference_entries(snapshot_id,source_path);
