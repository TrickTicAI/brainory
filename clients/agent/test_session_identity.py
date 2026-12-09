"""EX-53: deliberate lookups (MCP, CLI, AGY tools) carry the caller's session.

Evidence comes only from the invocation itself: the agent's own variable for
the commands it runs, the calling session an MCP client names in each call's
`_meta`, or, for Claude Code's long-lived MCP server, the session its own
Claude process last started. Anything else stays unlinked.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

from capture.transport import ClientError
from host import client, memory
from test_host import Fixture

CLIENT = Path(__file__).resolve().parent
CLEAN = {"TRICKTIC_MEMORY_SESSION_ID": "", "TRICKTIC_MEMORY_CLIENT_AGENT": "",
         "METRIX_MEMORY_SESSION_ID": "", "METRIX_MEMORY_CLIENT_AGENT": "", "CLAUDE_CODE_SESSION_ID": "",
         "CODEX_THREAD_ID": "", "ANTIGRAVITY_CONVERSATION_ID": ""}
CODEX_META = {"threadId": "codex-thread", "sessionId": "codex-thread", "progressToken": 1,
              "x-codex-turn-metadata": {"thread_id": "codex-thread", "turn_id": "turn"}}
AGY_META = {"antigravity.google/conversation_id": "agy-conversation", "progressToken": "p:1"}


def tree(*processes):
    """A fake process table: (pid, parent, name, start), child first."""
    table = {pid: (parent, name, start) for pid, parent, name, start in processes}
    return patch.object(client, "_process", lambda pid: table.get(int(pid)) if str(pid).isdigit() else None)


class ShellTests(unittest.TestCase):
    def test_each_agents_own_variable_names_the_session(self):
        for agent, variable in client.SHELL_SESSION.items():
            with patch.dict(os.environ, {**CLEAN, variable: f"{agent}-session"}):
                self.assertEqual(client.caller_session(), (agent, f"{agent}-session"))

    def test_no_or_ambiguous_evidence_stays_unlinked(self):
        with patch.dict(os.environ, CLEAN):
            self.assertIsNone(client.caller_session())
        # A Claude session started from a Codex shell inherits CODEX_THREAD_ID.
        with patch.dict(os.environ, {**CLEAN, "CLAUDE_CODE_SESSION_ID": "inner", "CODEX_THREAD_ID": "outer"}):
            self.assertIsNone(client.caller_session())
        with patch.dict(os.environ, {**CLEAN, "CODEX_THREAD_ID": "outer", "TRICKTIC_MEMORY_CLIENT_AGENT": "muse"}):
            self.assertIsNone(client.caller_session())

    def test_a_named_agent_and_explicit_launcher_session_decide(self):
        with patch.dict(os.environ, {**CLEAN, "CLAUDE_CODE_SESSION_ID": "c", "CODEX_THREAD_ID": "x",
                                     "TRICKTIC_MEMORY_CLIENT_AGENT": "codex"}):
            self.assertEqual(client.caller_session(), ("codex", "x"))
        with patch.dict(os.environ, {**CLEAN, "CLAUDE_CODE_SESSION_ID": "c", "TRICKTIC_MEMORY_SESSION_ID": "launch",
                                     "TRICKTIC_MEMORY_CLIENT_AGENT": "muse"}):
            self.assertEqual(client.caller_session(), ("muse", "launch"))
        with patch.dict(os.environ, {**CLEAN, "CLAUDE_CODE_SESSION_ID": "bad id"}), self.assertRaises(ClientError):
            client.caller_session()


class McpSessionTests(unittest.TestCase):
    def test_codex_and_agy_name_the_session_in_each_call(self):
        for named, name in (("codex", None), ("", "codex-mcp-client"), ("codex", "codex-mcp-client")):
            with patch.dict(os.environ, {**CLEAN, "TRICKTIC_MEMORY_CLIENT_AGENT": named}):
                self.assertEqual(client.mcp_session(CODEX_META, name), ("codex", "codex-thread"))
                nested = {"x-codex-turn-metadata": {"thread_id": "nested"}}
                self.assertEqual(client.mcp_session(nested, name), ("codex", "nested"))
        with patch.dict(os.environ, {**CLEAN, "TRICKTIC_MEMORY_CLIENT_AGENT": "agy"}):
            self.assertEqual(client.mcp_session(AGY_META, "antigravity-client"), ("agy", "agy-conversation"))

    def test_calls_without_their_own_evidence_stay_unlinked(self):
        # A server process inherits its launcher's variables; they name another session.
        inherited = {**CLEAN, "CODEX_THREAD_ID": "parent", "CLAUDE_CODE_SESSION_ID": "parent",
                     "ANTIGRAVITY_CONVERSATION_ID": "parent"}
        for agent, name in (("codex", "codex-mcp-client"), ("agy", "antigravity-client"), ("muse", None), ("", None)):
            with patch.dict(os.environ, {**inherited, "TRICKTIC_MEMORY_CLIENT_AGENT": agent}):
                self.assertIsNone(client.mcp_session({"progressToken": 1}, name))
                self.assertIsNone(client.mcp_session(None, name))
        with patch.dict(os.environ, {**CLEAN, "TRICKTIC_MEMORY_CLIENT_AGENT": "agy"}):
            self.assertIsNone(client.mcp_session(CODEX_META, "antigravity-client"))
            self.assertIsNone(client.mcp_session({"antigravity.google/conversation_id": "bad id"}, "antigravity-client"))
        # The configured agent and the connected client disagree.
        with patch.dict(os.environ, {**CLEAN, "TRICKTIC_MEMORY_CLIENT_AGENT": "codex"}):
            self.assertIsNone(client.mcp_session(CODEX_META, "antigravity-client"))

    def test_claude_server_follows_its_process_across_clear(self):
        tmp = self.enterContext(__import__("tempfile").TemporaryDirectory())
        env = {**CLEAN, "TRICKTIC_MEMORY_CLIENT_AGENT": "claude", "CLAUDE_CODE_SESSION_ID": "launch",
               "TRICKTIC_MEMORY_HOST_STATE": tmp}
        with patch.dict(os.environ, env), patch.object(os, "getppid", return_value=100):
            with tree((100, 1, "claude", "5")):
                # No record yet: the session Claude launched this server for.
                self.assertEqual(client.mcp_session({}, "claude-code"), ("claude", "launch"))
            # The SessionStart hook runs under `sh -c` beneath the same Claude.
            with tree((300, 200, "python3", "9"), (200, 100, "sh", "8"), (100, 1, "claude", "5")), \
                    patch.object(os, "getppid", return_value=200):
                client.note_process_session("claude", "after-clear")
            with tree((100, 1, "claude", "5")):
                self.assertEqual(client.mcp_session({}, "claude-code"), ("claude", "after-clear"))
            # A reused pid is a different process; its record does not apply.
            with tree((100, 1, "claude", "6")):
                self.assertEqual(client.mcp_session({}, "claude-code"), ("claude", "launch"))
            # Records of exited processes are removed on the next write.
            with tree((100, 1, "claude", "6")):
                client.note_process_session("claude", "new-process")
            self.assertEqual(sorted(p.name for p in (Path(tmp) / "processes").iterdir()), ["claude-100-6"])

    def test_invocation_scopes_the_mcp_identity(self):
        with patch.dict(os.environ, {**CLEAN, "CODEX_THREAD_ID": "shell"}):
            with client.invocation(None):
                self.assertIsNone(client.caller_session())
            with client.invocation(("agy", "conversation")):
                self.assertEqual(client.caller_session(), ("agy", "conversation"))
            self.assertEqual(client.caller_session(), ("codex", "shell"))


def sessions(requests, suffix):
    return [(h.get("X-Memory-Session-Agent"), h.get("X-Memory-Session-Id")) for path, _, h in requests if path.endswith(suffix)]


class DeliberateLookupTests(Fixture):
    """The installed entrypoints as real subprocesses against the fake service."""

    def run_mcp(self, env, client_name, *calls):
        lines = [{"jsonrpc": "2.0", "id": 0, "method": "initialize",
                  "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": client_name}}}]
        for i, (name, arguments, meta) in enumerate(calls, 1):
            params = {"name": name, "arguments": arguments}
            if meta is not None:
                params["_meta"] = meta
            lines.append({"jsonrpc": "2.0", "id": i, "method": "tools/call", "params": params})
        out = subprocess.run([sys.executable, str(CLIENT / "tricktic_memory_mcp.py")], cwd=self.repo, timeout=60,
                             input="".join(json.dumps(v) + "\n" for v in lines).encode(), capture_output=True,
                             env={**os.environ, **CLEAN, **env})
        replies = [json.loads(v) for v in out.stdout.decode().splitlines()]
        self.assertTrue(all("error" not in r for r in replies), replies)
        return replies

    def run_cli(self, env, *args):
        out = subprocess.run([sys.executable, str(CLIENT / "tricktic-mem"), *args, "--json"], cwd=self.repo, timeout=60,
                             capture_output=True, env={**os.environ, **CLEAN, **env}, stdin=subprocess.DEVNULL)
        self.assertEqual(out.returncode, 0, out.stderr.decode())

    def test_mcp_recall_and_context_pack_send_the_calling_session(self):
        lookups = (("recall", {"query": "deliberate"}), ("context_pack", {"text": "deliberate task"}))
        for env, name, meta, expected in (
                ({"TRICKTIC_MEMORY_CLIENT_AGENT": "codex"}, "codex-mcp-client", CODEX_META, ("codex", "codex-thread")),
                ({"TRICKTIC_MEMORY_CLIENT_AGENT": "agy"}, "antigravity-client", AGY_META, ("agy", "agy-conversation")),
                ({"TRICKTIC_MEMORY_CLIENT_AGENT": "claude", "CLAUDE_CODE_SESSION_ID": "claude-session"},
                 "claude-code", {"claudecode/toolUseId": "toolu_1"}, ("claude", "claude-session"))):
            self.server.requests.clear()
            self.run_mcp(env, name, *[(tool, args, meta) for tool, args in lookups])
            self.assertEqual(sessions(self.server.requests, "/mcp"), [expected] * 2, name)
            self.assertEqual(sessions(self.server.requests, "/context-pack"), [expected], name)

    def test_mcp_lookups_without_a_known_session_stay_unlinked(self):
        inherited = {"CODEX_THREAD_ID": "launcher", "CLAUDE_CODE_SESSION_ID": "launcher",
                     "ANTIGRAVITY_CONVERSATION_ID": "launcher"}
        for agent, name in (("codex", "codex-mcp-client"), ("agy", "antigravity-client"), ("muse", "muse")):
            self.server.requests.clear()
            self.run_mcp({**inherited, "TRICKTIC_MEMORY_CLIENT_AGENT": agent}, name,
                         ("recall", {"query": "deliberate"}, {"progressToken": 1}), ("context_pack", {"text": "task"}, None))
            looked_up = sessions(self.server.requests, "/mcp") + sessions(self.server.requests, "/context-pack")
            self.assertEqual(looked_up, [(None, None)] * 3, name)

    def test_cli_recall_and_context_pack_send_the_shell_session(self):
        for env, expected in (({"CLAUDE_CODE_SESSION_ID": "claude-shell"}, ("claude", "claude-shell")),
                              ({"CODEX_THREAD_ID": "codex-shell"}, ("codex", "codex-shell")),
                              ({"ANTIGRAVITY_CONVERSATION_ID": "agy-shell"}, ("agy", "agy-shell")),
                              ({}, (None, None)),
                              ({"CLAUDE_CODE_SESSION_ID": "inner", "CODEX_THREAD_ID": "outer"}, (None, None))):
            self.server.requests.clear()
            self.run_cli(env, "recall", "deliberate")
            self.run_cli(env, "context-pack", "--text", "deliberate task")
            self.assertEqual(sessions(self.server.requests, "/mcp"), [expected] * 2, env)
            self.assertEqual(sessions(self.server.requests, "/context-pack"), [expected], env)

    def test_hooks_use_automatic_recall_and_deliberate_packs_stay_deliberate(self):
        from host.hook import session
        with patch.dict(os.environ, CLEAN):
            session({"session_id": "hooked", "cwd": str(self.repo), "hook_event_name": "UserPromptSubmit",
                     "prompt": "Pick up board card EX-53 next please."}, "claude")
        self.run_mcp({"TRICKTIC_MEMORY_CLIENT_AGENT": "codex"}, "codex-mcp-client",
                     ("context_pack", {"text": "task", "automatic": True}, CODEX_META))
        self.run_cli({"CODEX_THREAD_ID": "codex-shell"}, "context-pack", "--text", "task")
        packs = [(body.get("automatic"), h.get("X-Memory-Session-Id")) for path, body, h in self.server.requests
                 if path.endswith("/context-pack")]
        self.assertEqual(packs, [(None, "codex-thread"), (None, "codex-shell")])
        hooks = [body['params']['arguments'] for path, body, h in self.server.requests
                 if path.endswith('/mcp') and h.get('X-Memory-Session-Id') == 'hooked']
        self.assertEqual(len(hooks), 2)
        self.assertTrue(all(args['automatic'] for args in hooks))

    @unittest.skipUnless(Path("/proc/self/stat").exists(), "process records need /proc")
    def test_claude_mcp_follows_the_session_hook_after_clear(self):
        # A stand-in Claude process (its command name is `claude`) runs the
        # SessionStart hook for /clear, then its long-lived MCP server, whose
        # environment still names the session Claude launched it for.
        start = json.dumps({"session_id": "after-clear", "hook_event_name": "SessionStart", "source": "clear",
                            "cwd": str(self.plain)})
        calls = "".join(json.dumps(v) + "\n" for v in (
            {"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"clientInfo": {"name": "claude-code"}}},
            {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "recall", "arguments": {"query": "x"}}}))
        (self.home / "start.json").write_text(start)
        (self.home / "calls.jsonl").write_text(calls)
        claude = self.home / "bin" / "claude"
        claude.parent.mkdir()
        claude.write_text(f"""#!/bin/sh
"{sys.executable}" "{CLIENT / 'memory_session_hook.py'}" < "{self.home / 'start.json'}" > /dev/null
"{sys.executable}" "{CLIENT / 'tricktic_memory_mcp.py'}" < "{self.home / 'calls.jsonl'}"
""")
        claude.chmod(0o700)
        env = {**os.environ, **CLEAN, "TRICKTIC_MEMORY_CLIENT_AGENT": "claude", "CLAUDE_CODE_SESSION_ID": "launch"}
        out = subprocess.run([str(claude)], cwd=self.repo, env=env, capture_output=True, timeout=60)
        self.assertNotIn("error", out.stdout.decode())
        self.assertEqual(set(sessions(self.server.requests, "/mcp")), {("claude", "after-clear")})
        # Another Claude process has no record: its own launch session.
        self.server.requests.clear()
        (self.home / "start.json").write_text(json.dumps({"hook_event_name": "UserPromptSubmit"}))
        subprocess.run([str(claude)], cwd=self.repo, env=env, capture_output=True, timeout=60)
        self.assertEqual(set(sessions(self.server.requests, "/mcp")), {("claude", "launch")})

if __name__ == "__main__":
    unittest.main()
