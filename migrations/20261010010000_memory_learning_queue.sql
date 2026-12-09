-- EX-08: learning work the worker runs once models are configured. A finished
-- captured session waits for extraction, and an agent proposal that skipped the
-- write-time gate waits for the judge, whichever client wrote it. The worker
-- submits each row as an ordinary job under the Scope and Fence that admitted
-- the write; a changed grant or policy abandons it. Rows hold identifiers only,
-- never memory content.
CREATE TABLE memory_learning_queue (
 id uuid PRIMARY KEY,
 binding_id uuid NOT NULL REFERENCES memory_facade_bindings(id),
 kind text NOT NULL CHECK (kind IN ('memory.consolidate','memory.agent_write_judge')),
 subject text NOT NULL,
 reference jsonb NOT NULL,
 payload jsonb NOT NULL DEFAULT 'null',
 state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','submitted','abandoned')),
 job_id uuid,
 available_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 expires_at timestamptz NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE (binding_id, kind, subject)
);
CREATE INDEX memory_learning_queue_pending ON memory_learning_queue(available_at)
 WHERE state='pending';

-- A session whose memories apply to the whole binding (project or global), as
-- Metrix capture did, rather than to one workspace. Set at registration by a
-- client that captures without workspace identity (the Metrix front door).
ALTER TABLE memory_capture_sources ADD COLUMN binding_wide boolean NOT NULL DEFAULT false;
