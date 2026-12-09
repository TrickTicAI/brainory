"""EX-160: a save the service commits after the client's limit is reported as
saved, not as a plain failure, and is never applied twice.

A local fake service on an ephemeral port reproduces the 2026-11-13 case: the
first request commits the save and then answers late (a slow write-time
promotion). The client's limits are shortened for the test; nothing asserts a
duration. Blocked handlers wait on events, never on fixed sleeps.
"""
import json
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from unittest.mock import patch

from capture.transport import Client, ClientError
from host import memory
from host.client import HostClient
import tricktic_memory_mcp


class FakeService:
    """Keyed writes, as the service's idempotency receipts behave."""

    def __init__(self, late=1):
        self.late = late  # How many write requests answer after the client gave up.
        self.committed = {}  # idempotency key -> committed reply
        self.writes = []  # keys, in arrival order
        self.release = threading.Event()
        self.lock = threading.Lock()
        service = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def reply(self, value):
                raw = json.dumps(value).encode()
                try:
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(raw)))
                    self.end_headers()
                    self.wfile.write(raw)
                except OSError:
                    pass  # The client already gave up on this request.

            def do_GET(self):
                if self.path.endswith("/controls/capabilities"):
                    return self.reply({"fence": {"policy_epochs": [1, 1, 1]}})
                if self.path.endswith("/binding"):
                    return self.reply({"scope": {"scope_type": "global_user", "upstream_project_id": "owner"}})
                self.send_error(404)

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                if self.path.endswith("/mcp"):
                    # A recall that is slow: never answers in time, never retried.
                    with service.lock:
                        service.writes.append("recall")
                    service.release.wait(30)
                    return self.reply({"jsonrpc": "2.0", "id": 1, "result": {"content": []}})
                key = self.headers["Idempotency-Key"]
                with service.lock:
                    service.writes.append(key)
                    late = len(service.writes) <= service.late
                    if key not in service.committed:
                        n = len(service.committed) + 1
                        service.committed[key] = {body["tool"]: {
                            "status": "accepted", "outcome": "promoted",
                            "candidate_id": f"memcand_{n}", "memory_item_id": f"mem_{n}"}}
                    result = service.committed[key]
                if late:
                    # Committed; the reply is held past the client's limit.
                    service.release.wait(30)
                self.reply(result)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.release.set()
        self.server.shutdown()
        self.server.server_close()


