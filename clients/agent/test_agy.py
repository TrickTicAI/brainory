"""AGY adapter: temporary homes, synthetic transcripts and the fake service only."""
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import uuid
from unittest.mock import patch

import agy_hook
from capture.agy import _parse_agy_transcript, latest_request
from host import capture
from installer import agy, native
from test_host import Fixture


def record(step, source, kind, **fields):
    return json.dumps({"step_index": step, "source": source, "type": kind, "status": "DONE", **fields}) + "\n"


def request(step, text):
    return record(step, "USER_EXPLICIT", "USER_INPUT", content=f"<USER_REQUEST>\n{text}\n</USER_REQUEST>\n"
                  "<ADDITIONAL_METADATA>\nThe current local time is: 2026-10-08T00:00:00Z.\n</ADDITIONAL_METADATA>")


class AgyFixture(Fixture):
    def setUp(self):
        # Hosts may run with umask 002; the installer refuses group-writable paths.
        self.addCleanup(os.umask, os.umask(0o022))
        super().setUp()
        self.agy_home = self.home / "snap/antigravity-cli/common"
        self.conversation = str(uuid.uuid4())
        self.path = (self.agy_home / ".gemini/antigravity-cli/brain" / self.conversation
                     / ".system_generated/logs/transcript_full.jsonl")
        self.path.parent.mkdir(parents=True)

    def write(self, *lines):
        with self.path.open("a") as f:
            f.writelines(lines)

    def payload(self, workspace, steps=None, conversation=None):
        return {"conversationId": conversation or self.conversation, "workspacePaths": [str(workspace)],
                "transcriptPath": str(self.path), "modelName": "gemini-synthetic", "invocationNum": 0,
                "initialNumSteps": steps}

    def hook(self, event, payload):
        stdin = io.TextIOWrapper(io.BytesIO(json.dumps(payload).encode()))
        out = io.StringIO()
        with patch.object(sys, "stdin", stdin), patch.object(sys, "stdout", out):
            self.assertEqual(agy_hook.main(["--home", str(self.home), event]), 0)
        return json.loads(out.getvalue())

    def requests(self, suffix):
        return [c for c in self.server.requests if c[0].endswith(suffix)]


class ParserTests(AgyFixture):
    def test_requests_tools_and_replies_are_bounded_working_set(self):
        self.write(request(0, "Wire the AGY adapter."),
                   record(1, "MODEL", "PLANNER_RESPONSE", tool_calls=[
                       {"name": "run_command", "args": {"CommandLine": "cargo test\nsecond line"}},
                       {"name": "write_to_file", "args": {"TargetFile": "/w/a.py", "CodeContent": "secret body"}},
                       {"name": "view_file", "args": {"AbsolutePath": "/w/b.py"}}]),
                   "not json\n",
                   record(3, "MODEL", "PLANNER_RESPONSE", content="Wired it."))
        prompts, files, commands, tail, _, usage, effort, _, _, progress, _ = _parse_agy_transcript(str(self.path))
        self.assertEqual((prompts, files, commands, tail), (["Wire the AGY adapter."], ["/w/a.py"], ["cargo test"], "Wired it."))
        self.assertIsNone(usage)  # AGY transcripts report no token usage.
        self.assertNotIn("secret body", json.dumps(progress))
        self.write(request(4, "Now the installer."))
        prompts, files, *_ = _parse_agy_transcript(str(self.path), progress)
        self.assertEqual(prompts, ["Wire the AGY adapter.", "Now the installer."])
        self.assertEqual(files, ["/w/a.py"])

    def test_latest_request_is_the_turn_before_the_model_call(self):
        self.write(request(0, "First."), record(1, "MODEL", "PLANNER_RESPONSE", content="ok"), request(2, "Second."))
        self.assertEqual(latest_request(self.path, 3), (2, "Second."))
        self.assertEqual(latest_request(self.path, 2), (0, "First."))
        self.assertEqual(latest_request(self.path, None), (2, "Second."))


