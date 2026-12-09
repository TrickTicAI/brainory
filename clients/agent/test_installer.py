"""Private synthetic homes only; never run native Codex or a live authority."""
import fcntl
import json
import os
from pathlib import Path
import pwd
import re
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch
import uuid
from installer import builtin, files, main, muse, native, codex
from capture.transport import Client, ClientError


class InstallerTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home = Path(self.tmp.name)
        self.files = {"tricktic-mem": "fixture", "installer/codex.py": "fixture"}
        self.r = {"version": 1, "request_id": str(uuid.uuid4()), "client_id": str(uuid.uuid4()),
                  "binding_id": str(uuid.uuid4()), "generation": 1, "action": "install",
                  "home": {"path": str(self.home), "account": pwd.getpwuid(os.getuid()).pw_name,
                           "uid": os.getuid()}, "fence": {"mode": "read_only", "paused": False,
                  "policy_epochs": [1], "permission_revision": 1, "deletion_watermark": 0},
                  "credential": {"id": str(uuid.uuid4()), "token": "rsm_fixture-only",
                                 "origin": "https://example.invalid", "expires_at": int(time.time())+3600}}

    def apply(self, **updates):
        r = {**self.r, **updates}
        with patch("installer.main.configure", return_value={"fixture": main.component("healthy")}):
            return main.apply(self.home, r, self.files)

    def test_unmanaged_links_are_not_replaced(self):
        parent = self.home / ".local/share/metrix"
        parent.mkdir(parents=True)
        link = parent / "memory-client"
        link.symlink_to(self.home / "unrelated")
        with self.assertRaises(ValueError):
            self.apply()
        self.assertEqual(os.readlink(link), str(self.home / "unrelated"))

    def test_component_failure_cannot_claim_cleanup(self):
        self.apply()
        with patch("installer.main.configure", return_value={"muse": main.component("failed")}):
            r = main.apply(self.home, {**self.r, "generation": 2, "action": "revoke"}, self.files)
        self.assertFalse(r["cleanup_complete"])
        self.assertFalse((self.home / main.CONFIG).exists())

    def test_codex_owner_trust_and_unrelated_configuration(self):
        root = self.home / "bundle"
        expected = codex.desired_hooks(root, native.SPECS)
        foreign = {"hooks": [{"type": "command", "command": "echo keep"}]}
        config = {"theme": "keep", "hooks": {"SessionStart": [foreign]},
                  "mcp_servers": {"other": {"command": "keep"}}}
        edits = codex.edits_for(config, expected)
        self.assertEqual(config["hooks"]["SessionStart"], [foreign])
        self.assertEqual(next(e for e in edits if e["keyPath"] == "hooks.SessionStart")["value"][0], foreign)
        self.assertEqual(next(e for e in edits if e["keyPath"] == "mcp_servers")["value"]["other"], {"command": "keep"})
        hooks = [{"sourcePath": str(self.home / ".codex/config.toml"),
                  "eventName": k[0].lower()+k[1:], "command": v["hooks"][0]["command"],
                  "trustStatus": "untrusted", "enabled": True} for k, v in expected.items()]
        result = {"data": [{"hooks": hooks}]}
        self.assertEqual(codex.hook_health(result, expected, self.home / ".codex/config.toml")[0], "broken")
        for hook in hooks:
            hook["trustStatus"] = "trusted"
        self.assertEqual(codex.hook_health(result, expected, self.home / ".codex/config.toml")[0], "healthy")

    def test_refresh_uses_scoped_connection_and_revocation_evidence(self):
        from http.server import BaseHTTPRequestHandler, HTTPServer
        from threading import Thread
        state = {"revoked": False, "paths": []}
        binding, fence = self.r["binding_id"], self.r["fence"]
        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass
            def do_GET(self):
                state["paths"].append(self.path)
                self.send_response(401 if state["revoked"] else 200)
                self.end_headers()
                self.wfile.write(json.dumps({"scope": {"binding_id": binding}, "fence": fence}).encode())
        server = HTTPServer(("127.0.0.1", 0), Handler)
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            self.r["credential"]["origin"] = f"http://127.0.0.1:{server.server_port}"
            self.apply()
            report = self.apply(action="refresh")
            self.assertTrue(report["components"]["credential"]["working"])
            state["revoked"] = True
            report = self.apply(action="refresh")
            self.assertFalse(report["components"]["credential"]["working"])
            self.assertEqual(state["paths"], ["/api/memory/v1/controls/capabilities"] * 2)
        finally:
            server.shutdown()
            server.server_close()
            thread.join()

    def test_current_bundle_receipt_matches_embedded_sources(self):
        root = Path(__file__).parent
        import re
        allowlist = root.parents[1] / "crates/tricktic-memory/src/agent_bundle.rs"
        paths = re.findall(r'include_str!\("\.\./\.\./\.\./clients/agent/([^"\n]+)"\)', allowlist.read_text())
        self.assertTrue(paths)
        self.assertEqual(len(paths), len(set(paths)))
        files = {name: (root / name).read_text() for name in paths}
        self.assertEqual(main.revision(files), (root / "installer/bundle-revision.txt").read_text().strip())

    def test_owner_identity_and_private_credential(self):
        r = self.apply()
        self.assertEqual(r["client_home"], str(self.home))
        self.assertEqual(r["client_account"], self.r["home"]["account"])
        self.assertNotIn("rsm_fixture", json.dumps(r))
        self.assertEqual((self.home/main.CONFIG).stat().st_mode & 0o777, 0o600)
        wrong = {**self.r["home"], "path": "/service/home"}
        with self.assertRaises(ValueError):
            self.apply(home=wrong)

    def test_no_acl_widening_and_symlink_escape(self):
        self.home.chmod(0o777)
        with self.assertRaises(ValueError):
            self.apply()
        self.assertEqual(self.home.stat().st_mode & 0o777, 0o777)
        self.home.chmod(0o700)
        (self.home/".config").symlink_to("/tmp")
        with self.assertRaises(ValueError):
            self.apply()

    def test_owner_writable_directories_are_tightened_and_install_continues(self):
        # Ubuntu's umask 002 leaves these behind before the installer first runs.
        folder = self.home / ".config/remote-session"
        folder.mkdir(parents=True)
        for path, mode in [(folder.parent, 0o777), (folder, 0o2775)]:
            path.chmod(mode)
        self.assertEqual(self.apply()["overall_state"], "healthy")
        self.assertEqual(folder.parent.stat().st_mode & 0o7777, 0o755)
        self.assertEqual(folder.stat().st_mode & 0o7777, 0o2755)
        self.assertEqual((self.home / main.CONFIG).stat().st_mode & 0o777, 0o600)

    def test_foreign_or_linked_directories_are_refused_with_their_reason(self):
        folder = self.home / ".config/remote-session"
        folder.mkdir(parents=True)
        folder.chmod(0o775)
        with patch("installer.files.os.getuid", return_value=os.getuid() + 1):
            with self.assertRaisesRegex(ValueError, "^unsafe_owner$"):
                files.checked(self.home, main.CONFIG)
        self.assertEqual(folder.stat().st_mode & 0o777, 0o775)
        folder.rmdir()
        target = self.home / "elsewhere"
        target.mkdir(mode=0o775)
        target.chmod(0o775)
        folder.symlink_to(target)
        with self.assertRaisesRegex(ValueError, "^unsafe_symlink$"):
            self.apply()
        self.assertEqual(target.stat().st_mode & 0o777, 0o775)
        self.assertEqual(list(target.iterdir()), [])
        folder.unlink()
        folder.write_text("")
        with self.assertRaisesRegex(ValueError, "^unsafe_directory$"):
            self.apply()

    def test_refusal_reports_only_listed_reason_codes(self):
        root = Path(__file__).parent / "installer"
        raised = set()
        for name in ("files.py", "main.py", "host.py"):
            raised |= set(re.findall(r'raise ValueError\("([^"]+)"\)', (root / name).read_text()))
        self.assertEqual(raised, main.REASONS)
        self.assertEqual(main.refusal(ValueError("unsafe_directory")), "unsafe_directory")
        for error in (ValueError(str(self.home)), ValueError("unsafe_file", str(self.home)),
                      json.JSONDecodeError("unsafe_file", "rsm_fixture-only", 0),
                      OSError("unsafe_file"), ValueError(["unsafe_file"])):
            self.assertEqual(main.refusal(error), "repair_required")

    def bootstrap(self, files_map):
        root = Path(__file__).parent
        payload = json.dumps({"request": self.r, "files": files_map})
        return subprocess.run([sys.executable, "-I", "-c", (root / "bootstrap.py").read_text()],
                              input=payload, capture_output=True, text=True, timeout=60)

    def test_reason_reaches_the_runner_report_without_private_data(self):
        root = Path(__file__).parent
        sources = {"installer/" + p.name: p.read_text() for p in (root / "installer").glob("*.py")}
        (self.home / ".config").symlink_to(self.home / "elsewhere")
        done = self.bootstrap(sources)
        self.assertEqual(done.returncode, 1)
        self.assertEqual(json.loads(done.stdout), {"error": "unsafe_symlink"})
        self.assertEqual(done.stderr, "")
        # A runner without a loaded installer, or an older bundle, stays generic.
        done = self.bootstrap({"installer/__init__.py": "", "installer/main.py": "def apply(*_):\n    raise ValueError('unsafe_symlink')\n"})
        self.assertEqual((done.returncode, json.loads(done.stdout)), (1, {"error": "repair_required"}))
        done = self.bootstrap({"installer/__init__.py": "", "installer/main.py": "raise ValueError('" + str(self.home) + "')\n"})
        self.assertEqual((done.returncode, json.loads(done.stdout)), (1, {"error": "repair_required"}))

    def test_versioned_bundle_repair_and_preserved_config(self):
        first = self.apply()
        old = (self.home/main.ACTIVE).resolve()
        config = json.loads((self.home/main.CONFIG).read_text())
        config["unrelated"] = {"keep": True}
        config["workspaces"] = {"fixture": {"source_id": "fixture"}}
        (self.home/main.CONFIG).write_text(json.dumps(config))
        self.files["tricktic-mem"] = "fixture v2"
        second = self.apply(action="repair")
        self.assertNotEqual(first["bundle_revision"], second["bundle_revision"])
        self.assertEqual((old/"tricktic-mem").read_text(), "fixture")
        result = json.loads((self.home/main.CONFIG).read_text())
        self.assertEqual(result["unrelated"], {"keep": True})
        self.assertEqual(result["workspaces"], config["workspaces"])

    def test_interrupted_repair_resumes_without_mutating_prior_version(self):
        with patch("installer.main.configure", side_effect=RuntimeError("interruption")):
            with self.assertRaises(RuntimeError):
                main.apply(self.home, self.r, self.files)
        self.assertFalse(json.loads((self.home/main.STATE).read_text())["complete"])
        self.assertEqual(self.apply(action="repair")["overall_state"], "healthy")

    def test_stale_generation_rejected(self):
        self.apply(generation=3)
        with self.assertRaises(ValueError):
            self.apply(generation=2)

    def test_revoke_fences_loaded_client_and_scrubs_spool(self):
        self.apply()
        with patch.dict(os.environ, {"REMOTE_SESSION_MEMORY_CONFIG": str(self.home/main.CONFIG)}):
            client = Client()
        from capture.state import State
        state = State(self.home/".local/state/remote-session/memory-capture")
        with state.locked():
            state.save("fixture", {"marker": "private"})
        state.close()
        from local_sync.state import State as LocalState
        from local_sync.transport import LocalClient
        local_config = self.home/".config/remote-session/local-memory-client.json"
        local_config.write_text((self.home/main.CONFIG).read_text())
        local_config.chmod(0o600)
        with patch.dict(os.environ, {"REMOTE_SESSION_LOCAL_MEMORY_CONFIG": str(local_config)}):
            local_client = LocalClient()
        local_state = LocalState(self.home/".local/state/remote-session/local-memory")
        with local_state.locked():
            for key, binding in [("own", self.r["binding_id"]), ("other", "other-binding")]:
                local_state.db.execute("INSERT INTO local_retries(id,metadata,created,due) VALUES(?,?,0,0)",
                                       (key, json.dumps({"binding_id": binding})))
        local_state.close()
        r = self.apply(action="revoke", generation=2, credential=None)
        self.assertTrue(r["cleanup_complete"])
        with self.assertRaises(ClientError):
            client.assert_current()
        with self.assertRaises(ClientError):
            local_client.assert_current()
        self.assertFalse(local_config.exists())
        local_state = LocalState(self.home/".local/state/remote-session/local-memory")
        self.assertEqual(local_state.db.execute("SELECT id FROM local_retries").fetchall(), [("other",)])
        local_state.close()
        state = State(self.home/".local/state/remote-session/memory-capture")
        self.assertEqual(state.get("fixture"), {})
        state.close()

    def test_revoke_keeps_registrations_a_host_credential_relies_on(self):
        self.apply()
        host = self.home / main.HOST_CONFIG
        host.parent.mkdir(parents=True, mode=0o700, exist_ok=True)
        host.write_text("{}")
        with patch("installer.main.configure") as configure:
            r = main.apply(self.home, {**self.r, "generation": 2, "action": "revoke", "credential": None}, self.files)
        configure.assert_not_called()
        self.assertTrue(r["cleanup_complete"])
        self.assertFalse((self.home / main.CONFIG).exists())

    def test_old_bundle_never_reports_current_controls(self):
        self.apply()
        self.files["tricktic-mem"] = "new current version"
        r = self.apply(action="refresh")
        self.assertEqual(r["components"]["bundle"]["state"], "unsupported")
        self.assertIsNone(r["bundle_revision"])

    def test_claude_preserves_foreign_hooks_options_and_noop_mtime(self):
        (self.home/".claude").mkdir(mode=0o700)
        path = self.home/".claude/settings.json"
        original = {"theme": "dark", "hooks": {"UserPromptSubmit": [
            {"hooks": [{"type": "command", "command": "echo preserved"}]}]}}
        path.write_text(json.dumps(original))
        mcp = self.home/".claude.json"
        mcp.write_text(json.dumps({"projects": {"keep": 1}, "mcpServers": {"other": {"a": 2}}}))
        root = self.home/"bundle"
        native.claude(self.home, root, "add")
        modified = path.stat().st_mtime_ns
        native.claude(self.home, root, "add")
        self.assertEqual(path.stat().st_mtime_ns, modified)
        native.claude(self.home, root, "remove")
        self.assertEqual(json.loads(path.read_text())["theme"], "dark")
        self.assertEqual(json.loads(path.read_text())["hooks"]["UserPromptSubmit"], original["hooks"]["UserPromptSubmit"])
        self.assertEqual(json.loads(mcp.read_text())["projects"], {"keep": 1})

    def test_claude_own_memory_switched_off_and_kept_across_reinstall(self):
        (self.home/".claude").mkdir(mode=0o700)
        path = self.home/".claude/settings.json"
        path.write_text(json.dumps({"theme": "dark", "env": {"KEEP": "1"}, "autoMemoryEnabled": True}))
        root = self.home/"bundle"
        native.claude(self.home, root, "add")
        config = json.loads(path.read_text())
        self.assertIs(config["autoMemoryEnabled"], False)
        self.assertEqual(config["env"], {"KEEP": "1", builtin.CLAUDE_ENV: "1"})
        self.assertEqual(config["theme"], "dark")
        self.assertTrue(native.claude(self.home, root, "status")["registered"])
        stamp = path.stat().st_mtime_ns
        native.claude(self.home, root, "add")
        self.assertEqual(path.stat().st_mtime_ns, stamp)
        # Someone turns it back on: status says so, and a reinstall turns it off again.
        config["env"].pop(builtin.CLAUDE_ENV)
        path.write_text(json.dumps(config))
        self.assertFalse(native.claude(self.home, root, "status")["registered"])
        native.claude(self.home, root, "add")
        self.assertTrue(builtin.claude_switched_off(json.loads(path.read_text())))
        # Uninstalling the client never turns Claude's own memory back on.
        native.claude(self.home, root, "remove")
        self.assertTrue(builtin.claude_switched_off(json.loads(path.read_text())))
        path.write_text(json.dumps({"env": "not an object"}))
        with self.assertRaises(ValueError):
            native.claude(self.home, root, "add")

    def test_codex_memories_pinned_off_and_kept(self):
        root = self.home/"bundle"
        expected = codex.desired_hooks(root, native.SPECS)
        pin = {"keyPath": "features.memories", "value": False, "mergeStrategy": "replace"}
        for features in ({}, {"memories": True, "hooks": True}):
            edits = codex.edits_for({"features": features}, expected, pin_memories=True)
            self.assertIn(pin, edits)
        kept = {"features": {"memories": False}}
        self.assertNotIn(pin, codex.edits_for(kept, expected, pin_memories=True))
        self.assertNotIn(pin, codex.edits_for({}, expected, remove=True, pin_memories=True))
        # A Codex without the feature never gets a key it does not know.
        self.assertNotIn(pin, codex.edits_for({}, expected))

    def fake_cli(self, name, script):
        bin_dir = self.home/".local/bin"
        bin_dir.mkdir(parents=True, exist_ok=True)
        path = bin_dir/name
        path.write_text("#!/bin/sh\n" + script)
        path.chmod(0o755)
        return path

    def test_builtin_memory_states_per_client(self):
        with patch.dict(os.environ, {"PATH": "/nonexistent"}):
            self.assertEqual(builtin.states(self.home), {"claude": "not_installed", "codex": "not_installed"})
            claude = self.fake_cli("claude", "echo '2.1.299 (Claude Code)'\n")
            self.fake_cli("codex", "echo 'hooks  stable  true'; echo 'memories  stable  false'\n")
            (self.home/".claude").mkdir(mode=0o700)
            settings = self.home/".claude/settings.json"
            settings.write_text("{}")
            self.assertEqual(builtin.states(self.home), {"claude": "on", "codex": "off"})
            settings.write_text(json.dumps(builtin.claude_settings({})))
            self.assertEqual(builtin.claude_state(self.home), {"state": "off", "version": "2.1.299"})
            claude.write_text("#!/bin/sh\necho '2.0.1 (Claude Code)'\n")
            self.assertEqual(builtin.claude_state(self.home)["state"], "unknown_version")
            claude.write_text("#!/bin/sh\nexit 1\n")
            self.assertEqual(builtin.claude_state(self.home)["state"], "unknown_version")
            self.fake_cli("codex", "echo 'memories  stable  true'\n")
            self.assertEqual(builtin.codex_state(self.home), {"state": "on"})
            self.fake_cli("codex", "echo 'hooks  stable  true'\n")
            self.assertEqual(builtin.codex_state(self.home), {"state": "unknown_version"})

    def test_muse_held_and_unheld_persistent_flock_preserves_settings(self):
        directory = self.home/".config/muse"
        directory.mkdir(parents=True)
        path = directory/"settings.json"
        path.write_text(json.dumps({"schema_version": 1, "theme": "dark"}))
        lock = directory/".settings.json.lock"
        fd = os.open(lock, os.O_CREAT | os.O_RDWR, 0o600)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.assertTrue(muse.configure(self.home, self.home/"bundle", "add")["error"])
            fcntl.flock(fd, fcntl.LOCK_UN)
            self.assertTrue(lock.exists())
            self.assertTrue(muse.configure(self.home, self.home/"bundle", "add")["registered"])
            stamp = path.stat().st_mtime_ns
            muse.configure(self.home, self.home/"bundle", "add")
            self.assertEqual(path.stat().st_mtime_ns, stamp)
            self.assertEqual(json.loads(path.read_text())["theme"], "dark")
        finally:
            os.close(fd)


if __name__ == "__main__":
    unittest.main()
