"""EX-95: hashed task identity and outcome reports. Mocks, temporary files and a
loopback fixture server only; no live service is contacted."""
import hashlib
import http.server
import io
import json
import os
import tempfile
import threading
import unittest
import uuid
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import Mock, patch

import automatic_context
from automatic_context import task_fields, task_identity, task_key
from capture.transport import ClientError

TASK_ENV = ("TRICKTIC_MEMORY_BOARD_UNIT", "TRICKTIC_MEMORY_TASK_ID")


def clean_env(**values):
    env = {k: v for k, v in os.environ.items() if k not in TASK_ENV and k != "REMOTE_SESSION_MEMORY_CONFIG"}
    env.update(values)
    return patch.dict(os.environ, env, clear=True)


class TaskIdentityTests(unittest.TestCase):
    def test_key_is_a_namespaced_sha256_in_uuid_form(self):
        key = task_key("board_unit", "EX-95")
        parsed = uuid.UUID(key)
        self.assertEqual(str(parsed), key)
        self.assertEqual(parsed.version, 8)
        digest = hashlib.sha256("tricktic-memory/causal-ab/task/v1\0board_unit\0EX-95".encode()).hexdigest()
        # All but the version and variant bits come from the digest.
        self.assertEqual(key.replace("-", "")[:12], digest[:12])
        self.assertEqual(key, task_key("board_unit", "EX-95"))
        self.assertNotEqual(key, task_key("task", "EX-95"))
        self.assertNotEqual(key, task_key("board_unit", "EX-96"))
        self.assertNotIn("MEM", key.upper().replace("-", " "))

    def test_identity_prefers_payload_then_environment_then_branch(self):
        with clean_env(), patch.object(automatic_context, "git", return_value="agent/ex-95"):
            self.assertEqual(task_identity({"board_unit_id": "ex-7"}), ("board_unit", "EX-7"))
            self.assertEqual(task_identity({"task_id": "task_abcdef12"}), ("task", "task_abcdef12"))
            # An agent/<unit> branch and an explicit unit give the same key.
            self.assertEqual(task_identity({}), ("board_unit", "EX-95"))
        with clean_env(TRICKTIC_MEMORY_BOARD_UNIT="EX-12"), patch.object(automatic_context, "git", return_value="feature/x"):
            self.assertEqual(task_identity({}), ("board_unit", "EX-12"))
        with clean_env(), patch.object(automatic_context, "git", return_value="feature/x"):
            self.assertEqual(task_identity({}), ("branch", "feature/x"))
        for branch in ("main", "master", "", "HEAD"):
            with clean_env(), patch.object(automatic_context, "git", return_value=branch):
                self.assertIsNone(task_identity({}))
                self.assertEqual(task_fields({}), {"task_kind": "unknown"})

    def test_host_capture_sends_only_the_hashed_task_key(self):
        from host.capture import _span
        with tempfile.TemporaryDirectory() as directory, clean_env(TRICKTIC_MEMORY_BOARD_UNIT="EX-95"):
            path = Path(directory) / "rollout.jsonl"
            path.write_text(json.dumps({"type": "event_msg", "payload": {"type": "token_count",
                            "info": {"total_token_usage": {"total_tokens": 100}}}}) + "\n")
            state = Mock()
            records = {}
            state.get.side_effect = lambda source: records.get(source, {})
            state.save.side_effect = lambda source, record: records.update({source: record})
            args = (state, "synthetic-source", "project:synthetic", "codex", "session", directory, path)
            self.assertEqual(_span(*args, path.stat(), "final"), "captured")
            effort = state.enqueue.call_args.args[1]["effort"]
            self.assertEqual(effort["task_key"], task_key("board_unit", "EX-95"))
            self.assertEqual(effort["task_kind"], "board_unit")
            self.assertNotIn("EX-95", json.dumps(state.enqueue.call_args.args[1]))
            # Parser progress keeps numeric counters only.
            self.assertNotIn("task_key", str(records))

    def test_managed_capture_task_fields_never_block_capture(self):
        from capture.collector import _task_fields
        with clean_env(), patch.object(automatic_context, "git", side_effect=OSError):
            self.assertEqual(_task_fields({"cwd": "."}), {"task_kind": "unknown"})
        with clean_env(TRICKTIC_MEMORY_TASK_ID="task_private01"):
            fields = _task_fields({"cwd": "."})
            self.assertEqual(fields["task_key"], task_key("task", "task_private01"))
            self.assertNotIn("private", json.dumps(fields))


