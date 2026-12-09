-- Content-free trigger evidence survives Read only mode, where query/snapshot
-- retention is forbidden. Existing receipts remain ordinary lookups.
ALTER TABLE memory_retrieval_receipts ADD COLUMN automatic_skip_reason text
 CHECK (automatic_skip_reason IN ('empty_prompt','slash_command',
 'acknowledgement','status_question','conversation','task_unchanged','awaiting_task',
 'missing_session','state_unavailable','boundary_only_policy','unsupported_trigger'));
ALTER TABLE memory_retrieval_receipts
 ADD COLUMN automatic_event_id uuid,
 ADD COLUMN automatic_trigger text CHECK(automatic_trigger IN ('task_prompt','task_boundary','startup','skip'));
CREATE INDEX memory_retrieval_automatic_event
 ON memory_retrieval_receipts(binding_id,actor_id,automatic_event_id)
 WHERE automatic_event_id IS NOT NULL;

-- Attempt identity makes failed task prompts visible in acceptance rates too.
ALTER TABLE memory_recall_observations
 ADD COLUMN automatic_event_id uuid,
 ADD COLUMN automatic_trigger text CHECK(automatic_trigger IN ('task_prompt','task_boundary','startup')),
 ADD COLUMN actor_id uuid,
 ADD COLUMN session_id uuid;