class SaveTimeout(unittest.TestCase):
    def service(self, late):
        fake = FakeService(late)
        self.addCleanup(fake.close)
        self.config = {"version": 1, "url": fake.url, "token": "memhost_synthetic"}
        # Short limits for the test; the fake decides what is late.
        for name in ("request_timeout", "write_timeout"):
            patcher = patch.object(Client, name, 0.3, create=True)
            patcher.start()
            self.addCleanup(patcher.stop)
        self.cwd = tempfile.mkdtemp()
        return fake

    def remember(self):
        return memory.remember({"content": "Synthetic slow save.", "kind": "note"}, self.cwd, self.config)

    def test_a_save_committed_after_the_limit_returns_its_committed_result(self):
        fake = self.service(late=1)
        reply = self.remember()
        saved = reply["result"]["structuredContent"]["remember"]
        self.assertEqual((saved["memory_item_id"], saved["status"]), ("mem_1", "accepted"))
        # Exactly one save: the second request carried the first one's key.
        self.assertEqual(len(fake.committed), 1)
        self.assertEqual(len(fake.writes), 2)
        self.assertEqual(len(set(fake.writes)), 1)
        # An agent retrying with identical arguments gets the same save back.
        again = self.remember()["result"]["structuredContent"]["remember"]
        self.assertEqual(again["memory_item_id"], "mem_1")
        self.assertEqual(len(fake.committed), 1)

    def test_a_save_that_stays_unconfirmed_says_so_and_how_to_recover(self):
        fake = self.service(late=2)
        with self.assertRaises(ClientError) as caught:
            self.remember()
        self.assertEqual(caught.exception.reason, "write_unconfirmed")
        self.assertTrue(caught.exception.retryable)
        self.assertEqual(len(fake.writes), 2)  # One replay, never a third attempt.
        self.assertEqual(len(fake.committed), 1)
        message = tricktic_memory_mcp.ERROR_MESSAGES["write_unconfirmed"]
        self.assertIn("identical arguments", message)
        self.assertNotIn("lookup", message)

    def test_a_slow_lookup_is_not_replayed(self):
        fake = self.service(late=0)
        client = HostClient("global_user", self.config)
        body = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "recall", "arguments": {"query": "synthetic"}}}
        with patch.object(Client, "recall_timeout", 0.3):
            with self.assertRaises(ClientError) as caught:
                client.request("/mcp", body)
        self.assertEqual(caught.exception.reason, "request_timeout")
        self.assertEqual(fake.writes, ["recall"])

    def test_timeout_hints_name_a_change_for_writes_and_a_lookup_for_reads(self):
        for tool in ("remember", "correct", "forget", "memory.mark_useful"):
            hint = tricktic_memory_mcp.hint(tool, "request_timeout")
            self.assertIn("not confirmed", hint)
            self.assertIn("identical arguments", hint)
            self.assertNotIn("lookup", hint)
        self.assertIn("lookup", tricktic_memory_mcp.hint("recall", "request_timeout"))
        self.assertIn("lookup", tricktic_memory_mcp.hint(None, "request_timeout"))

    def test_forget_and_correct_schemas_admit_pending_save_ids(self):
        native = {"result": {"tools": [
            {"name": name, "inputSchema": {"properties": {"memory_item_id": {"type": "string", "pattern": "^mem_"}}}}
            for name in ("forget", "correct")]}}
        with patch.object(HostClient, "__init__", lambda self, scope, config=None: None), \
                patch.object(HostClient, "request", lambda self, path, body=None, key=None: native):
            tools = tricktic_memory_mcp.host_tools({"method": "tools/list"}, False)["tools"]
        import re
        for tool in tools[:2]:
            pattern = tool["inputSchema"]["properties"]["memory_item_id"]["pattern"]
            self.assertTrue(re.match(pattern, "memcand_0f") and re.match(pattern, "mem_0f"), tool["name"])

    def test_promotion_request_ids_match_what_the_service_returns(self):
        import re
        import uuid
        tools = tricktic_memory_mcp.promotion_ids([
            {"name": name, "inputSchema": {"properties": {"request_id": {"type": "string", "pattern": "^memreviewreq_"}}}}
            for name in ("memory.promotion_status", "memory.execute_promotion")])
        for tool in tools:
            self.assertTrue(re.match(tool["inputSchema"]["properties"]["request_id"]["pattern"], str(uuid.uuid4())))

    def test_writes_get_the_write_limit(self):
        client = HostClient("global_user", {"version": 1, "url": "http://127.0.0.1:1", "token": "memhost_x"})
        self.assertEqual(client.timeout_for("/host/write", {}), Client.write_timeout)
        for tool in ("remember", "correct", "forget"):
            body = {"method": "tools/call", "params": {"name": tool, "arguments": {}}}
            self.assertEqual(client.timeout_for("/mcp", body), Client.write_timeout)
        self.assertEqual(client.timeout_for("/binding", None), Client.request_timeout)

    def test_a_task_start_lookup_waits_for_the_whole_engine_budget(self):
        """EX-170: the hook no longer gives up before the reranker can answer."""
        client = HostClient("global_user", {"version": 1, "url": "http://127.0.0.1:1", "token": "memhost_x"})
        lookup = lambda arguments: {"method": "tools/call", "params": {"name": "recall", "arguments": arguments}}
        self.assertEqual(client.timeout_for("/mcp", lookup({"query": "x", "automatic": True})),
                         Client.automatic_recall_timeout)
        self.assertEqual(client.timeout_for("/mcp", lookup({"query": "x"})), Client.recall_timeout)
        self.assertGreater(Client.automatic_recall_timeout, 20)
        self.assertGreater(Client.recall_timeout, 30)

    def test_a_project_task_start_waits_for_the_chooser_and_both_scopes_fit_the_hook(self):
        """EX-185: the project lookup may run the owner's chooser (3.5 s more on the service)."""
        lookup = {"method": "tools/call", "params": {"name": "recall", "arguments": {"query": "x", "automatic": True}}}
        config = {"version": 1, "url": "http://127.0.0.1:1", "token": "memhost_x"}
        project = HostClient("project:alpha", config).timeout_for("/mcp", lookup)
        own = HostClient("global_user", config).timeout_for("/mcp", lookup)
        self.assertEqual(own, Client.automatic_recall_timeout)
        self.assertGreater(project, 20 + 3.5)
        import tempfile
        from pathlib import Path
        from installer import native, codex
        with tempfile.TemporaryDirectory() as folder:
            home = Path(folder)
            (home / ".claude").mkdir()
            native.claude(home, home / "bundle", "add")
            claude = json.loads((home / ".claude/settings.json").read_text())["hooks"]
            code = codex.desired_hooks(home / "bundle", native.SPECS)
            for event in ("SessionStart", "UserPromptSubmit"):
                self.assertGreater(claude[event][-1]["hooks"][0]["timeout"], project + own)
                self.assertGreater(code[event]["hooks"][0]["timeout"], project + own)


if __name__ == "__main__":
    unittest.main()
