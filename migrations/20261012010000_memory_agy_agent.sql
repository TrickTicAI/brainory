-- EX-12: AGY (Antigravity CLI) sessions are captured through the host route
-- like Claude Code, Codex and Muse. Only the agent list widens; every other
-- part of the transcript/business source identity is unchanged.
ALTER TABLE memory_capture_sources DROP CONSTRAINT memory_capture_source_identity;
ALTER TABLE memory_capture_sources ADD CONSTRAINT memory_capture_source_identity CHECK (
 (source_kind='transcript' AND session_id IS NOT NULL AND host_id IS NOT NULL
  AND workspace_id IS NOT NULL AND repository_id IS NOT NULL
  AND business_applicability IS NULL AND agent IN ('claude','codex','muse','agy')) OR
 (source_kind='business' AND session_id IS NULL AND workspace_id IS NULL
  AND repository_id IS NULL AND business_applicability IS NOT NULL
  AND agent='specialist'));
