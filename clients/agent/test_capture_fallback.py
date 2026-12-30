"""EX-270: ADE fallback closes only in its own authorized project."""
import io
import json
import os
import sys
import uuid
from unittest.mock import patch

import memory_capture_hook
import test_host
from capture.transport import ClientError
from host.client import HostClient


class AdeRouteFallback(test_host.Fixture):
    def setUp(self):
        super().setUp()
        self.path = self.transcript("f-1", "Synthetic request in a changed checkout")
        binding = str(uuid.uuid4())
        st = self.repo.stat()
        self.entry = {"file_id": f"{st.st_dev}:{st.st_ino}", "source_id": str(uuid.uuid4()),
                      "agent": "claude", "session_id": "f-1", "dirty": True}
        self.profile = {"version": 1, "binding_id": binding, "url": HostClient("project:my-repo").config["url"],
                        "token": "fixture", "workspaces": {str(self.repo): self.entry},
                        "transcript_roots": [str(self.path.parent)]}
        self.binding = {"scope_type": "project", "upstream_project_id": "my-repo", "binding_id": binding}
        self.config = self.home / ".config/remote-session/memory-client.json"
        self.config.parent.mkdir(parents=True)
        env = patch.dict(os.environ, {"REMOTE_SESSION_MEMORY_STATE": str(self.home / "ade-state")})
        env.start()
        self.addCleanup(env.stop)

    def run_hook(self, *, event="SessionEnd", host=None, allowed=True, process=None, v2=False):
        config = {"version": 2, "profiles": {self.profile["binding_id"]: self.profile}} if v2 else self.profile
        self.config.write_text(json.dumps(config))
        self.config.chmod(0o600)
        payload = {"session_id": "f-1", "transcript_path": str(self.path), "cwd": str(self.repo), "hook_event_name": event}
        stdin = io.TextIOWrapper(io.BytesIO(json.dumps(payload).encode()))
        def reply(client, path, *args):
            if isinstance(client, HostClient):
                return original(client, path, *args)
            return {"scope": self.binding, "capture_allowed": allowed}
        original = memory_capture_hook.Client.request
        with patch.object(memory_capture_hook.Client, "request", reply), \
                patch.object(HostClient, "binding", return_value=self.binding if host is None else host), \
                patch("capture.collector.process", side_effect=process) as ade, \
                patch.object(sys, "stdin", stdin), patch.object(sys, "argv", ["memory_capture_hook.py"]):
            self.assertEqual(memory_capture_hook.main(), 0)
        return ade

    def handoffs(self):
        return [c for c in self.server.requests if c[0].endswith("/host/handoff")]

    def test_stale_checkout_closes_only_on_the_registered_project(self):
        self.run_hook(event="Stop")
        self.assertFalse(self.handoffs())
        self.run_hook(v2=True)
        self.run_hook()
        self.assertEqual(len(self.handoffs()), 1)
        _, body, headers = self.handoffs()[0]
        self.assertEqual((body["session_id"], body["phase"]), ("f-1", "final"))
        self.assertEqual(headers["X-Memory-Scope"], "project:my-repo")

    def test_stale_checkout_never_switches_binding_project_or_policy(self):
        self.run_hook(host={"binding_id": "different"})
        self.run_hook(allowed=False)
        self.profile["transcript_roots"] = []
        self.run_hook()
        self.profile["transcript_roots"] = [str(self.path.parent)]
        self.git(self.repo, "remote", "set-url", "origin", "git@github.com:Owner/Wrong.git")
        self.run_hook()
        self.assertFalse(self.handoffs())
        self.assertFalse((self.home / "state/capture").exists())

    def test_ade_success_or_failure_after_registration_never_replays_on_host(self):
        self.entry["dirty"] = False
        for process in (None, ClientError("source_denied"), ClientError("policy_denied"), RuntimeError()):
            self.assertEqual(self.run_hook(process=process).call_count, 1)
        self.assertFalse(self.handoffs())

    def test_a_stale_session_with_an_ade_cursor_cannot_replay_old_turns(self):
        from capture.state import State
        state = State(self.home / "ade-state")
        try:
            with state.locked():
                state.save(self.entry["source_id"], {"end": 42, "uncertain": True})
        finally:
            state.close()
        self.run_hook()
        self.assertFalse(self.handoffs())
