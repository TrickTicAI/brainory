"""Host mode: temporary homes, synthetic repositories and fake HTTP only."""
import hashlib
import json
import os
from pathlib import Path
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch
import uuid
from http.server import BaseHTTPRequestHandler

import host_install
from capture.transport import ClientError
from host import capture, client, memory
from installer import agents, muse, native


class Service(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, status, body):
        raw = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        s = self.server
        scope = self.headers.get("X-Memory-Scope")
        s.requests.append((self.path, None, dict(self.headers)))
        if scope not in s.bindings:
            return self.reply(403, {"code": "capability_denied"})
        if self.path.endswith("/controls/capabilities"):
            return self.reply(200, {"fence": {"policy_epochs": [1, 1, 1]}})
        kind, _, project = scope.partition(":")
        self.reply(200, {"scope": {"scope_type": kind, "upstream_project_id": project or "owner-1"}})

    def do_POST(self):
        s = self.server
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        scope = self.headers.get("X-Memory-Scope")
        if self.path.endswith("/recall-events"):
            if getattr(s, "parallel_event", None) and self.headers.get("X-Memory-Parallel-Asked") == "1":
                return self.reply(200, dict(s.parallel_event, contract="memory.recall-event/v1", parallel_asked=True))
            return self.reply(404, {"code": "not_found"})
        s.requests.append((self.path, body, dict(self.headers)))
        if scope not in s.bindings:
            return self.reply(403, {"code": "capability_denied"})
        if self.path.endswith("/quality/causal-ab/session"):
            return self.reply(200, {"contract_version":"memory.causal-ab/v1","holdout":False})
        if self.path.endswith("/host/write"):
            if s.writes_unsupported:
                return self.reply(501, {"code": "write_unsupported"})
            target = body["arguments"].get("memory_item_id")
            if target in s.write_replies:
                return self.reply(200, {body["tool"]: s.write_replies[target]})
            if target not in (None, f"mem_{scope}"):
                return self.reply(404, {"code": "not_found"})
            return self.reply(200, {body["tool"]: {"scope": scope}})
        if self.path.endswith("/context-pack"):
            return self.reply(200, {"schema_version": "task-context-pack/v1", "pack_id": "ctxpack_fixture", "sections": {}})
        if self.path.endswith("/host/handoff"):
            if scope == "global_user":
                return self.reply(501, {"code": "capture_unsupported"})
            return self.reply(200, {"id": str(uuid.uuid4()), "phase": body["phase"], "replayed": False})
        name = body["params"]["name"]
        if name == "recall":
            recall_id = str(uuid.uuid4())
            items = [{"id": f"mem_{scope}", "title": f"Fact in {scope}"}]
            data = {"recall_id": recall_id, "items": items, "memory_item_ids": [i["id"] for i in items]}
            payload = {"event_id": recall_id, "recall": data}
            s.receipts[recall_id] = (scope, data["memory_item_ids"])
            return self.reply(200, {"jsonrpc": "2.0", "id": 1, "result": {"content": [{"type": "text", "text": json.dumps(payload)}], "structuredContent": payload}})
        if name == "memory.mark_useful":
            args = body["params"]["arguments"]
            shown = s.receipts.get(args.get("recall_id"))
            if not shown or shown[0] != scope or args.get("memory_item_id") not in shown[1]:
                return self.reply(200, {"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "data": {"code": "memory_not_shown"}}})
            signal = "positive" if args["verdict"] in {"useful", "positive", "helpful"} else "negative"
            s.feedback.append((scope, args))
            return self.reply(200, {"jsonrpc": "2.0", "id": 1, "result": {"structuredContent": {"mark_useful": {
                "scope": scope, "source": "explicit.v1", "helpful_signal": signal, "recall_id": args["recall_id"]}}}})
        if body["params"]["arguments"].get("memory_item_id") not in (None, f"mem_{scope}"):
            return self.reply(200, {"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "data": {"code": "not_found"}}})
        self.reply(200, {"jsonrpc": "2.0", "id": 1, "result": {"structuredContent": {name: {"scope": scope}}}})


class Fixture(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home = Path(self.tmp.name).resolve()
        patcher = patch.dict(os.environ, {"HOME": str(self.home), "TRICKTIC_MEMORY_HOST_CONFIG": str(self.home / "host.json"),
                                          "TRICKTIC_MEMORY_HOST_STATE": str(self.home / "state")})
        patcher.start()
        self.addCleanup(patcher.stop)
        # Never let an inherited explicit profile override this fake service.
        os.environ.pop("REMOTE_SESSION_MEMORY_CONFIG", None)
        self.server = socketserver.ThreadingTCPServer(("127.0.0.1", 0), Service)
        self.server.requests = []
        self.server.bindings = {"global_user", "project:my-repo"}
        self.server.writes_unsupported = False
        self.server.write_replies = {}
        self.server.receipts = {}
        self.server.feedback = []
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        config = self.home / "host.json"
        config.write_text(json.dumps({"version": 1, "url": f"http://127.0.0.1:{self.server.server_address[1]}",
                                      "token": "memhost_fixture", "credential_id": str(uuid.uuid4()),
                                      "expires_at": int(time.time()) + 3600}))
        config.chmod(0o600)
        self.repo = self.home / "work/my-repo-task"
        self.repo.mkdir(parents=True)
        self.git(self.repo, "init", "-q")
        self.git(self.repo, "remote", "add", "origin", "git@github.com:Owner/My-Repo.git")
        self.plain = self.home / "plain"
        self.plain.mkdir()

    def git(self, cwd, *args):
        subprocess.run(["git", *args], cwd=cwd, check=True, env={**os.environ, "HOME": str(self.home)})

    def transcript(self, name, *prompts):
        path = self.home / ".claude/projects/x" / f"{name}.jsonl"
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("a") as f:
            for prompt in prompts:
                f.write(json.dumps({"type": "user", "message": {"content": prompt}}) + "\n")
        return path


class ScopeTests(Fixture):
    def test_project_is_the_canonical_origin_name_across_checkouts(self):
        self.assertEqual(client.detect_project(self.repo), "my-repo")
        self.assertIsNone(client.detect_project(self.plain))
        self.assertEqual(client.canonical("https://host/a/B.git/"), "b")
        self.assertIsNone(client.canonical("../.."))
        self.assertEqual(client.scope_name({"type": "global_user", "id": "anything"}), "global_user")
        with self.assertRaises(ClientError):
            client.scope_name({"type": "business_context", "id": "x"})

    def test_requests_name_their_scope_and_never_an_ade_binding(self):
        client.HostClient("project:my-repo").binding()
        headers = self.server.requests[-1][2]
        self.assertEqual(headers["X-Memory-Scope"], "project:my-repo")
        self.assertNotIn("X-Memory-Binding", headers)
        self.assertEqual(headers["Authorization"], "Bearer memhost_fixture")

    def test_unsafe_or_expired_configuration_is_refused(self):
        path = self.home / "host.json"
        config = json.loads(path.read_text())
        for change in ({"url": "http://example.invalid"}, {"expires_at": 1}, {"token": "rsm_x"}):
            path.write_text(json.dumps({**config, **change}))
            self.assertFalse(client.available())
        path.write_text(json.dumps(config))
        path.chmod(0o644)
        self.assertFalse(client.available())


class ExplicitConfigTests(Fixture):
    def test_explicit_ade_profile_does_not_fall_back_to_installed_host_for_writes(self):
        from unittest.mock import Mock
        import tricktic_memory_mcp as mcp
        ade = Mock()
        ade.rpc.return_value = {"result": {"structuredContent": {"remember": {}}}}
        with patch.dict(os.environ, {"REMOTE_SESSION_MEMORY_CONFIG": str(self.home / "ade.json")}):
            with patch.object(mcp, "host_call") as host:
                mcp.call_tool("remember", {"content": "invented"}, ade, self.repo, False)
                ade.rpc.assert_called_once()
                host.assert_not_called()

    def test_throwaway_overrides_installed_host_and_ade_workspace(self):
        from host import cli
        import tricktic_memory_mcp as mcp
        config = json.loads((self.home / "host.json").read_text())
        config["token"] = "memhost_throwaway"
        path = self.home / "throwaway.json"
        path.write_text(json.dumps(config))
        path.chmod(0o600)
        with patch.dict(os.environ, {"REMOTE_SESSION_MEMORY_CONFIG": str(path)}):
            client.HostClient("global_user").binding()
            self.assertEqual(self.server.requests[-1][2]["Authorization"], "Bearer memhost_throwaway")
            with patch.object(mcp, "Client") as ade:
                self.assertIsNone(mcp.ade_client(self.repo))
                ade.assert_not_called()
            with patch.object(cli, "run", return_value=0) as host, patch.object(cli, "ade_run") as ade:
                self.assertEqual(cli.main(["recall", "fixture", "--global"]), 0)
                host.assert_called_once()
                ade.assert_not_called()

    def test_invalid_explicit_config_never_falls_back(self):
        from host import cli
        import tricktic_memory_mcp as mcp
        path = self.home / "invalid.json"
        for raw in ("{", "[]", '{"version":1}', '{"version":1,"token":"memhost_expired"}'):
            path.write_text(raw)
            path.chmod(0o600)
            with patch.dict(os.environ, {"REMOTE_SESSION_MEMORY_CONFIG": str(path)}):
                with patch.object(cli, "ade_run") as ade:
                    self.assertEqual(cli.main(["recall", "fixture", "--global"]), 1)
                    ade.assert_not_called()
                with patch.object(mcp, "Client") as ade:
                    try:
                        selected = mcp.ade_client(self.repo)
                        self.assertIsNone(selected)
                        with self.assertRaises(ClientError):
                            client.HostClient("global_user")
                    except ClientError:
                        pass
                    ade.assert_not_called()
        self.assertEqual(self.server.requests, [])


class MemoryTests(Fixture):
    def test_recall_session_environment_and_explicit_identity(self):
        # The caller's own agent variables must not make the identity ambiguous.
        with patch.dict(os.environ, {"CODEX_THREAD_ID": "thread-one", "CLAUDE_CODE_SESSION_ID": "", "ANTIGRAVITY_CONVERSATION_ID": "",
                                     "TRICKTIC_MEMORY_SESSION_ID": "", "TRICKTIC_MEMORY_CLIENT_AGENT": "", "METRIX_MEMORY_SESSION_ID": ""}):
            memory.recall({"query": "x"}, self.repo)
        calls = [c for c in self.server.requests if c[0].endswith("/mcp")]
        self.assertEqual(len(calls), 2)
        for _, _, headers in calls:
            self.assertEqual(headers["X-Memory-Session-Id"], "thread-one")
            self.assertEqual(headers["X-Memory-Session-Agent"], "codex")
        self.server.requests.clear()
        with patch.dict(os.environ, {"HOME": str(self.home), "TRICKTIC_MEMORY_HOST_STATE": str(self.home / "state")}, clear=True):
            memory.recall({"query": "x"}, self.repo, client.load_config(self.home / "host.json"))
        self.assertTrue(all("X-Memory-Session-Id" not in h for _, _, h in self.server.requests))


    def test_default_slots_only_change_for_implicit_deliberate_pair(self):
        scopes = [{"type": "project", "id": "my-repo"}, {"type": "global_user"}]
        for options, sizes in [({}, [5, 3]), ({"scopes": scopes}, [4, 4]),
                               ({"budget": {"max_tokens": 50}}, [4, 4]),
                               ({"budget": {"max_items": 9}}, [5, 4]), ({"automatic": True}, [None, None])]:
            with self.subTest(options=options):
                self.server.requests.clear()
                memory.recall({"query": "x", **options}, self.repo)
                calls = [body["params"]["arguments"]["budget"]
                         for path, body, _ in self.server.requests if path.endswith("/mcp")]
                self.assertEqual([b.get("max_items") for b in calls], sizes)

    def test_recall_combines_project_and_global_and_routes_feedback(self):
        reply = memory.recall({"query": "x"}, self.repo)
        legs = reply["result"]["structuredContent"]["results"]
        self.assertEqual([leg["scope"] for leg in legs], ["project:my-repo", "global_user"])
        self.assertEqual([i["_scope"] for i in memory.items(reply)], ["project:my-repo", "global_user"])
        recall_id = legs[1]["result"]["structuredContent"]["recall"]["recall_id"]
        before = len(self.server.requests)
        memory.mark_useful({"memory_item_id": "mem_global_user", "recall_id": recall_id, "verdict": "useful"}, self.repo)
        calls = self.server.requests[before:]
        self.assertEqual([c[2]["X-Memory-Scope"] for c in calls if c[0].endswith("/mcp")], ["global_user"])

    def test_asked_recall_overlaps_admitted_scopes_and_preserves_receipt_order(self):
        barrier = threading.Barrier(2, timeout=5)
        event = {"event_id": str(uuid.uuid4()), "ticket": str(uuid.uuid4())}
        original = client.HostClient._rpc
        def synchronized(leg, name, arguments, read_only):
            self.assertEqual(arguments["composition"], event)
            barrier.wait()
            return original(leg, name, arguments, read_only)
        self.server.parallel_event = event
        with patch.object(client.HostClient, "_rpc", synchronized):
            reply = memory.recall({"query":"which passage?"}, self.repo)
        legs = reply["result"]["structuredContent"]["results"]
        self.assertEqual([leg["scope"] for leg in legs], ["project:my-repo", "global_user"])
        for leg in legs:
            data = leg["result"]["structuredContent"]["recall"]
            self.assertEqual(memory._receipt_scope(data["recall_id"], data["memory_item_ids"][0]), leg["scope"])

    def test_unprovisioned_repository_recalls_global_and_refuses_writes(self):
        self.server.bindings = {"global_user"}
        reply = memory.recall({"query": "x"}, self.repo)
        self.assertEqual([leg["scope"] for leg in reply["result"]["structuredContent"]["results"]], ["global_user"])
        with self.assertRaises(ClientError):
            memory.remember({"content": "x"}, self.repo)
        with self.assertRaises(ClientError):
            memory.recall({"query": "x", "scope": {"type": "project", "id": "my-repo"}}, self.repo)

    def test_explicit_item_scope_keeps_permission_refusal_without_global_fallback(self):
        self.server.bindings = {"global_user"}
        before = len(self.server.requests)
        with self.assertRaises(ClientError) as caught:
            memory.forget({"memory_item_id":"mem_fixture", "scope":{"type":"project", "id":"my-repo"}}, self.repo)
        self.assertEqual(caught.exception.reason, "capability_denied")
        self.assertTrue(all(h["X-Memory-Scope"] == "project:my-repo" for _, _, h in self.server.requests[before:]))

    def test_remember_defaults_to_the_project_and_saves_globally_when_asked(self):
        memory.remember({"content": "project fact"}, self.repo)
        memory.remember({"content": "global fact", "scope": {"type": "global_user"}}, self.repo)
        memory.remember({"content": "outside a repository"}, self.plain)
        calls = [c for c in self.server.requests if c[0].endswith("/host/write")]
        writes = [(c[2]["X-Memory-Scope"], c[1]["arguments"]) for c in calls]
        self.assertEqual([w[0] for w in writes], ["project:my-repo", "global_user", "global_user"])
        self.assertEqual(writes[0][1]["scope"], {"type": "project", "id": "my-repo"})
        self.assertEqual(writes[1][1]["scope"], {"type": "global_user", "id": "owner-1"})
        self.assertEqual(writes[0][1]["sources"], [memory.SOURCE])
        self.assertEqual({c[1]["promotion"] for c in calls}, {"write_time"})
        self.assertTrue(all(c[2].get("Idempotency-Key") for c in calls))

    def test_saving_reports_unsupported_until_the_service_accepts_it(self):
        self.server.writes_unsupported = True
        with self.assertRaises(ClientError) as caught:
            memory.remember({"content": "x"}, self.repo)
        self.assertEqual(caught.exception.reason, "unsupported")

    def test_correct_and_forget_reach_the_scope_holding_the_item(self):
        reply = memory.forget({"memory_item_id": "mem_global_user"}, self.repo)
        self.assertEqual(reply["result"]["structuredContent"]["forget"]["scope"], "global_user")
        reply = memory.correct({"memory_item_id": "mem_project:my-repo", "content": "c", "reason": "r"}, self.repo)
        self.assertEqual(reply["result"]["structuredContent"]["correct"]["scope"], "project:my-repo")

    def test_forget_and_correct_take_exact_ids_only(self):
        # MCP and CLI share this check: search text is refused before any request.
        for target in ("the deploy fact", "deploy", "", None, "mem_ x", "memcand_"):
            for call in (memory.forget, memory.correct):
                with self.assertRaises(ClientError) as caught:
                    call({"memory_item_id": target, "content": "c"}, self.repo)
                self.assertEqual(caught.exception.reason, "invalid_id")
        self.assertEqual(self.server.requests, [])
        with self.assertRaises(ClientError) as caught:
            memory.forget({"memory_item_id": "memcand_unknown"}, self.repo)
        self.assertEqual(caught.exception.reason, "not_found")

    def test_context_pack_subjects(self):
        self.assertEqual(memory.pack_body({"board_unit_id": "EX-10"})["subject"], {"kind": "board_unit", "unit_id": "EX-10", "path_hints": []})
        self.assertEqual(memory.pack_body({"text": "x", "path_hints": ["a"]})["subject"], {"kind": "free_text", "text": "x", "path_hints": ["a"]})
        with self.assertRaises(ClientError):
            memory.pack_body({})
        with self.assertRaises(ClientError):
            memory.pack_body({"text": "x", "max_tokens": 0})


class CaptureTests(Fixture):
    def payload(self, path, cwd, event, session="s-1"):
        return {"session_id": session, "transcript_path": str(path), "cwd": str(cwd), "hook_event_name": event}

    def handoffs(self):
        return [c[1] for c in self.server.requests if c[0].endswith("/host/handoff")]

    def test_spans_checkpoint_then_close_the_session(self):
        path = self.transcript("s-1", "First synthetic request")
        self.assertEqual(capture.capture(self.payload(path, self.repo, "Stop"), "claude"), "captured")
        self.assertEqual(capture.capture(self.payload(path, self.repo, "Stop"), "claude"), "unchanged")
        self.transcript("s-1", "Second synthetic request")
        self.assertEqual(capture.capture(self.payload(path, self.repo, "SessionEnd"), "claude"), "captured")
        sent = self.handoffs()
        self.assertEqual([h["phase"] for h in sent], ["checkpoint", "final"])
        self.assertIn("Second synthetic request", sent[1]["summary"])
        self.assertEqual(len({h["key"] for h in sent}), 2)
        self.assertEqual(capture.recent_prompts(self.payload(path, self.repo, "SessionStart"), "claude"),
                         ["First synthetic request", "Second synthetic request"])

    def test_global_sessions_are_unsupported_but_kept_queued(self):
        path = self.transcript("g-1", "A global synthetic request")
        self.assertEqual(capture.capture(self.payload(path, self.plain, "SessionEnd", "g-1"), "claude"), "unsupported")
        state = capture.HostState(self.home / "state/capture-global")
        try:
            self.assertEqual(state.db.execute("SELECT count(*),max(attempts) FROM outbox").fetchone(), (1, 0))
        finally:
            state.close()

    def test_transcripts_outside_home_or_linked_are_refused(self):
        outside = Path(tempfile.mkdtemp())
        self.addCleanup(lambda: __import__("shutil").rmtree(outside))
        (outside / "t.jsonl").write_text("{}\n")
        self.assertEqual(capture.capture(self.payload(outside / "t.jsonl", self.repo, "Stop"), "claude"), "source_unavailable")
        link = self.home / "link.jsonl"
        link.symlink_to(outside / "t.jsonl")
        self.assertEqual(capture.capture(self.payload(link, self.repo, "Stop"), "claude"), "source_unavailable")
        self.assertFalse(self.handoffs())

    def test_sweep_closes_sessions_that_never_ended(self):
        path = self.transcript("s-2", "Abandoned synthetic request")
        capture.capture(self.payload(path, self.repo, "Stop", "s-2"), "claude")
        old = time.time() - 2 * capture.IDLE_SECONDS
        os.utime(path, (old, old))
        self.assertEqual(capture.sweep(now=time.time()), 0)  # recently captured
        self.assertEqual(capture.sweep(now=time.time() + 2 * capture.IDLE_SECONDS), 1)
        self.assertEqual(self.handoffs()[-1]["phase"], "checkpoint")  # queued, not sent
        state = capture.HostState(self.home / "state/capture")
        try:
            with state.locked():
                state.drain()
        finally:
            state.close()
        self.assertEqual(self.handoffs()[-1]["phase"], "final")
        self.assertEqual(capture.sweep(now=time.time() + 4 * capture.IDLE_SECONDS), 0)


class InstallerTests(Fixture):
    def test_instructions_section_for_every_installed_agent(self):
        for d in (".claude", ".codex", ".grok"):
            (self.home / d).mkdir(mode=0o700)
        claude_md = self.home / ".claude/CLAUDE.md"
        claude_md.write_text("# Mine\n\n<!-- metrix-memory:begin -->\nold\n<!-- metrix-memory:end -->\n")
        report = agents.instructions(self.home, "add")
        self.assertEqual(report, {"claude": "healthy", "codex": "healthy", "grok": "healthy"})
        text = claude_md.read_text()
        self.assertIn("# Mine", text)
        self.assertIn("tricktic-mem remember", text)
        self.assertNotIn("metrix-mem ", text.split(agents.BEGIN)[1])  # A fresh install names only the new tool.
        self.assertIn("metrix-memory:begin", text)  # Metrix block only goes on replacement.
        agents.instructions(self.home, "add", replace_metrix=True)
        text = claude_md.read_text()
        self.assertEqual(text.count(agents.BEGIN), 1)
        self.assertNotIn("metrix-memory:begin", text)
        self.assertEqual(agents.instructions(self.home, "status")["codex"], "healthy")
        agents.instructions(self.home, "remove")
        self.assertEqual(claude_md.read_text().strip(), "# Mine")

    def test_linked_agent_directory_is_refused_for_that_agent_only(self):
        (self.home / ".claude").mkdir(mode=0o700)
        (self.home / "elsewhere").mkdir(mode=0o700)
        (self.home / ".grok").symlink_to(self.home / "elsewhere")
        self.assertEqual(agents.instructions(self.home, "add"), {"claude": "healthy", "grok": "failed"})
        self.assertFalse((self.home / "elsewhere/AGENTS.md").exists())
        self.assertEqual(agents.mcp(self.home, self.home / "b", "add"), {"grok": "failed"})

    def test_group_writable_agent_directory_is_tightened(self):
        (self.home / ".grok").mkdir()
        (self.home / ".grok").chmod(0o775)  # The account's own folder under a umask of 002.
        self.assertEqual(agents.instructions(self.home, "add"), {"grok": "healthy"})
        self.assertEqual((self.home / ".grok").stat().st_mode & 0o777, 0o755)
        self.assertEqual(agents.mcp(self.home, self.home / "b", "add"), {"grok": "healthy"})

    def test_mcp_for_agents_without_an_adapter(self):
        (self.home / ".grok").mkdir(mode=0o700)
        toml = self.home / ".grok/config.toml"
        toml.write_text('[ui]\nyolo = false\n\n[mcp_servers.other]\ncommand = "keep"\n')
        (self.home / ".gemini").mkdir(mode=0o700)
        (self.home / ".gemini/settings.json").write_text(json.dumps({"theme": "keep", "mcpServers": {"x": {"command": "keep"}}}))
        root = self.home / "bundle"
        self.assertEqual(agents.mcp(self.home, root, "add"), {"grok": "healthy", "gemini": "healthy"})
        self.assertEqual(agents.mcp(self.home, root, "status"), {"grok": "healthy", "gemini": "healthy"})
        import tomllib
        config = tomllib.loads(toml.read_text())
        self.assertEqual(config["mcp_servers"]["tricktic-memory"]["args"], [str(root / "tricktic_memory_mcp.py")])
        self.assertEqual(config["mcp_servers"]["other"], {"command": "keep"})
        gemini = json.loads((self.home / ".gemini/settings.json").read_text())
        self.assertEqual(gemini["mcpServers"]["x"], {"command": "keep"})
        agents.mcp(self.home, root, "remove")
        self.assertNotIn("tricktic-memory]", toml.read_text())
        for name in ("tricktic-memory", "metrix-memory"):  # Either name, unmanaged: never guessed.
            toml.write_text(f'[mcp_servers.{name}]\ncommand = "someone else"\n')
            self.assertEqual(agents.mcp(self.home, root, "add")["grok"], "failed")
            self.assertIn("someone else", toml.read_text())

    def test_claude_capture_hooks_replace_metrix_registrations(self):
        (self.home / ".claude").mkdir(mode=0o700)
        metrix = self.home / ".local/share/metrix/memory-client"
        settings = {"hooks": {"SessionStart": [{"hooks": [
            {"type": "command", "command": f"python3 {metrix}/memory_session_hook.py"},
            {"type": "command", "command": f"python3 {metrix}/memory_capture_hook.py --sweep-idle"},
            {"type": "command", "command": "echo keep"}]}],
            "Stop": [{"hooks": [{"type": "command", "command": f"python3 {metrix}/memory_capture_hook.py"}]}]}}
        (self.home / ".claude/settings.json").write_text(json.dumps(settings))
        native.claude(self.home, metrix, "add")
        hooks = json.loads((self.home / ".claude/settings.json").read_text())["hooks"]
        commands = {event: [h["command"] for g in groups for h in g["hooks"]] for event, groups in hooks.items()}
        self.assertEqual(commands["SessionStart"], ["echo keep", f"python3 {metrix}/memory_session_hook.py"])
        for event in ("Stop", "SessionEnd", "PreCompact"):
            self.assertEqual(commands[event], [f"python3 {metrix}/memory_capture_hook.py"])
        self.assertTrue(native.claude(self.home, metrix, "status")["registered"])

    def test_muse_registers_capture_events(self):
        settings = muse.desired({}, Path("/b"), "add")
        for event in muse.CAPTURE_EVENTS:
            self.assertEqual(settings["hooks"][event][0]["hooks"][0]["command"], "python3 /b/muse_capture_hook.py")
        self.assertEqual(muse.desired(settings, Path("/b"), "remove").get("hooks"), {})


class AdeWorkspaceTests(Fixture):
    def test_ade_sessions_save_through_the_host_credential(self):
        import tricktic_memory_mcp as bridge

        class Ade:
            calls = []
            def rpc(self, name, arguments, read_only=False):
                self.calls.append(name)
                return {"jsonrpc": "2.0", "id": 1, "result": {"structuredContent": {"ade": name}}}
        ade = Ade()
        result = bridge.call_tool("remember", {"content": "x"}, ade, str(self.repo), False)
        self.assertEqual(result["structuredContent"]["remember"]["scope"], "project:my-repo")
        self.assertEqual(bridge.call_tool("recall", {"query": "x", "format": "json"}, ade, str(self.repo), False)["structuredContent"], {"ade": "recall"})
        self.assertEqual(ade.calls, ["recall"])
        (self.home / "host.json").unlink()  # an ADE-only home keeps the ADE path
        bridge.call_tool("remember", {"content": "x"}, ade, str(self.repo), False)
        self.assertEqual(ade.calls, ["recall", "remember"])


class HostInstallTests(Fixture):
    def bundle_files(self):
        import re
        source = (Path(__file__).resolve().parents[2] / "crates/tricktic-memory/src/agent_bundle.rs").read_text()
        names = re.findall(r'"([^"]+)",\s*include_str!\("\.\./\.\./\.\./clients/agent/([^"]+)"\)', source)
        return {name: (Path(__file__).parent / path).read_text() for name, path in names}

    def test_install_replaces_metrix_and_keeps_it_for_rollback(self):
        from installer import host as host_installer
        from installer.main import revision
        for d in (".local", ".local/share", ".local/share/metrix", ".local/bin"):
            (self.home / d).mkdir(mode=0o755)
        metrix = self.home / ".local/share/metrix/memory-client"
        metrix.mkdir()
        metrix.chmod(0o775)  # as installed by Metrix on memory-host
        (metrix / "metrix-mem").write_text("old")
        (self.home / ".local/bin/metrix-mem").symlink_to(metrix / "metrix-mem")
        (self.home / ".claude").mkdir(mode=0o700)
        (self.home / ".claude/CLAUDE.md").write_text("<!-- metrix-memory:begin -->\nold\n<!-- metrix-memory:end -->\n")
        files = self.bundle_files()
        credential = {"token": "memhost_fixture", "credential_id": str(uuid.uuid4()), "expires_at": int(time.time()) + 3600}
        empty_path = self.home / "no-agents-bin"
        empty_path.mkdir()
        with patch.dict(os.environ, {"PATH": str(empty_path)}):  # never run native Codex
            report = host_installer.install(self.home, files, credential, "https://memory.example", replace_metrix=True)
        self.assertEqual(report["bundle_revision"], revision(files))
        self.assertTrue(report["metrix_set_aside"].startswith("memory-client.metrix-"))
        self.assertEqual((self.home / ".local/share/metrix" / report["metrix_set_aside"] / "metrix-mem").read_text(), "old")
        self.assertTrue(metrix.is_symlink())
        self.assertEqual(metrix.resolve().name, revision(files))
        # The old command name now runs the new command.
        self.assertEqual((self.home / ".local/bin/metrix-mem").resolve(), (metrix / "tricktic-mem").resolve())
        config = self.home / ".config/tricktic-memory/host-client.json"
        self.assertEqual(config.stat().st_mode & 0o777, 0o600)
        self.assertEqual(json.loads(config.read_text())["token"], "memhost_fixture")
        settings = json.loads((self.home / ".claude/settings.json").read_text())
        self.assertIn("Stop", settings["hooks"])
        self.assertEqual(json.loads((self.home / ".claude.json").read_text())["mcpServers"]["tricktic-memory"]["args"],
                         [str(metrix / "tricktic_memory_mcp.py")])
        self.assertNotIn("metrix-memory:begin", (self.home / ".claude/CLAUDE.md").read_text())
        self.assertEqual(report["instructions"]["claude"], "healthy")
        self.assertEqual(report["components"]["claude"]["state"], "healthy")
        self.assertEqual(report["components"]["codex"]["state"], "unsupported")


class InstallService(BaseHTTPRequestHandler):
    """The agent API as the first-run guide's copyable step uses it (EX-39)."""
    def log_message(self, *args):
        pass

    def reply(self, status, body):
        raw = json.dumps(body).encode() if body is not None else b""
        self.send_response(status)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_POST(self):
        s = self.server
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/api/memory/v1/host/install-code":
            s.codes.append(body["code"])
            if body["code"] != "GOOD-CODE" or len(s.codes) > 1:
                return self.reply(403, {"code": "install_code_refused"})
            return self.reply(200, {"tenant": "t", "credential_id": str(uuid.uuid4()), "token": "memhost_issued",
                                    "expires_at": int(time.time()) + 3600})
        if self.path == "/api/memory/v1/host/install-report":
            if self.headers.get("Authorization") != "Bearer memhost_issued":
                return self.reply(403, {"code": "capability_denied"})
            s.reports.append(body)
            # An older service answers nothing; a newer one says whether the computer may act.
            return self.reply(204, None) if s.approval is None else self.reply(200, {"approved": s.approval_after == 0})
        self.reply(404, {})

    def do_GET(self):
        s = self.server
        if self.headers.get("Authorization") != "Bearer memhost_issued":
            return self.reply(403, {"code": "capability_denied"})
        if self.path == "/api/memory/v1/host/approval":
            s.approval_after -= 1
            return self.reply(200, {"approved": s.approval_after <= 0})
        if self.path == "/api/memory/v1/host/client-bundle":
            return self.reply(200, s.bundle["manifest"])
        if self.path == "/api/memory/v1/host/client-bundle/" + s.bundle["manifest"]["sha256"]:
            return self.reply(200, s.bundle)
        self.reply(404, {})


class InstallCodeTests(Fixture):
    """`host_install.py --url URL --code CODE`: the step a new owner copies."""
    def setUp(self):
        super().setUp()
        self.install = socketserver.ThreadingTCPServer(("127.0.0.1", 0), InstallService)
        self.install.codes, self.install.reports = [], []
        self.install.approval, self.install.approval_after = None, 0
        _, self.install.bundle = BundleVerificationTests.bundle(self, HostInstallTests.bundle_files(self))
        threading.Thread(target=self.install.serve_forever, daemon=True).start()
        self.addCleanup(self.install.server_close)
        self.addCleanup(self.install.shutdown)
        self.url = f"http://127.0.0.1:{self.install.server_address[1]}"
        for d in (".local", ".local/share", ".local/share/metrix", ".local/bin"):
            (self.home / d).mkdir(mode=0o755)
        (self.home / ".claude").mkdir(mode=0o700)
        self.empty_path = self.home / "no-agents-bin"
        self.empty_path.mkdir()

    def run_install(self, *args):
        import contextlib
        import io
        out = io.StringIO()
        with patch.dict(os.environ, {"PATH": str(self.empty_path)}), contextlib.redirect_stdout(out):
            status = host_install.main(["--url", self.url, *args])
        return status, out.getvalue()

    def test_code_is_exchanged_installed_and_reported_in_plain_words(self):
        status, said = self.run_install("--code", "GOOD-CODE")
        self.assertEqual(status, 0, said)
        self.assertIn("Memory is connected for: Claude Code", said)
        self.assertIn("Go back to the page", said)
        self.assertNotIn("memhost_", said)
        self.assertNotIn("{", said)
        config = self.home / ".config/tricktic-memory/host-client.json"
        self.assertEqual(config.stat().st_mode & 0o777, 0o600)
        self.assertEqual(json.loads(config.read_text())["token"], "memhost_issued")
        self.assertEqual(json.loads(config.read_text())["url"], self.url)
        [report] = self.install.reports
        self.assertEqual(report["overall_state"], "healthy")
        self.assertEqual(report["components"]["claude"], "healthy")
        self.assertEqual(report["components"]["codex"], "unsupported")
        # EX-65: the computer's name and client version for Connected agents.
        self.assertEqual(report["client_version"], self.install.bundle["manifest"]["sha256"])
        self.assertRegex(report.get("hostname", "x"), r"^[A-Za-z0-9._-]+$")

        # The code works once: a second run is told so and changes nothing.
        status, said = self.run_install("--code", "GOOD-CODE")
        self.assertEqual(status, 1)
        self.assertIn("The code was not accepted", said)
        self.assertEqual(len(self.install.reports), 1)

    def test_a_wrong_code_or_extra_option_installs_nothing(self):
        for args, words in ((("--code", "WRONG"), "The code was not accepted"),
                            (("--code", "GOOD-CODE", "--replace-metrix"), "code_takes_no_option")):
            status, said = self.run_install(*args)
            self.assertEqual(status, 1)
            self.assertIn(words, said)
        self.assertFalse((self.home / ".config/tricktic-memory/host-client.json").exists())
        self.assertEqual(self.install.reports, [])
        self.assertEqual(self.install.codes, ["WRONG"])

    def test_an_install_that_fails_after_the_exchange_is_reported_to_the_page(self):
        self.install.bundle["files"]["tricktic-mem"] = "tampered"
        status, said = self.run_install("--code", "GOOD-CODE")
        self.assertEqual(status, 1)
        self.assertIn("Memory was not connected.", said)
        self.assertEqual(self.install.reports, [{"overall_state": "misconfigured", "components": {}}])

    def test_a_computer_from_connected_agents_waits_for_its_owners_approval(self):
        # EX-65: the credential works once the owner approves this computer on the page.
        self.install.approval, self.install.approval_after = True, 2
        with patch.object(host_install, "APPROVAL_POLL_SECONDS", 0):
            status, said = self.run_install("--code", "GOOD-CODE")
        self.assertEqual(status, 0, said)
        self.assertIn("Waiting for approval", said)
        self.assertIn("Go back to the page", said)
        self.assertEqual(self.install.approval_after, 0)

    def test_an_unapproved_computer_says_what_the_owner_still_has_to_do(self):
        self.install.approval, self.install.approval_after = True, 10 ** 6
        with patch.object(host_install, "APPROVAL_POLL_SECONDS", 0), \
                patch.object(host_install, "APPROVAL_WAIT_SECONDS", 0.05):
            status, said = self.run_install("--code", "GOOD-CODE")
        self.assertEqual(status, 0, said)
        self.assertIn("not approved yet", said)
        self.assertNotIn("memhost_", said)


class BundleVerificationTests(unittest.TestCase):
    def bundle(self, files):
        body = json.dumps(files, sort_keys=True, separators=(",", ":")).encode()
        manifest = {"sha256": hashlib.sha256(body).hexdigest(), "canonical_bytes": len(body), "file_count": len(files),
                    "max_bytes": 1 << 20, "files": [{"path": p, "sha256": hashlib.sha256(t.encode()).hexdigest(), "bytes": len(t.encode())} for p, t in sorted(files.items())]}
        return manifest, {"manifest": manifest, "files": dict(files)}

    def test_digest_allowlist_and_size_are_verified_before_anything_runs(self):
        files = {name: "# fixture\n" for name in host_install.REQUIRED}
        manifest, bundle = self.bundle(files)
        self.assertEqual(host_install.verify(manifest, bundle, manifest["sha256"]), files)
        cases = []
        m, b = self.bundle(files); b["files"]["extra.py"] = "x"; cases.append((m, b, None, "file_not_allowed"))
        m, b = self.bundle({**files, "../evil.py": "x"}); cases.append((m, b, None, "file_not_allowed"))
        m, b = self.bundle({**files, "pkg/sub/deep.py": "x"}); cases.append((m, b, None, "file_not_allowed"))
        m, b = self.bundle(files); b["files"]["tricktic-mem"] = "tampered"; cases.append((m, b, None, "file_digest_mismatch"))
        m, b = self.bundle(files); cases.append((m, b, "0" * 64, "digest_mismatch"))
        m, b = self.bundle(files); m["max_bytes"] = 10; b["manifest"] = m; cases.append((m, b, None, "bundle_too_large"))
        m, b = self.bundle(files); m["max_bytes"] = 1 << 30; b["manifest"] = m; cases.append((m, b, None, "invalid_manifest"))
        m, b = self.bundle({k: v for k, v in files.items() if k != "installer/host.py"}); cases.append((m, b, None, "bundle_incomplete"))
        for manifest, bundle, expect, reason in cases:
            with self.assertRaises(host_install.Refused) as caught:
                host_install.verify(manifest, bundle, expect)
            self.assertEqual(str(caught.exception), reason)


class CommandTests(Fixture):
    def run_cli(self, *args, cwd=None):
        # This checks behavior, not latency. Match the other CLI subprocess
        # fixtures' deadline so shared-runner scheduling and SQLite I/O fit.
        before = len(self.server.requests)
        try:
            return subprocess.run([sys.executable, str(Path(__file__).parent / "tricktic-mem"), *args], capture_output=True,
                                  cwd=cwd or self.repo, env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"},
                                  stdin=subprocess.DEVNULL, timeout=60)
        except subprocess.TimeoutExpired:
            # Counts distinguish startup stalls from progress through the fake
            # service without printing request bodies or authorization headers.
            self.fail(f"CLI {args[0]} exceeded 60s; fake-service requests received: "
                      f"{len(self.server.requests) - before}")

    def test_agent_syntax_and_retired_commands(self):
        r = self.run_cli("remember", "A synthetic fact", "--global", "--json")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.server.requests[-1][2]["X-Memory-Scope"], "global_user")
        self.assertEqual(self.server.requests[-1][1]["promotion"], "judge")
        r = self.run_cli("recall", "synthetic", "--all-scopes")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("[project] Fact in project:my-repo", r.stdout.decode())
        self.assertIn("[global] Fact in global_user", r.stdout.decode())
        for retired in ("pin", "trust-writes", "login", "candidates"):
            r = self.run_cli(retired)
            self.assertEqual(r.returncode, 2)
            self.assertTrue(r.stderr)
        r = self.run_cli("forget", "mem_global_user", "--json")
        self.assertEqual(r.returncode, 0, r.stderr)

    def forget(self, *args):
        before = len(self.server.requests)
        r = self.run_cli(*args)
        return r, r.stdout.decode(), r.stderr.decode(), self.server.requests[before:]

    def test_free_text_is_refused_and_nothing_is_searched(self):
        for args in (("forget", "deploy window fact"), ("correct", "deploy window fact", "new text")):
            r, out, err, requests = self.forget(*args)
            self.assertEqual(r.returncode, 1)
            self.assertIn("exact memory id (mem_...) or pending-save id (memcand_...)", err)
            self.assertIn("nothing was searched or changed", err)
            self.assertEqual(requests, [])

    def test_candidate_ids_are_sent_exactly_and_the_outcome_reported(self):
        replies = self.server.write_replies
        replies["memcand_pending"] = {"outcome": "withdrawn", "status": "rejected", "candidate_id": "memcand_pending", "memory_item_id": None}
        replies["memcand_live"] = {"outcome": "archived", "status": "archived", "candidate_id": "memcand_f1", "memory_item_id": "mem_from_live"}
        replies["memcand_draft"] = {"outcome": "replaced", "status": "candidate", "candidate_id": "memcand_new", "withdrawn_candidate_id": "memcand_draft", "memory_item_id": None}
        r, out, err, requests = self.forget("forget", "memcand_pending")
        self.assertEqual(r.returncode, 0, err)
        self.assertEqual(out.strip(), "Withdrew pending save memcand_pending; it will not be saved.")
        self.assertEqual([b["arguments"]["memory_item_id"] for p, b, _ in requests if p.endswith("/host/write")], ["memcand_pending"])
        self.assertFalse(any(b and b.get("params", {}).get("name") == "recall" for _, b, _ in requests))
        r, out, err, _ = self.forget("forget", "memcand_live")
        self.assertEqual(out.strip(), "Archived mem_from_live")
        r, out, err, requests = self.forget("correct", "memcand_draft", "The corrected fact.")
        self.assertEqual(r.returncode, 0, err)
        self.assertEqual(out.strip(), "Replaced pending save memcand_draft with memcand_new; it goes to the quality judge.")
        self.assertEqual(requests[-1][1]["arguments"]["content"], "The corrected fact.")
        r, out, err, _ = self.forget("forget", "memcand_unknown")
        self.assertEqual(r.returncode, 1)
        self.assertIn("(not_found). No memory or pending save has that id", err)

    def test_refused_and_queued_requests_never_print_archived(self):
        replies = self.server.write_replies
        replies["mem_protected"] = {"outcome": "refused", "reason": "protected_forget_is_owner_only", "status": "review_required",
                                    "candidate_id": "memcand_refused", "memory_item_id": "mem_protected"}
        replies["mem_old_service"] = {"status": "review_required", "candidate_id": "memcand_waiting", "memory_item_id": "mem_old_service"}
        replies["memcand_gone"] = {"outcome": "refused", "reason": "candidate_withdrawn", "status": "rejected", "candidate_id": "memcand_gone"}
        r, out, err, _ = self.forget("forget", "mem_protected")
        self.assertEqual(r.returncode, 1)
        self.assertNotIn("Archived", out)
        self.assertEqual(out.strip(), "Refused: mem_protected was not forgotten (protected_forget_is_owner_only): "
                                      "only the owner can forget this memory, from the memory review screen.")
        r, out, err, _ = self.forget("forget", "mem_protected", "--json")
        self.assertEqual(r.returncode, 1)
        self.assertEqual(json.loads(out)["forget"]["outcome"], "refused")
        self.assertIn("Refused:", err)
        r, out, err, _ = self.forget("forget", "mem_old_service")
        self.assertEqual(r.returncode, 0, err)
        self.assertNotIn("Archived", out)
        self.assertIn("waiting for review (memcand_waiting); it is not archived yet", out)
        r, out, err, _ = self.forget("correct", "memcand_gone", "x")
        self.assertEqual(r.returncode, 1)
        self.assertIn("Refused: memcand_gone was not corrected (candidate_withdrawn)", out)


if __name__ == "__main__":
    unittest.main()