class HookTests(AgyFixture):
    def test_first_task_recalls_project_and_global_and_slash_turn_is_skipped(self):
        self.write(request(0, "What do we know about the deploy route?"))
        reply = self.hook("PreInvocation", self.payload(self.repo, 1))
        text = reply["injectSteps"][0]["ephemeralMessage"]
        self.assertIn("Fact in project:my-repo", text)
        self.assertIn("Fact in global_user", text)
        recalls = len(self.requests("/mcp"))
        self.assertEqual(recalls, 2)
        arguments = [body['params']['arguments'] for _, body, _ in self.requests('/mcp')]
        self.assertEqual(len({a['automatic_event_id'] for a in arguments}), 1)
        self.assertTrue(all(a['query_source'] == 'task_start' for a in arguments))
        for _, _, headers in self.requests("/mcp"):
            self.assertEqual(headers["X-Memory-Session-Id"], self.conversation)
            self.assertEqual(headers["X-Memory-Session-Agent"], "agy")
        # The next model call of the same turn: same memory, no new recall.
        self.write(record(1, "MODEL", "PLANNER_RESPONSE", tool_calls=[{"name": "view_file", "args": {}}]))
        self.assertEqual(self.hook("PreInvocation", self.payload(self.repo, 1)), reply)
        self.assertEqual(len(self.requests("/mcp")), recalls)
        # A slash prompt records skips, not another injection.
        self.write(record(2, "MODEL", "PLANNER_RESPONSE", content="ok"), request(3, "/help"))
        self.assertEqual(self.hook("PreInvocation", self.payload(self.repo, 4)), {})
        skipped = [body['params']['arguments'] for _, body, _ in self.requests('/mcp')][recalls:]
        self.assertEqual(len(skipped), 2)
        self.assertTrue(all(a['query_source'] == 'skip_slash_command' for a in skipped))

    def test_a_lost_briefing_is_asked_for_by_the_next_prompt_not_the_next_model_call(self):
        from capture.state import Busy
        from host import memory
        def sources():
            return [body["params"]["arguments"]["query_source"] for _, body, _ in self.requests("/mcp")]
        self.write(request(0, "What do we know about the deploy route?"))
        with patch.object(memory, "remember_receipt", side_effect=Busy()):
            self.assertEqual(self.hook("PreInvocation", self.payload(self.repo, 1)), {})
        self.assertEqual(self.hook("PreInvocation", self.payload(self.repo, 1)), {})
        self.assertEqual(sources(), ["task_start"] * 2)
        self.write(record(1, "MODEL", "PLANNER_RESPONSE", content="ok"), request(2, "Now check the restore of it."))
        with patch("agy_hook.print", side_effect=BrokenPipeError(), create=True):  # Nor is one that never came out shown.
            with self.assertRaises(ValueError):
                self.hook("PreInvocation", self.payload(self.repo, 3))
        self.write(record(3, "MODEL", "PLANNER_RESPONSE", content="ok"), request(4, "And now the third part."))
        self.assertIn("Fact in global_user", self.hook("PreInvocation", self.payload(self.repo, 5))["injectSteps"][0]["ephemeralMessage"])
        self.write(record(5, "MODEL", "PLANNER_RESPONSE", content="ok"), request(6, "And now the fourth part."))
        self.assertEqual(self.hook("PreInvocation", self.payload(self.repo, 7)), {})
        self.assertEqual(sources(), ["task_start"] * 6 + ["skip_task_unchanged"] * 2)
        self.assertEqual(list((self.home / "state/task-starts").glob("*.open")), [])

    def test_outside_a_repository_recalls_global_memory_only(self):
        self.write(request(0, "Plan my week, please, in detail."))
        text = self.hook("PreInvocation", self.payload(self.plain, 1))["injectSteps"][0]["ephemeralMessage"]
        self.assertIn("Fact in global_user", text)
        self.assertNotIn("project:my-repo", text)

    def test_board_unit_prompt_uses_the_same_automatic_precision_path(self):
        self.write(request(0, "Please continue EX-12 from the board."))
        with patch("host.memory.context_pack") as pack:
            reply = self.hook("PreInvocation", self.payload(self.repo, 1))
        pack.assert_not_called()
        self.assertIn("Relevant memory", reply["injectSteps"][0]["ephemeralMessage"])
        self.assertTrue(self.requests("/mcp"))

    def test_stop_captures_the_turn_into_project_or_global_memory(self):
        self.write(request(0, "Wire the AGY adapter."), record(1, "MODEL", "PLANNER_RESPONSE", content="Wired it."))
        self.assertEqual(self.hook("Stop", self.payload(self.repo)), {"decision": ""})
        sent = [c for c in self.requests("/host/handoff")]
        self.assertEqual(len(sent), 1)
        self.assertEqual(sent[0][2]["X-Memory-Scope"], "project:my-repo")
        self.assertEqual((sent[0][1]["agent"], sent[0][1]["phase"], sent[0][1]["session_id"]),
                         ("agy", "checkpoint", self.conversation))
        self.assertIn("Asked: Wire the AGY adapter.", sent[0][1]["summary"])
        self.assertEqual(self.hook("Stop", self.payload(self.repo)), {"decision": ""})
        self.assertEqual(len(self.requests("/host/handoff")), 1)  # unchanged span
        # A global session: the fake service does not capture global yet; queued.
        other = str(uuid.uuid4())
        self.path = self.path.parents[3] / other / ".system_generated/logs/transcript_full.jsonl"
        self.path.parent.mkdir(parents=True)
        self.write(request(0, "Plan my week outside a repository."))
        self.hook("Stop", self.payload(self.plain, conversation=other))
        self.assertEqual(self.requests("/host/handoff")[-1][2]["X-Memory-Scope"], "global_user")

    def test_first_call_registers_the_session_for_the_idle_sweep(self):
        self.write(request(0, "Wire the AGY adapter."))
        self.hook("PreInvocation", self.payload(self.repo, 1))
        old = capture.time.time() - 2 * capture.IDLE_SECONDS
        os.utime(self.path, (old, old))
        self.assertEqual(capture.sweep(now=capture.time.time() + 2 * capture.IDLE_SECONDS), 1)

    def test_foreign_or_mismatched_transcripts_are_refused(self):
        self.write(request(0, "Wire the AGY adapter."))
        for change in ({"conversationId": str(uuid.uuid4())}, {"transcriptPath": str(self.home / "x/transcript_full.jsonl")},
                       {"conversationId": "not-a-uuid"}):
            self.assertEqual(self.hook("Stop", {**self.payload(self.repo), **change}), {"decision": ""})
            self.assertEqual(self.hook("PreInvocation", {**self.payload(self.repo, 1), **change}), {})
        self.assertFalse(self.requests("/host/handoff"))
        self.assertFalse(self.requests("/mcp"))

    def test_failures_and_internal_runs_answer_the_neutral_result(self):
        self.write(request(0, "Wire the AGY adapter."))
        (self.home / "host.json").unlink()
        self.assertEqual(self.hook("PreInvocation", self.payload(self.repo, 1)), {})
        self.assertEqual(self.hook("Stop", self.payload(self.repo)), {"decision": ""})
        with patch.dict(os.environ, {"METRIX_INTERNAL_EXECUTION": "1"}):
            self.assertEqual(self.hook("Stop", self.payload(self.repo)), {"decision": ""})
        self.assertFalse(self.server.requests)

    def test_installed_command_names_the_owner_home_under_agy_home(self):
        self.write(request(0, "What do we know about the deploy route?"))
        command = agy.command(self.home, Path(__file__).parent, "PreInvocation")
        env = {**os.environ, "HOME": str(self.agy_home), "PYTHONDONTWRITEBYTECODE": "1"}
        env.pop("TRICKTIC_MEMORY_HOST_STATE")
        out = subprocess.run(["sh", "-c", command], input=json.dumps(self.payload(self.repo, 1)).encode(),
                             capture_output=True, cwd=self.home, env=env, timeout=60)
        self.assertIn("Fact in global_user", json.loads(out.stdout)["injectSteps"][0]["ephemeralMessage"])
        self.assertTrue((self.home / ".local/state/tricktic-memory/host/agy-turns").is_dir())
        self.assertFalse((self.agy_home / ".local").exists())


