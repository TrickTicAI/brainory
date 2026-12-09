import unittest
from unittest.mock import patch
from types import SimpleNamespace
from memory_session_hook import startup_query

class StartupTests(unittest.TestCase):
    def test_task_priority_and_no_board_dependency(self):
        with patch('memory_session_hook.subprocess.run') as git:
            query, source = startup_query({'board_unit_id':'ex-02','prompt':'finish unrelated work'}, 'tricktic-memory')
            self.assertIn('EX-02', query)
            self.assertEqual(source, 'board_unit')
            git.assert_not_called()
            query, source = startup_query({'first_prompt':'repair database restore verification'}, 'memory')
            self.assertEqual(source, 'first_prompt')
            self.assertIn('restore verification', query)
            git.assert_not_called()
        with patch('memory_session_hook.subprocess.run', return_value=SimpleNamespace(returncode=0,stdout='agent/ex-02')):
            self.assertEqual(startup_query({})[1], 'board_unit')
        with patch('memory_session_hook.subprocess.run', side_effect=OSError):
            self.assertEqual(startup_query({})[1], 'fixed')


class RecallIdentityTests(unittest.TestCase):
    def test_ade_hook_uses_native_capture_id_and_old_server_stays_unlinked(self):
        from memory_session_hook import ade_session
        from unittest.mock import Mock
        import uuid
        native = str(uuid.uuid4())
        entry = {"agent": "claude", "session_id": "provider-id-not-a-uuid", "source_id": str(uuid.uuid4()),
                 "workspace_id": str(uuid.uuid4()), "observation_id": str(uuid.uuid4())}
        for canonical in (native, None):
            client = Mock(config={})
            def request(path, *args):
                if path.startswith('/recall-policy/'):
                    from capture.transport import ClientError
                    raise ClientError(status=404)
                return {"state": "verified", "recall_allowed": True, "session_id": canonical}
            client.request.side_effect = request
            client.rpc.return_value = {"result": {"content": []}}
            with patch("memory_session_hook.Client", return_value=client), patch("memory_session_hook.workspace", return_value=entry):
                self.assertTrue(ade_session({"session_id": entry["session_id"], "prompt": "synthetic task"}, "claude"))
            self.assertEqual(client.rpc.call_args.args[1]["session_id"], canonical)

    def test_composition_conflict_falls_back_to_recall_within_the_policy_budget(self):
        from memory_session_hook import ade_session
        from capture.transport import ClientError
        from unittest.mock import Mock
        import uuid
        entry = {"agent": "claude", "session_id": "provider", "source_id": str(uuid.uuid4()),
                 "workspace_id": str(uuid.uuid4()), "observation_id": str(uuid.uuid4())}
        policy = {"revision": 2, "recall_composition": {"mode": "enabled", "repository": "synthetic",
                                                        "max_bytes": 8000, "max_tokens": 6000}}
        for reason, recalled in (("policy_changed", True), ("content_denied", False)):
            client = Mock(config={})
            client.request.return_value = {"state": "verified", "recall_allowed": True, "session_id": str(uuid.uuid4())}
            client.rpc.return_value = {"result": {"content": []}}
            with patch("memory_session_hook.Client", return_value=client), \
                    patch("memory_session_hook.workspace", return_value=entry), \
                    patch("context.policy.negotiated_policy", return_value=policy), \
                    patch("context.client.ContextClient") as composer:
                composer.return_value.automatic_task.side_effect = ClientError(reason)
                self.assertTrue(ade_session({"session_id": "provider", "prompt": "synthetic task"}, "claude"))
            self.assertEqual(client.rpc.called, recalled)
            if recalled:
                self.assertEqual(client.rpc.call_args.args[1]["budget"],
                                 {"max_chars": 6000 - 128, "max_items": 30, "max_tokens": 6000})

    def test_ade_mcp_resolves_only_matching_provider_identity(self):
        from capture.transport import Client
        from unittest.mock import Mock
        import uuid
        client = Client.__new__(Client)
        client.profile_root = None
        client.config = {"workspaces": {"/synthetic": {"agent": "codex", "session_id": "current-thread", "source_id": "source"}}}
        native = str(uuid.uuid4())
        client.request = Mock(return_value={"session_id": native})
        client._rpc = Mock(return_value={})
        for identity, expected in ((('codex', 'current-thread'), native), (('codex', 'old-thread'), None), (None, None)):
            with patch("host.client.caller_session", return_value=identity):
                client.rpc("recall", {"query": "synthetic"})
            self.assertEqual(client._rpc.call_args.args[1].get("session_id"), expected)
        client.request.assert_called_once_with("/capture/capabilities/source")

    def test_other_provider_does_not_borrow_codex_parent_session(self):
        import os
        from host.client import caller_session
        with patch.dict(os.environ, {"CODEX_THREAD_ID": "parent-thread", "METRIX_MEMORY_CLIENT_AGENT": "agy",
                                     "METRIX_MEMORY_SESSION_ID": ""}):
            self.assertIsNone(caller_session())
            self.assertEqual(caller_session("conversation", "agy"), ("agy", "conversation"))
