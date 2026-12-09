"""Synthetic transcripts, mocked hooks and temporary files only."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch
from capture.codex import _parse_codex_rollout
from capture.transport import ClientError


class CausalABTests(unittest.TestCase):
    def test_codex_cumulative_snapshots_are_counted_once_across_checkpoints(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "rollout.jsonl"
            def append(total, command="rg synthetic"):
                with path.open("a") as stream:
                    for row in [
                        {"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":total},"last_token_usage":{"total_tokens":20}}}},
                        {"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":json.dumps({"cmd":command})}},
                    ]:
                        stream.write(json.dumps(row)+"\n")
            append(100)
            first = _parse_codex_rollout(str(path))
            self.assertEqual(first[6]["usage_total"], 100)
            self.assertEqual(first[7]["explore_calls"], 1)
            append(150, "cat synthetic")
            second = _parse_codex_rollout(str(path), first[-2])
            self.assertEqual(second[6]["usage_total"], 150)
            self.assertEqual(second[7]["explore_calls"], 2)
            self.assertEqual(second[7]["read_calls"], 1)
            append(150, "cargo test")
            third = _parse_codex_rollout(str(path), second[-2])
            self.assertEqual(third[6]["usage_total"], 150)
            self.assertEqual(third[7]["explore_calls"], 2)

    def test_project_holdout_stops_global_recall_and_named_task_pack(self):
        from host.hook import session
        gate = Mock()
        gate.request.return_value = {"holdout":True}
        for event in ("SessionStart", "UserPromptSubmit"):
            with patch("host.hook.detect_project", return_value="synthetic"), patch("host.client.HostClient", return_value=gate), \
                 patch("host.hook.capture.note_session"), patch("host.hook.memory.recall") as recall, \
                 patch("host.hook.memory.context_pack") as pack:
                text=session({"session_id":"synthetic-session","hook_event_name":event,"prompt":"Work on EX-24"}, "claude")
                self.assertIsNone(text)
                recall.assert_not_called()
                pack.assert_not_called()
        gate.request.assert_called_with("/quality/causal-ab/session", {})

    def test_assignment_outage_is_closed_but_old_server_is_compatible(self):
        from host.hook import session
        gate=Mock()
        for error,allowed in [(ClientError("unavailable",True,503),False),(ClientError("unsupported",False,404),True)]:
            gate.request.side_effect=error
            with patch("host.hook.detect_project", return_value="synthetic"), patch("host.client.HostClient",return_value=gate), \
                 patch("host.hook.memory.recall",return_value={}) as recall:
                session({"session_id":"synthetic-session","prompt":"A synthetic prompt with no named task"},"claude")
                self.assertEqual(recall.called,allowed)

    def test_managed_holdout_assigns_before_capture_and_does_not_recall(self):
        from memory_session_hook import ade_session
        client=Mock(config={})
        client.request.side_effect=[{"state":"verified","recall_allowed":True,"session_id":"synthetic-native"},{"holdout":True}]
        entry={"agent":"claude","session_id":"provider","source_id":"synthetic-source"}
        def captured(*args):
            self.assertEqual(client.request.call_count,2)
        with patch("memory_session_hook.Client",return_value=client), patch("memory_session_hook.workspace",return_value=entry), \
             patch("memory_session_hook.process",side_effect=captured) as capture:
            self.assertTrue(ade_session({"session_id":"provider","transcript_path":"synthetic","prompt":"private"},"claude"))
            capture.assert_called_once()
            client.rpc.assert_not_called()

    def test_rewritten_host_transcript_is_not_complete_effort(self):
        from host.capture import _span
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "rollout.jsonl"
            def transcript(total):
                return json.dumps({"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":total}}}})+"\n"
            path.write_text(transcript(100))
            state = Mock()
            records = {}
            state.get.side_effect = lambda source: records.get(source, {})
            state.save.side_effect = lambda source, record: records.update({source: record})
            args = (state, "synthetic-source", "project:synthetic", "codex", "session", directory, path)
            self.assertEqual(_span(*args, path.stat(), "checkpoint"), "captured")
            self.assertTrue(state.enqueue.call_args.args[1]["effort"]["complete"])
            path.write_text(transcript(10000))  # same inode, changed prefix
            self.assertEqual(_span(*args, path.stat(), "final"), "captured")
            self.assertFalse(state.enqueue.call_args.args[1]["effort"]["complete"])