class InstallerTests(AgyFixture):
    def config(self, name):
        return self.agy_home / ".gemini/config" / name

    def test_registers_hooks_and_tools_preserving_other_settings(self):
        root = self.home / "bundle"
        self.config("x").parent.mkdir(parents=True)
        self.config("hooks.json").write_text(json.dumps({"remote-session-observer": {"Stop": [{"command": "keep"}]}}))
        self.config("mcp_config.json").write_text(json.dumps({"mcpServers": {"remote-session": {"command": "keep"}}}))
        report = agy.configure(self.home, root, "add")
        self.assertEqual(report["homes"], {"snap/antigravity-cli/common": "healthy"})  # ~ has no AGY state
        hooks = json.loads(self.config("hooks.json").read_text())
        self.assertEqual(hooks["remote-session-observer"], {"Stop": [{"command": "keep"}]})
        self.assertEqual(hooks["tricktic-memory"]["PreInvocation"][0]["command"],
                         f"python3 {root}/agy_hook.py --home {self.home} PreInvocation")
        self.assertEqual(set(hooks["tricktic-memory"]), {"PreInvocation", "Stop"})
        servers = json.loads(self.config("mcp_config.json").read_text())["mcpServers"]
        self.assertEqual(servers["remote-session"], {"command": "keep"})
        self.assertEqual(servers["tricktic-memory"]["args"], [str(root / "tricktic_memory_mcp.py")])
        self.assertEqual(servers["tricktic-memory"]["env"]["HOME"], str(self.home))
        self.assertEqual(servers["tricktic-memory"]["env"]["TRICKTIC_MEMORY_CLIENT_AGENT"], "agy")
        self.assertEqual(self.config("mcp_config.json").stat().st_mode & 0o777, 0o600)
        self.assertTrue(agy.configure(self.home, root, "status")["registered"])
        # Repair: a stale registration converges; status reports it first.
        hooks["tricktic-memory"]["Stop"][0]["command"] = "python3 /old/agy_hook.py --home /x Stop"
        self.config("hooks.json").write_text(json.dumps(hooks))
        self.assertFalse(agy.configure(self.home, root, "status")["registered"])
        self.assertTrue(agy.configure(self.home, root, "add")["registered"])
        # Uninstall removes only what the installer owns.
        self.assertEqual(agy.configure(self.home, root, "remove")["state"], "removed")
        self.assertEqual(json.loads(self.config("hooks.json").read_text()), {"remote-session-observer": {"Stop": [{"command": "keep"}]}})
        self.assertEqual(json.loads(self.config("mcp_config.json").read_text()), {"mcpServers": {"remote-session": {"command": "keep"}}})

    def test_every_agy_home_and_unmanaged_entries(self):
        (self.home / ".gemini/antigravity-cli").mkdir(parents=True)
        self.config("x").parent.mkdir(parents=True)
        self.config("mcp_config.json").write_text("")  # AGY's first sign-in leaves it empty.
        root = self.home / "bundle"
        self.assertEqual(agy.configure(self.home, root, "add")["homes"],
                         {"~": "healthy", "snap/antigravity-cli/common": "healthy"})
        self.assertTrue((self.home / ".gemini/config/hooks.json").exists())
        foreign = {"mcpServers": {"metrix-memory": {"command": "someone-else"}}}
        self.config("mcp_config.json").write_text(json.dumps(foreign))
        report = agy.configure(self.home, root, "add")
        self.assertEqual(report["homes"]["snap/antigravity-cli/common"], "failed")
        self.assertEqual(report["state"], "broken")
        self.assertEqual(json.loads(self.config("mcp_config.json").read_text()), foreign)
        self.config("mcp_config.json").write_text("{}")
        self.config("hooks.json").write_text(json.dumps({"tricktic-memory": {"Stop": [{"command": "mine.sh"}]}}))
        self.assertEqual(agy.configure(self.home, root, "add")["homes"]["snap/antigravity-cli/common"], "failed")

    def test_owner_disable_stands_and_reports_unhealthy(self):
        self.config("x").parent.mkdir(parents=True)
        root = self.home / "bundle"
        agy.configure(self.home, root, "add")
        hooks = json.loads(self.config("hooks.json").read_text())
        hooks["tricktic-memory"]["enabled"] = False
        self.config("hooks.json").write_text(json.dumps(hooks))
        self.assertFalse(agy.configure(self.home, root, "add")["registered"])
        self.assertIs(json.loads(self.config("hooks.json").read_text())["tricktic-memory"]["enabled"], False)

    def test_locked_or_linked_configuration_is_refused_and_group_write_is_tightened(self):
        import fcntl
        folder = self.config("x").parent
        folder.mkdir(parents=True)
        root = self.home / "bundle"
        with open(self.config("mcp_config.json.rs-lock"), "a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)  # The ADE's launcher is writing.
            self.assertEqual(agy.configure(self.home, root, "add")["state"], "broken")
        self.assertFalse(self.config("hooks.json").exists())
        moved = folder.with_name("config-elsewhere")
        folder.rename(moved)
        folder.symlink_to(moved)
        self.assertEqual(agy.configure(self.home, root, "add")["state"], "broken")
        self.assertFalse((moved / "hooks.json").exists())
        folder.unlink()
        moved.rename(folder)
        folder.chmod(0o775)  # The account's own folder under a umask of 002.
        self.assertEqual(agy.configure(self.home, root, "add")["state"], "healthy")
        self.assertEqual(folder.stat().st_mode & 0o777, 0o755)

    def test_native_installer_reports_agy(self):
        self.config("x").parent.mkdir(parents=True)
        empty = self.home / "no-agents-bin"
        empty.mkdir()
        with patch.dict(os.environ, {"PATH": str(empty)}):
            components = native.configure(self.home, self.home / "bundle", "add")
        self.assertEqual(components["agy"]["state"], "healthy")
        (self.home / "snap").rename(self.home / "snap-gone")
        with patch.dict(os.environ, {"PATH": str(empty)}):
            self.assertEqual(native.configure(self.home, self.home / "bundle", "status")["agy"]["state"], "unsupported")


if __name__ == "__main__":
    import unittest
    unittest.main()
