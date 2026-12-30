"""Host mode: temporary homes, synthetic repositories and fake HTTP only."""
import hashlib
import json
import os
from pathlib import Path
import signal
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

    def standing(self, scope, arguments, data):
        """The service's rule (context/standing/delivery.rs): one digest over the
        instructions and the client's fingerprints, counted as sent here."""
        s, source = self.server, arguments.get("query_source", "")
        if source.startswith("skip_") and source != "skip_task_unchanged":
            return
        text, key = s.standing.get(scope), (scope, self.headers.get("X-Memory-Session-Id"))
        digest, old = (text, tuple(arguments["instruction_fingerprints"])), s.digests.get(key)
        brief = {"version": "tricktic.memory.standing.v1", "state": "unchanged"}
        if digest != old:
            s.digests[key] = digest
            lines = [f"Standing {scope} replaces prior."] if text or old else []
            if text:
                lines.append(f"- {text}")
                data["items"].append({"id": "mem_standing", "revision": 1, "standing": {}, "injection_text": lines[1]})
            brief.update(state="updated", text="\n".join(lines))
        data["standing_brief"] = brief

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
            if getattr(s, "events", None) is not None:
                s.events.append((scope, body))
                if body["action"] == "acknowledge_output":
                    return self.reply(200, {"contract": "memory.recall-event/v1", "acknowledged": True})
                reply = {"contract": "memory.recall-event/v1", "event_id": str(uuid.uuid4()),
                         "ticket": str(uuid.uuid4()), "item_output": True}
                if s.parallel_automatic and self.headers.get("X-Memory-Parallel-Automatic") == "1":
                    reply["parallel_automatic"] = True
                return self.reply(200, reply)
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
        if name == "recall" and scope in getattr(s, "refused_in_reply", ()):
            s.refused_in_reply.remove(scope)
            return self.reply(200, {"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "data": {"code": "capability_denied"}}})
        if name == "recall" and scope in getattr(s, "failing", ()):
            return self.reply(504, {"code": "provider_timeout"})
        if name == "recall":
            recall_id = str(uuid.uuid4())
            items = [] if getattr(s, "empty", False) else [{"id": f"mem_{scope}", "title": f"Fact in {scope}"}]
            data = {"recall_id": recall_id, "items": items, "memory_item_ids": [i["id"] for i in items]}
            if getattr(s, "events", None) is not None:
                # What a hook needs to confirm the rows it printed.
                for item in items:
                    item.update(revision=1, injection_text=f"- Fact in {scope}")
                data["scopes"] = [{"type": "global_user" if scope == "global_user" else "project"}]
            if getattr(s, "standing", None) is not None:
                self.standing(scope, body["params"]["arguments"], data)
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

    def automatic(self, parallel, confirms=True):
        """One automatic lookup against an event-aware service: (reply, how many
        lookups overlapped at most, lookup scopes in order of arrival)."""
        self.server.events, self.server.parallel_automatic = [], parallel
        active, most, order, lock, both = 0, 0, [], threading.Lock(), threading.Event()
        original = client.HostClient._rpc
        def watched(leg, name, arguments, read_only):
            nonlocal active, most
            with lock:
                active += 1
                most = max(most, active)
                order.append(leg.scope)
                if active == 2:
                    both.set()
            try:
                if parallel:
                    both.wait(5)
                return original(leg, name, arguments, read_only)
            finally:
                with lock:
                    active -= 1
        from capture import profiles
        profiles.reset_output()
        self.addCleanup(profiles.reset_output)
        with patch.object(client.HostClient, "_rpc", watched):
            reply = memory.recall({"query": "x", "automatic": True, "query_source": "task_start",
                                   "budget": {"max_chars": 12000}}, self.repo, confirms=confirms)
        return reply, most, order

    def test_automatic_recall_overlaps_both_scopes_and_keeps_order_budget_and_acknowledgement(self):
        from capture import profiles
        reply, most, _ = self.automatic(parallel=True)
        self.assertEqual(most, 2)
        self.assertEqual([leg["scope"] for leg in reply["result"]["structuredContent"]["results"]],
                         ["project:my-repo", "global_user"])
        calls = [body["params"]["arguments"] for path, body, _ in self.server.requests if path.endswith("/mcp")]
        self.assertEqual([c["budget"] for c in calls], [{"max_chars": 6000}] * 2)
        (scope, begin), = self.server.events
        self.assertEqual((scope, begin["automatic"], begin["expected_legs"]), ("project:my-repo", True, 2))
        self.assertEqual(calls[0]["composition"], calls[1]["composition"])
        (origin, event, held), = profiles._OUTPUT.get()
        self.assertEqual((origin.scope, dict(event), held), ("project:my-repo", calls[0]["composition"], reply))

    def test_automatic_recall_stays_serial_with_an_older_service(self):
        reply, most, order = self.automatic(parallel=False)
        self.assertEqual((most, order), (1, ["project:my-repo", "global_user"]))
        self.assertEqual(len(reply["result"]["structuredContent"]["results"]), 2)

    def test_a_caller_that_never_confirms_its_output_keeps_the_serial_order(self):
        # Nobody would notice that global memory answered a start that failed.
        self.server.events, self.server.parallel_automatic = [], True
        with patch.object(client.HostClient, "request", autospec=True, side_effect=client.HostClient.request) as sent:
            memory.recall({"query": "x", "automatic": True}, self.repo)
        self.assertEqual({call.args[0].request_parallel for call in sent.call_args_list}, {None})

    def refused(self, *raised, in_reply=()):
        """The project admits the ticket, then each named lookup is refused once:
        `raised` as an HTTP 403, `in_reply` inside an HTTP 200 JSON-RPC reply."""
        from capture import profiles
        self.server.events, self.server.parallel_automatic = [], True
        self.server.refused_in_reply = list(in_reply)
        original, left, lookups = client.HostClient._rpc, set(raised), []
        def denied(leg, name, arguments, read_only):
            lookups.append((leg.scope, arguments["budget"], "composition" in arguments))
            if leg.scope in left:
                left.discard(leg.scope)
                raise ClientError("capability_denied", status=403)
            return original(leg, name, arguments, read_only)
        profiles.reset_output()
        self.addCleanup(profiles.reset_output)
        with patch.object(client.HostClient, "_rpc", denied):
            reply = memory.recall({"query": "x", "automatic": True, "budget": {"max_chars": 12000}}, self.repo, confirms=True)
        self.assertEqual([leg["scope"] for leg in reply["result"]["structuredContent"]["results"]], ["global_user"])
        return sorted(scope for scope, _, _ in lookups), profiles._OUTPUT.get()

    def test_a_project_refused_mid_lookup_keeps_the_global_answer_without_claiming_its_output(self):
        for refusal in ({"in_reply": ["project:my-repo"]}, None):
            with self.subTest(refusal):
                lookups, pending = self.refused(**refusal) if refusal else self.refused("project:my-repo")
                self.assertEqual((lookups, pending), (["global_user", "project:my-repo"], ()))

    def test_global_memory_refused_with_its_project_is_asked_again_on_its_own_ticket(self):
        both = ["project:my-repo", "global_user"]
        # The service refuses a withdrawn project at the door and the ticket it
        # invalidated inside the other reply, or any mix of the two.
        for raised in ([], both[:1], both[1:], both):
            with self.subTest(raised=raised):
                lookups, pending = self.refused(*raised, in_reply=[s for s in both if s not in raised])
                self.assertEqual(lookups, ["global_user", "global_user", "project:my-repo"])
                self.assertEqual([(s, b["expected_legs"]) for s, b in self.server.events], [("project:my-repo", 2), ("global_user", 1)])
                self.assertEqual([origin.scope for origin, _, _ in pending], ["global_user"])

    def test_another_failure_inside_a_reply_still_prints_nothing(self):
        def failing(leg, name, arguments, read_only):
            if leg.scope == "global_user":
                return {"error": {"data": {"code": "provider_timeout"}}}
            raise ClientError("capability_denied", status=403)
        self.server.events, self.server.parallel_automatic = [], True
        with patch.object(client.HostClient, "_rpc", failing), self.assertRaises(ClientError) as failed:
            memory.recall({"query": "x", "automatic": True}, self.repo, confirms=True)
        self.assertEqual(failed.exception.reason, "provider_timeout")

    def test_a_fast_refusal_does_not_change_the_request_already_under_way(self):
        # M1: the global worker starts only after the project's refusal is handled.
        from concurrent.futures import Future
        self.server.parallel_event = {"event_id": str(uuid.uuid4()), "ticket": str(uuid.uuid4())}
        class Late:
            def __init__(self, **_): pass
            def __enter__(self): return self
            def __exit__(self, *_): return False
            def submit(self, work, *args):
                late = Future()
                late.result = lambda: work(*args)
                return late
        asked = []
        def denied(leg, name, arguments, read_only):
            asked.append((leg.scope, arguments["budget"], "composition" in arguments))
            if leg.scope != "global_user":
                raise ClientError("capability_denied", status=403)
            return {"result": {"content": [], "structuredContent": {"recall": {"recall_id": str(uuid.uuid4()), "items": []}}}}
        with patch("concurrent.futures.ThreadPoolExecutor", Late), patch.object(client.HostClient, "_rpc", denied):
            memory.recall({"query": "x"}, self.repo)
        self.assertEqual(asked, [("project:my-repo", {"max_items": 5}, True), ("global_user", {"max_items": 3}, True)])

    def run_hook(self, agent, payload):
        """The installed command in this process: its printed text."""
        import io
        import memory_session_hook
        stream, stdout = io.TextIOWrapper(io.BytesIO(json.dumps(payload).encode())), io.StringIO()
        with patch.object(memory_session_hook, "ade_session", return_value=False), \
                patch("sys.stdin", stream), patch("sys.stdout", stdout):
            self.assertEqual(memory_session_hook.main(agent), 0)
        return stdout.getvalue()

    def start(self, session, event="UserPromptSubmit", **more):
        return {"cwd": str(self.repo), "session_id": session, "hook_event_name": event,
                "prompt": "Repair the synthetic parser", **more}

    def acknowledged(self):
        return [body for _, body in self.server.events if body["action"] == "acknowledge_output"]

    def test_receipts_are_saved_before_their_handles_are_shown(self):
        self.server.events, self.server.parallel_automatic = [], True
        import memory_session_hook
        original, saved = memory_session_hook.emit, []
        def emit(payload, text):
            saved.extend(memory._receipt_scope(receipt, None) for receipt in self.server.receipts)
            return original(payload, text)
        for agent in ("claude", "codex"):
            saved.clear()
            self.server.receipts.clear()
            with patch.object(memory_session_hook, "emit", emit):
                self.assertIn("Fact in", self.run_hook(agent, self.start(f"saved-{agent}")))
            self.assertEqual(sorted(saved), ["global_user", "project:my-repo"])

    def test_nothing_is_shown_or_confirmed_when_a_receipt_cannot_be_saved(self):
        self.server.events, self.server.parallel_automatic = [], True
        self.run_hook("claude", self.start("earlier"))
        state = memory._receipts()
        with state.locked():
            state.db.execute("CREATE TRIGGER full BEFORE INSERT ON recall_routes BEGIN SELECT RAISE(ABORT, 'synthetic full disk'); END")
        state.close()
        for agent in ("claude", "codex"):
            self.server.events.clear()
            self.server.receipts.clear()
            self.assertEqual(self.run_hook(agent, self.start(f"unsaved-{agent}")), "")
            self.assertEqual(self.acknowledged(), [])
            self.assertTrue(self.server.receipts)

    def test_the_next_prompt_asks_again_for_a_briefing_whose_receipt_was_not_saved(self):
        from capture.state import Busy
        original = memory.remember_receipt
        for parallel in (True, False):
            for lost in ("project:my-repo", "global_user"):
                for agent in ("claude", "codex"):
                    with self.subTest(parallel=parallel, lost=lost, agent=agent):
                        self.server.events, self.server.parallel_automatic = [], parallel
                        session = f"again-{parallel}-{lost}-{agent}"
                        def busy(scope, *more):
                            if scope == lost:
                                raise Busy()
                            return original(scope, *more)
                        asked = lambda: [body["params"]["arguments"]["query_source"] for path, body, _ in self.server.requests
                                         if path.endswith("/mcp") and body["params"]["name"] == "recall"]
                        self.server.requests.clear()
                        with patch.object(memory, "remember_receipt", side_effect=busy):
                            self.assertEqual(self.run_hook(agent, self.start(session)), "")
                        self.assertEqual(asked(), ["task_start"] * 2)  # One lookup in each scope, no loop.
                        self.server.requests.clear()
                        self.assertIn("Fact in", self.run_hook(agent, self.start(session, prompt="Now check the other synthetic file")))
                        self.assertEqual(asked(), ["task_start"] * 2)
                        self.server.requests.clear()
                        self.assertEqual(self.run_hook(agent, self.start(session, prompt="And the third one")), "")
                        self.assertEqual(asked(), ["skip_task_unchanged"] * 2)

    def sources(self):
        """How each lookup since the last call named itself."""
        asked = [body["params"]["arguments"]["query_source"] for path, body, _ in self.server.requests
                 if path.endswith("/mcp") and body["params"]["name"] == "recall"]
        self.server.requests.clear()
        return asked

    def test_a_disk_that_stays_full_costs_one_lookup_per_prompt_and_no_briefing(self):
        import automatic_context
        self.server.events, self.server.parallel_automatic = [], True
        original, writes = automatic_context._write_boundary, []
        def full(*args):  # The attempt is recorded; nothing more fits after it.
            writes.append(None)
            if len(writes) % 2 == 0:
                raise OSError(28, "full")
            return original(*args)
        with patch.object(automatic_context, "_write_boundary", full), \
                patch.object(memory, "remember_receipt", side_effect=OSError(28, "full")):
            for prompt in ("Repair the synthetic parser", "Now check the other synthetic file", "And the third one"):
                self.assertEqual(self.run_hook("claude", self.start("full", prompt=prompt)), "")
                self.assertEqual(self.sources(), ["task_start"] * 2)
                writes[:] = writes[:len(writes) // 2 * 2]
        self.assertIn("Fact in", self.run_hook("claude", self.start("full", prompt="And the fourth one")))
        self.assertEqual(self.sources(), ["task_start"] * 2)
        self.assertEqual(self.run_hook("claude", self.start("full", prompt="And the fifth one")), "")
        self.assertEqual(self.sources(), ["skip_task_unchanged"] * 2)

    def test_a_failed_lookup_or_a_stopped_hook_leaves_the_task_open(self):
        import memory_session_hook
        self.server.events, self.server.parallel_automatic = [], True
        self.server.failing = {"global_user"}
        self.assertEqual(self.run_hook("claude", self.start("open")), "")
        self.server.failing = set()
        with patch.object(memory_session_hook, "emit", side_effect=RuntimeError("synthetic")):
            self.assertEqual(self.run_hook("claude", self.start("open", prompt="Now check the other synthetic file")), "")
        self.assertIn("Fact in", self.run_hook("claude", self.start("open", prompt="And the third one")))
        self.assertEqual(self.sources(), ["task_start"] * 6)

    def test_an_empty_answer_settles_the_task_although_its_receipt_was_not_saved(self):
        from capture.state import Busy
        self.server.events, self.server.parallel_automatic = [], True
        self.server.empty = True
        with patch.object(memory, "remember_receipt", side_effect=Busy()):
            self.assertEqual(self.run_hook("claude", self.start("empty")), "")
            self.assertEqual(self.run_hook("claude", self.start("empty", prompt="Now check the other synthetic file")), "")
            self.assertEqual(self.sources(), ["task_start"] * 2 + ["skip_task_unchanged"] * 2)
            # Half an answer is not an empty one.
            self.server.failing = {"global_user"}
            self.assertEqual(self.run_hook("claude", self.start("half")), "")
            self.assertEqual(self.run_hook("claude", self.start("half", prompt="Now check the other synthetic file")), "")
            self.assertEqual(self.sources(), ["task_start"] * 4)
        self.assertEqual(memory.dropped_briefings()["last_7_days"], 0)

    def test_only_a_prompt_that_had_something_to_show_counts_as_a_dropped_briefing(self):
        from capture.state import Busy
        self.server.events, self.server.parallel_automatic = [], True
        self.assertIn("Fact in", self.run_hook("claude", self.start("counted")))
        with patch.object(memory, "remember_receipt", side_effect=Busy()):
            # Later prompts of the task look up standing instructions only; none changed.
            self.assertEqual(self.run_hook("claude", self.start("counted", prompt="Now check the other synthetic file")), "")
            self.assertEqual(memory.dropped_briefings()["last_7_days"], 0)
            self.assertEqual(self.run_hook("claude", self.start("counted-too")), "")
            self.assertEqual(memory.dropped_briefings()["last_7_days"], 1)

    def test_a_briefing_dropped_for_its_receipts_leaves_a_reason_and_no_content(self):
        import io
        import sqlite3
        from contextlib import redirect_stdout
        from capture.state import Busy
        from host import cli
        def status():
            with redirect_stdout(io.StringIO()) as out:
                cli.doctor(False, str(self.repo))
            return json.loads(out.getvalue())["dropped_briefings"]
        self.server.events, self.server.parallel_automatic = [], True
        self.assertEqual(status(), {"state": "healthy", "last_7_days": 0})
        for number, failure in enumerate((Busy(), sqlite3.OperationalError("database is locked"),
                                          sqlite3.OperationalError("attempt to write a readonly database"), OSError(28, "full"))):
            with patch.object(memory, "remember_receipt", side_effect=failure):
                self.assertEqual(self.run_hook("claude", self.start(f"dropped-{number}")), "")
        report = status()
        self.assertTrue(report.pop("last_at"))
        self.assertEqual(report, {"state": "degraded", "last_7_days": 4, "reasons": {"receipts_busy": 2, "receipts_unwritable": 2}})
        for path in (self.home / "state/dropped-briefings").iterdir():
            self.assertEqual(path.stat().st_size, 0)
            self.assertRegex(path.name, r"^\d+\.receipts_(busy|unwritable)\.[0-9a-f]{32}$")
        # A deliberate lookup says so itself and is not counted.
        with patch.object(memory, "remember_receipt", side_effect=OSError(28, "full")), self.assertRaises(ClientError) as failed:
            memory.recall({"query": "x"}, self.repo)
        self.assertEqual((failed.exception.reason, status()["last_7_days"]), ("receipt_unsaved", 4))
        with patch("time.time", return_value=time.time() + memory.DROPPED_SECONDS + 60):
            self.assertEqual(memory.dropped_briefings()["state"], "healthy")

    def test_a_stalled_agent_that_holds_the_capture_lock_cannot_hold_back_the_exit(self):
        from host import capture, hook
        self.server.events, self.server.parallel_automatic = [], True
        path = self.transcript("stalled", "Synthetic request")
        holder = capture.HostState(capture._root("project:my-repo"))
        self.addCleanup(holder.close)
        fired = []
        def alarm(*_):
            fired.append(True)
            raise AssertionError("the hook waited for the lock")
        previous = signal.signal(signal.SIGALRM, alarm)
        self.addCleanup(signal.signal, signal.SIGALRM, previous)
        with patch.object(hook, "ALONGSIDE_SECONDS", 0), holder.locked():
            signal.alarm(60)  # Ends a hang; no assertion depends on the time.
            try:
                for event in ("SessionStart", "UserPromptSubmit"):
                    for agent in ("claude", "codex"):
                        with self.subTest(event=event, agent=agent):
                            payload = self.start(f"stalled-{agent}-{event}", event, transcript_path=str(path), source="startup")
                            before = len(self.acknowledged())
                            self.assertIn("Fact in", self.run_hook(agent, payload))
                            self.assertEqual(len(self.acknowledged()), before + 1)
            finally:
                signal.alarm(0)
        self.assertEqual(fired, [])
        # The Claude session was noted without the lock, so a later sweep closes it.
        self.assertEqual(capture.sweep(now=time.time() + 2 * capture.IDLE_SECONDS), 1)

    def test_a_skipped_checkpoint_and_an_unsent_queue_wait_for_the_next_hook(self):
        from capture.state import DEADLINE, Busy
        from host import capture
        path = self.transcript("later", "Synthetic request")
        payload = {"session_id": "later", "transcript_path": str(path), "cwd": str(self.repo), "hook_event_name": "Stop"}
        handoffs = lambda: [c for c in self.server.requests if c[0].endswith("/host/handoff")]
        holder = capture.HostState(capture._root("project:my-repo"))
        self.addCleanup(holder.close)
        token = DEADLINE.set(0)
        self.addCleanup(DEADLINE.set, None)
        with holder.locked(), self.assertRaises(Busy):
            capture.capture(payload, "claude")
        # The lock is free but the time is over: the span is queued, not sent.
        self.assertEqual(capture.capture(payload, "claude"), "captured")
        self.assertEqual(handoffs(), [])
        DEADLINE.reset(token)
        self.assertEqual(capture.capture(payload, "claude"), "unchanged")
        self.assertEqual(len(handoffs()), 1)

    def test_a_busy_lock_is_not_counted_against_an_idle_session(self):
        from capture.state import DEADLINE, Busy
        from host import capture
        path = self.transcript("idle", "Synthetic request")
        capture.note_session({"session_id": "idle", "transcript_path": str(path), "cwd": str(self.repo)}, "claude")
        later = time.time() + 2 * capture.IDLE_SECONDS
        with patch.object(capture, "capture", side_effect=Busy()):
            self.assertEqual(capture.sweep(now=later), 0)
        self.assertEqual(capture.sweep(now=later), 1)
        self.assertIsNone(DEADLINE.get())

    def note(self, session):
        path = self.transcript(session, "Synthetic request")
        capture.note_session({"session_id": session, "transcript_path": str(path), "cwd": str(self.repo)}, "claude")

    def test_a_session_noted_while_the_database_is_busy_is_closed_by_a_later_sweep(self):
        import sqlite3
        root = capture._root("project:my-repo")
        capture.HostState(root).close()
        later = time.time() + 2 * capture.IDLE_SECONDS
        for kind in ("IMMEDIATE", "EXCLUSIVE"):
            with self.subTest(kind):
                writer = sqlite3.connect(root / "state.sqlite3", isolation_level=None)
                self.addCleanup(writer.close)
                writer.execute("BEGIN " + kind)
                try:
                    self.note("busy-" + kind)  # No other hook of this session follows.
                finally:
                    writer.execute("ROLLBACK")
                self.assertEqual(capture.sweep(now=later), 1)

    def test_a_note_stays_until_the_table_has_it_and_never_replaces_a_record(self):
        import sqlite3
        root = capture._root("project:my-repo")
        self.note("kept")
        waiting = lambda: [p.stem for p in (root / capture.NOTES).iterdir()]
        source = capture.source_id("claude", "kept")
        state = capture.HostState(root)
        self.addCleanup(state.close)
        writer = sqlite3.connect(root / "state.sqlite3", isolation_level=None)
        self.addCleanup(writer.close)
        writer.execute("BEGIN IMMEDIATE")
        with self.assertRaises(sqlite3.OperationalError), state.locked():
            pass
        self.assertEqual(waiting(), [source])
        writer.execute("ROLLBACK")
        with state.locked():
            record = state.get(source)
            self.assertEqual(record["session_id"], "kept")
            state.save(source, dict(record, final=True))
        self.assertEqual(waiting(), [])
        self.note("kept")  # A resumed session is noted again.
        with state.locked():
            self.assertTrue(state.get(source)["final"])

    def test_no_unfinished_session_is_lost_to_the_row_limit(self):
        root = capture._root("project:my-repo")
        self.note("first")
        note = next((root / capture.NOTES).iterdir())
        record = json.loads(note.read_text())
        state = capture.HostState(root)
        self.addCleanup(state.close)
        def rows():
            return {source for source, in state.db.execute("SELECT source FROM boundaries")}
        with state.locked():  # The oldest rows: a finished one and one not used for long.
            state.save("finished", dict(record, final=True))
            state.save("unused", dict(record, updated=time.time() - 40 * 86400))
        noted = {f"{number:04}" for number in range(1100)}
        for name in noted:
            (note.parent / f"{name}.json").write_text(json.dumps(record))
        with state.locked():
            self.assertEqual(rows(), noted | {note.stem, "unused"})
            state.save("live", record)  # Nor does a session's own capture push one out.
            self.assertEqual(rows(), noted | {note.stem, "unused", "live"})
        self.assertEqual(list(note.parent.iterdir()), [])
        with state.locked():  # Closed sessions make room, down to the limit.
            for name in noted | {note.stem, "unused"}:
                state.save(name, dict(record, final=True))
            state.save("last", record)
            self.assertLessEqual({"live", "last"}, rows())
            self.assertEqual(len(rows() - {"live"}), 1024)

    def test_unfinished_sessions_have_a_limit_and_the_longest_unused_goes_first(self):
        root = capture._root("project:my-repo")
        self.note("first")
        note = next((root / capture.NOTES).iterdir())
        record = json.loads(note.read_text())
        state = capture.HostState(root)
        self.addCleanup(state.close)
        rows = lambda: [source for source, in state.db.execute("SELECT source FROM boundaries ORDER BY rowid")]
        with patch.object(capture, "ROWS", 4), patch.object(capture, "UNFINISHED_ROWS", 8), state.locked():
            for name in "abcdefg":
                state.save(name, record)
            state.save(note.stem, record)
            state.save("a", record)  # Used again, so "b" is now the longest unused.
            with patch.object(capture.json, "loads", side_effect=AssertionError("no row is parsed")):
                state.save("new", record)
            self.assertEqual(rows(), [*"cdefg", note.stem, "a", "new"])
        # Taking up notes needs no room for one more: as many as the limit all stay.
        with state.locked():
            state.db.execute("DELETE FROM boundaries")
        with patch.object(capture, "ROWS", 4), patch.object(capture, "UNFINISHED_ROWS", 8):
            for name in "abcdefgh":
                (root / capture.NOTES / f"{name}.json").write_text(json.dumps(record))
            with state.locked():
                self.assertEqual(sorted(rows()), list("abcdefgh"))
        # A session that comes back is noted, which is a use too.
        with state.locked():
            state.save(note.stem, dict(record, updated=1, progress={"byte_offset": 7}))
            state.save("last", record)
        self.note("first")
        with state.locked():
            self.assertEqual(rows()[-1], note.stem)
            kept = state.get(note.stem)
            self.assertEqual(kept["progress"], {"byte_offset": 7})
            self.assertGreaterEqual(kept["updated"], record["updated"])

    def test_a_note_that_was_cut_off_is_removed_only_when_it_is_old(self):
        root = capture._root("project:my-repo")
        self.note("first")
        old, new = (root / capture.NOTES / f"{name}.tmp" for name in ("old", "new"))
        for path in (old, new):
            path.write_text("{")
        long_ago = time.time() - capture.NOTE_SECONDS - 60
        os.utime(old, (long_ago, long_ago))
        self.assertEqual(capture.sweep(), 0)
        self.assertEqual(list((root / capture.NOTES).iterdir()), [new])

    def test_a_slow_checkpoint_does_not_hold_back_the_briefing_and_is_finished_before_exit(self):
        import io
        import memory_session_hook
        printed, finished, stdout = threading.Event(), [], io.StringIO()
        def slow(*_):
            finished.append(printed.wait(10))
        def emitted(payload, text):
            printed.set()
            return text
        payload = {"cwd": str(self.repo), "session_id": "slow-checkpoint", "hook_event_name": "UserPromptSubmit",
                   "prompt": "Repair the synthetic parser"}
        stream = io.TextIOWrapper(io.BytesIO(json.dumps(payload).encode()))
        with patch.object(memory_session_hook, "ade_session", return_value=False), \
                patch.object(memory_session_hook, "emit", emitted), patch("host.capture.capture", slow), \
                patch("sys.stdin", stream), patch("sys.stdout", stdout):
            memory_session_hook.main("codex")
        self.assertEqual(finished, [True])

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


class HookFixture(Fixture):
    run_hook, start = MemoryTests.run_hook, MemoryTests.start


class UnseenStartTests(HookFixture):
    """EX-299: standing instructions of a start whose text never came out."""
    BOTH = ["Standing project:my-repo replaces prior.", "- Synthetic project instruction",
            "Standing global_user replaces prior.", "- Synthetic global instruction"]

    def setUp(self):
        super().setUp()
        self.reset()

    def reset(self, parallel=True):
        self.server.events, self.server.parallel_automatic = [], parallel
        self.server.standing = {"project:my-repo": "Synthetic project instruction", "global_user": "Synthetic global instruction"}
        self.server.digests, self.server.failing = {}, set()

    def shown(self, session, prompt="Now check the other synthetic file", agent="claude"):
        """The standing lines this prompt prints."""
        output = self.run_hook(agent, self.start(session, prompt=prompt))
        text = json.loads(output)["hookSpecificOutput"]["additionalContext"] if output else ""
        return [line for line in text.split("\n") if line.startswith(("Standing ", "- Synthetic "))]

    def failed_then_shown(self, parallel, agent):
        for failing in ("project:my-repo", "global_user"):
            with self.subTest(failing=failing):
                self.reset(parallel)
                session = str(uuid.uuid4())
                self.server.failing = {failing}
                self.assertEqual(self.run_hook(agent, self.start(session)), "")
                self.assertEqual(len(self.server.digests), 1 if parallel or failing == "global_user" else 0)
                self.server.failing = set()
                self.assertEqual(self.shown(session, "ok", agent), [])  # No standing text comes with this one.
                self.assertEqual(self.shown(session, agent=agent), self.BOTH)
                self.assertEqual(self.shown(session, agent=agent), [])

    def test_a_failed_claude_start_is_made_up_for_by_the_next_prompt(self):
        self.failed_then_shown(True, "claude")

    def test_a_failed_codex_start_is_made_up_for_by_the_next_prompt(self):
        self.failed_then_shown(True, "codex")

    def test_a_failed_start_is_made_up_for_with_an_older_service(self):
        self.failed_then_shown(False, "claude")

    def test_an_instruction_withdrawn_with_a_failed_prompt_is_still_revoked(self):
        session = str(uuid.uuid4())
        self.assertEqual(self.shown(session, "Repair the synthetic parser"), self.BOTH)
        self.server.standing["global_user"] = None
        self.server.failing = {"project:my-repo"}
        self.assertEqual(self.shown(session), [])  # The notice went out with a failed prompt.
        self.server.failing = set()
        self.assertEqual(self.shown(session), [*self.BOTH[:2], "Standing global_user replaces prior."])
        self.assertEqual(self.shown(session), [])

    def test_a_start_that_ends_before_its_text_is_out_counts_as_not_shown(self):
        import memory_session_hook
        session = str(uuid.uuid4())
        with patch.object(memory_session_hook, "emit", side_effect=RuntimeError("synthetic")):
            self.assertEqual(self.run_hook("claude", self.start(session)), "")
        self.assertEqual(self.shown(session), self.BOTH)
        self.assertEqual(self.shown(session), [])

    def test_the_older_of_two_overlapping_prompts_printed_last_is_corrected(self):
        import memory_session_hook
        session, original, inner = str(uuid.uuid4()), memory_session_hook.emit, []
        def late(payload, text):
            if not inner:
                inner.append(None)
                self.server.standing["global_user"] = "Synthetic newer instruction"
                inner.append(self.shown(session))
            return original(payload, text)
        with patch.object(memory_session_hook, "emit", late):
            self.assertEqual(self.shown(session, "Repair the synthetic parser"), self.BOTH)
        newer = [*self.BOTH[:3], "- Synthetic newer instruction"]
        self.assertEqual(inner[1], newer)
        self.assertEqual(self.shown(session), newer)
        self.assertEqual(self.shown(session), [])

    def test_an_undisturbed_session_sends_only_its_own_fingerprints(self):
        from host import instructions
        (self.repo / "AGENTS.md").write_text("- A synthetic instruction for this repository.")
        sent = lambda: [body["params"]["arguments"]["instruction_fingerprints"]
                        for path, body, _ in self.server.requests if path.endswith("/mcp")]
        prints = instructions.fingerprints(self.repo)
        session = str(uuid.uuid4())
        self.shown(session, "Repair the synthetic parser")
        self.shown(session)
        self.assertEqual(sent(), [prints] * 4)
        self.assertEqual(list((self.home / "state/task-starts").iterdir()), [])
        # At the service's limit of 512 the added one takes a place.
        self.server.failing = {"project:my-repo"}
        self.shown(session)
        self.server.failing = set()
        self.server.requests.clear()
        with patch.object(instructions, "fingerprints", return_value=[f"{n:064x}" for n in range(512)]):
            self.assertEqual(self.shown(session), self.BOTH)
        self.assertEqual([len(prints) for prints in sent()], [512, 512])
        self.assertTrue(all(len(value) == 64 for value in sent()[0]))

    def test_the_marks_of_sessions_that_never_came_back_are_removed_when_old(self):
        from host import instructions
        self.server.failing = {"project:my-repo"}
        root = self.home / "state/task-starts"
        for session in ("old", "new"):
            self.shown(session, "Repair the synthetic parser")
            if session == "old":
                old, = root.iterdir()
        new, = set(root.iterdir()) - {old}
        long_ago = time.time() - instructions.MARK_SECONDS - 60
        os.utime(old, (long_ago, long_ago))
        self.server.failing = set()
        self.assertEqual(self.shown("another", "Repair the synthetic parser"), self.BOTH)
        self.assertEqual(list(root.iterdir()), [new])

    def test_a_session_that_comes_back_keeps_its_old_mark(self):
        from host import instructions
        root = self.home / "state/task-starts"
        long_ago = time.time() - instructions.MARK_SECONDS - 60
        def age():
            for path in root.iterdir():
                os.utime(path, (long_ago, long_ago))
        self.server.failing = {"project:my-repo"}
        self.assertEqual(self.shown("back", "Repair the synthetic parser"), [])
        self.server.failing = set()
        age()
        self.assertEqual(self.shown("back", "ok"), [])  # Shows nothing, but uses the session.
        self.assertEqual(self.shown("another", "Repair the synthetic parser"), self.BOTH)
        age()
        self.assertEqual(self.shown("back"), self.BOTH)
        self.assertEqual(self.shown("back"), [])

    def test_instructions_are_not_lost_when_no_mark_can_be_made(self):
        from capture.state import Busy
        original = memory.remember_receipt
        for lost in ("project:my-repo", "global_user"):
            with self.subTest(lost=lost):
                self.reset()
                session = str(uuid.uuid4())
                def busy(scope, *more):
                    if scope == lost:
                        raise Busy()
                    return original(scope, *more)
                with patch("host.instructions.opened", side_effect=OSError(28, "full")):
                    with patch.object(memory, "remember_receipt", side_effect=busy):
                        self.assertEqual(self.shown(session, "Repair the synthetic parser"), [])
                    self.assertEqual(self.shown(session), self.BOTH)
                    # Without a mark they come once more, and never with every prompt.
                    self.assertEqual([self.shown(session) for _ in range(3)], [self.BOTH, [], []])
                self.assertEqual(self.shown(session), [])

    def test_lookups_do_not_overlap_when_a_failed_start_could_not_be_noticed(self):
        with patch("host.instructions.opened", side_effect=OSError(28, "full")), \
                patch.object(memory, "recall", wraps=memory.recall) as recall:
            self.assertEqual(self.shown(str(uuid.uuid4()), "Repair the synthetic parser"), self.BOTH)
        self.assertFalse(recall.call_args.kwargs["confirms"])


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
