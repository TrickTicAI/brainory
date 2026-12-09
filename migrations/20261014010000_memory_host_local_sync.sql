-- EX-15: local memory-file sync through a host credential.
-- The owner authorizes one host credential for local sync, as the ADE path's
-- owner-authorized ingress credential. The service checks it on every request
-- and acts with a per-binding local-sync grant next to the host's agent grant,
-- under its own actor, so ordinary agent grants never gain local sync.
ALTER TABLE memory_host_credentials ADD COLUMN local_sync_authorized_at timestamptz;
ALTER TABLE memory_host_grants ADD COLUMN purpose text NOT NULL DEFAULT 'agent'
  CHECK (purpose IN ('agent','local_sync'));
ALTER TABLE memory_host_grants DROP CONSTRAINT memory_host_grants_pkey;
ALTER TABLE memory_host_grants ADD PRIMARY KEY (host_credential_id,binding_id,purpose);
-- A host root applies to the whole binding (project or global memory), as the
-- host's saves and session capture do; an ADE root applies to one workspace.
ALTER TABLE memory_local_roots ADD COLUMN binding_wide boolean NOT NULL DEFAULT false;