class Server(http.server.BaseHTTPRequestHandler):
    status = 200
    reply = {}
    seen = []

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        type(self).seen.append((self.path, body))
        data = json.dumps(type(self).reply).encode()
        self.send_response(type(self).status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        pass


class OutcomeCommandTests(unittest.TestCase):
    def run_cli(self, argv, client):
        from host import cli
        out, err = io.StringIO(), io.StringIO()
        with clean_env(), patch("host.client.explicit_host_config", return_value={}), \
             patch("host.cli.detect_project", return_value="synthetic"), \
             patch("host.cli.HostClient", return_value=client) as host, \
             redirect_stdout(out), redirect_stderr(err):
            code = cli.main(argv)
        return code, out.getvalue(), err.getvalue(), host

    def test_outcome_hashes_the_task_and_sends_no_raw_identity(self):
        client = Mock()
        client.request.return_value = {"contract_version": "memory.causal-ab-outcomes/v1", "accepted": True, "replayed": False}
        code, out, _, host = self.run_cli(["outcome", "completion", "pass", "--board-unit", "ex-95", "--source", "ci",
                                           "--observed-at", "2026-10-24T12:00:00+02:00", "--json"], client)
        self.assertEqual(code, 0)
        host.assert_called_once_with("project:synthetic")
        path, body = client.request.call_args.args
        self.assertEqual(path, "/quality/causal-ab/outcomes")
        self.assertEqual(body["task_key"], task_key("board_unit", "EX-95"))
        self.assertEqual((body["task_kind"], body["kind"], body["value"], body["source"]),
                         ("board_unit", "completion", "pass", "ci"))
        self.assertEqual(body["observed_at"], "2026-10-24T10:00:00Z")
        self.assertTrue(body["idempotency_key"].startswith("outcome-"))
        self.assertNotIn("EX-95", json.dumps(body).upper().replace(body["task_key"].upper(), ""))
        self.assertEqual(json.loads(out)["accepted"], True)

    def test_outcome_defaults_to_the_current_branch_and_requires_a_task(self):
        client = Mock()
        client.request.return_value = {"accepted": True}
        with patch.object(automatic_context, "git", return_value="agent/ex-95"):
            code, out, _, _ = self.run_cli(["outcome", "correctness", "fail"], client)
        self.assertEqual(code, 0)
        body = client.request.call_args.args[1]
        self.assertEqual(body["task_key"], task_key("board_unit", "EX-95"))
        self.assertEqual(body["source"], "client")
        self.assertIn("Recorded correctness fail", out)
        client.request.reset_mock()
        with patch.object(automatic_context, "git", return_value="main"):
            code, _, err, _ = self.run_cli(["outcome", "completion", "pass"], client)
        self.assertEqual(code, 1)
        self.assertIn("task_unidentified", err)
        client.request.assert_not_called()
        code, _, err, _ = self.run_cli(["outcome", "completion", "pass", "--task", "t", "--observed-at", "yesterday"], client)
        self.assertEqual(code, 1)
        self.assertIn("invalid_time", err)

    def test_old_server_and_disabled_experiment_are_tolerated_but_outages_fail(self):
        client = Mock()
        for error in (ClientError("policy_denied", False, 404), ClientError("unsupported", True, 501)):
            client.request.side_effect = error
            code, out, _, _ = self.run_cli(["outcome", "completion", "pass", "--task", "task_abcdef12"], client)
            self.assertEqual(code, 0)
            self.assertIn("does not record task outcomes yet", out)
        client.request.side_effect = None
        client.request.return_value = {"accepted": False, "reason": "experiment_disabled"}
        code, out, _, _ = self.run_cli(["outcome", "completion", "pass", "--task", "task_abcdef12"], client)
        self.assertEqual(code, 0)
        self.assertIn("experiment is off", out)
        client.request.side_effect = ClientError("unavailable", True, 503)
        code, _, err, _ = self.run_cli(["outcome", "completion", "pass", "--task", "task_abcdef12"], client)
        self.assertEqual(code, 1)
        self.assertIn("unavailable", err)

    def test_wire_request_to_an_old_loopback_server(self):
        from host import cli
        from host.client import HostClient
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Server)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            Server.seen = []
            config = {"url": f"http://127.0.0.1:{server.server_address[1]}", "token": "synthetic-token"}
            args = cli.parser().parse_args(["outcome", "rework", "fail", "--branch", "feature/private-name"])
            for status, reply, expected in ((404, {"code": "not_found"}, False), (200, {"accepted": True}, True)):
                Server.status, Server.reply = status, reply
                with clean_env(), redirect_stdout(io.StringIO()) as out:
                    self.assertEqual(cli.report_outcome(args, HostClient("project:synthetic", config), "."), 0)
                self.assertEqual("Recorded" in out.getvalue(), expected)
            path, body = Server.seen[-1]
            self.assertEqual(path, "/api/memory/v1/quality/causal-ab/outcomes")
            self.assertEqual(body["task_key"], task_key("branch", "feature/private-name"))
            self.assertNotIn("private-name", json.dumps(Server.seen))
        finally:
            server.shutdown()
            server.server_close()
            thread.join()

    def test_ade_profile_reports_through_its_scoped_client(self):
        from host import cli
        client = Mock()
        client.request.return_value = {"accepted": True}
        with clean_env(), patch("host.client.explicit_host_config", return_value=None), \
             patch("host.client.available", return_value=False), \
             patch("capture.transport.Client", return_value=client), redirect_stdout(io.StringIO()):
            self.assertEqual(cli.main(["outcome", "completion", "pass", "--task", "task_abcdef12",
                                       "--session-id", str(uuid.UUID(int=7))]), 0)
        body = client.request.call_args.args[1]
        self.assertEqual(body["session_id"], str(uuid.UUID(int=7)))
        self.assertEqual(body["task_key"], task_key("task", "task_abcdef12"))


if __name__ == "__main__":
    unittest.main()
