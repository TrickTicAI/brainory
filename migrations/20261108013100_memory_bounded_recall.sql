-- Content-free attempt identity. No corpus data or provider output is retained.
CREATE TABLE memory_bounded_sessions (
 tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 actor_id uuid NOT NULL,
 session_id uuid NOT NULL,
 sequence bigint NOT NULL CHECK(sequence>=0),
 task_mac text NOT NULL,
 PRIMARY KEY(tenant_id,actor_id,session_id)
);
CREATE TABLE memory_bounded_attempts (
 id uuid PRIMARY KEY,
 tenant_id uuid NOT NULL REFERENCES memory_facade_accounts(id) ON DELETE CASCADE,
 actor_id uuid NOT NULL,
 session_id uuid NOT NULL,
 task_mac text NOT NULL,
 state text NOT NULL DEFAULT 'interrupted',
 model_calls integer NOT NULL DEFAULT 0,
 searches integer NOT NULL DEFAULT 0,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE(tenant_id,actor_id,session_id,task_mac)
);
ALTER TABLE memory_graph_relations DROP CONSTRAINT memory_graph_relations_relation_kind_check;
ALTER TABLE memory_graph_relations ADD CONSTRAINT memory_graph_relations_relation_kind_check
 CHECK(relation_kind IN ('depends_on','rejected_for','supersedes','blocks','caused_by','relates_to','decision_reason','resolution'));
