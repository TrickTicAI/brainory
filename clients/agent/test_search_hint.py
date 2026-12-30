import concurrent.futures
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from automatic_context import boundary_query, settle_task
from host.standing import render
from memory_search_hint import consume, delivered, HEADER, NUDGE


class SearchHint(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.cwd = tmp.name
        env = patch.dict(os.environ, {"TRICKTIC_MEMORY_HOST_STATE": tmp.name})
        env.start()
        self.addCleanup(env.stop)
        self.payload = {"cwd": tmp.name, "session_id": "demo", "prompt": "Investigate cache misses"}
        self.lines = [f"- [repo] {word} — https://github.com/org/repo/blob/abc/{word}.rs#L1 — {word}"
                      for word in ("cache", "timeout")]

    def start(self, unit, agent="claude"):
        p = dict(self.payload, board_unit_id=unit)
        _, source = boundary_query(p, "repo", agent)
        settle_task(p, True)  # As the hook does when its text is out.
        reply = {"result": {"structuredContent": {"recall": {"task_repo_passages": [
            {"score": 2-i, "line": line} for i, line in enumerate(self.lines)]}}}}
        return p, render(reply, "", source)

    def tool(self, name="Grep", **tool_input):
        return dict(self.payload, hook_event_name="PreToolUse", tool_name=name, tool_input=tool_input)

    def test_current_task_only_and_one_concurrent_search(self):
        old, old_text = self.start("EX-1")
        p, text = self.start("EX-2")
        self.assertIn(NUDGE + "\n" + HEADER + "\n" + self.lines[0], text)
        delivered(old, old_text)
        search = self.tool(pattern="timeout")
        self.assertIsNone(consume(search, "claude"))
        delivered(p, text)
        self.assertIsNone(consume(self.tool("Read", file_path="timeout.rs"), "claude"))
        self.assertIsNone(consume(search, "codex"))
        self.assertIsNone(consume(dict(search, session_id="other"), "claude"))
        with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
            answers = list(pool.map(lambda _: consume(search, "claude"), range(12)))
        shown, = [a for a in answers if a]
        self.assertIn(self.lines[1], shown)
        self.assertNotIn(self.lines[0], shown)
        self.assertNotIn(HEADER, shown)  # EX-245 must not count a second task briefing.
        self.assertLess(len(shown), 600)
        delivered(p, text)
        self.assertIsNone(consume(search, "claude"))
        next_task, text = self.start("EX-3")
        delivered(next_task, text)
        self.assertIn(self.lines[0], consume(self.tool("Bash", command="rg --files"), "claude"))

    def test_native_entrypoint_is_advisory_and_silent_on_failure(self):
        script = Path(__file__).with_name("memory_search_hint.py")
        p, text = self.start("EX-2", "codex")
        delivered(p, text)
        payload = self.tool("exec", input='await tools.exec_command({cmd:"rg timeout src"})')
        def run(raw):
            result = subprocess.run([sys.executable, str(script), "--codex"], input=raw, text=True,
                                    capture_output=True, check=True)
            self.assertEqual(result.stderr, "")
            return result.stdout
        self.assertEqual(run("{"), "")
        output = json.loads(run(json.dumps(payload)))["hookSpecificOutput"]
        self.assertEqual(set(output), {"hookEventName", "additionalContext"})
        self.assertIn(self.lines[1], output["additionalContext"])
        self.assertEqual(run(json.dumps(payload)), "")

    def test_capture_reads_and_edits_without_bodies(self):
        from capture.common import remember_read_paths
        operands = []
        remember_read_paths(operands, "sed -n '/unrelated/private/p' src/read.rs", self.cwd)
        self.assertEqual(operands, [])
        remember_read_paths(operands, "sed -n '1,4p' src/read.rs", self.cwd)
        self.assertEqual(operands, [str(Path(self.cwd)/"src/read.rs")])
        from capture.claude import _parse_transcript
        from capture.codex import _parse_codex_rollout
        path = Path(self.cwd) / "session.jsonl"
        tools = [{"name": "Read", "input": {"file_path": "src/read.rs"}},
                 {"name": "Edit", "input": {"file_path": "src/edit.rs"}},
                 {"name": "Bash", "input": {"command": "cat src/cli.py"}}]
        path.write_text(json.dumps({"type":"assistant", "cwd":self.cwd, "message":{"content":[
            dict(t,type="tool_use") for t in tools]}}) + "\n")
        self.assertEqual(set(_parse_transcript(str(path))[1]), {"src/edit.rs", str(Path(self.cwd)/"src/read.rs"),
                                                               str(Path(self.cwd)/"src/cli.py")})
        rows = [{"type":"session_meta","payload":{"cwd":self.cwd}},
                {"type":"response_item","payload":{"type":"function_call","name":"exec_command",
                 "arguments":json.dumps({"cmd":"cat src/cli.py","workdir":self.cwd})}}]
        rows.extend([
            {"type":"response_item", "payload":{"type":"custom_tool_call", "name":"exec",
             "input":'await tools.exec_command({cmd:"cat src/literal.rs"})'}},
            {"type":"response_item", "payload":{"type":"custom_tool_call", "name":"exec",
             "input":'await tools.exec_command({cmd:"cat src/unknown.rs", workdir:repo})'}},
            {"type":"event_msg", "payload":{"type":"item_completed","item":{"type":"CommandExecution",
             "command":["/bin/bash","-lc","cat src/completed.rs"]}}},
        ])
        path.write_text("\n".join(map(json.dumps, rows)))
        self.assertEqual(set(_parse_codex_rollout(str(path))[1]), {
            str(Path(self.cwd)/"src"/name) for name in ("cli.py","literal.rs","completed.rs")})


from test_host import Fixture, Service


class InstalledHookJourney(Fixture):
    def test_prompt_to_first_search_through_registered_claude_commands(self):
        from installer.native import claude
        import shlex
        root = Path(__file__).resolve().parent
        claude(self.home, root, "add")
        hooks = json.loads((self.home / ".claude/settings.json").read_text())["hooks"]
        env = {k: os.environ[k] for k in ("PATH", "HOME", "TRICKTIC_MEMORY_HOST_CONFIG", "TRICKTIC_MEMORY_HOST_STATE")}
        def hook(event, **fields):
            cmd = hooks[event][-1]["hooks"][0]["command"]
            payload = dict(cwd=str(self.repo), session_id="hook-journey", hook_event_name=event, **fields)
            return subprocess.run(shlex.split(cmd), input=json.dumps(payload), text=True, capture_output=True,
                                  cwd=self.repo, env=env, check=True).stdout

        line = "- [my-repo] Cache — https://github.com/org/my-repo/blob/abcdef1/cache.py#L1 — Read the cache."
        original = Service.reply
        def passage(handler, status, body):
            if (handler.headers.get("X-Memory-Scope") == "project:my-repo"
                    and "recall" in body.get("result", {}).get("structuredContent", {})):
                body["result"]["structuredContent"]["recall"]["task_repo_passages"] = [{"line":line, "score":1}]
            return original(handler, status, body)

        with patch.object(Service, "reply", passage):
            brief = hook("UserPromptSubmit", prompt="Investigate the cache files")
        self.assertIn(NUDGE, json.loads(brief)["hookSpecificOutput"]["additionalContext"])
        requests = len(self.server.requests)
        search = dict(tool_name="Grep", tool_input={"pattern":"cache"})
        self.assertIn(line, json.loads(hook("PreToolUse", **search))["hookSpecificOutput"]["additionalContext"])
        self.assertEqual(hook("PreToolUse", **search), "")
        self.assertEqual(len(self.server.requests), requests)
