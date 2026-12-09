"""TrickTic names: a fresh install shows only them; an install made under the
earlier Metrix names moves across on its next upgrade and keeps working.

Temporary homes and fixture configurations only; no agent or service runs.
"""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
from unittest.mock import patch
import uuid

from installer import agents, codex, host, main, muse, native

AGENT_FILES = (".claude.json", ".claude/settings.json", ".claude/CLAUDE.md", ".codex/AGENTS.md",
               ".grok/config.toml", ".grok/AGENTS.md", ".gemini/settings.json", ".gemini/GEMINI.md",
               ".gemini/config/hooks.json", ".gemini/config/mcp_config.json", ".config/muse/settings.json")


def bundle_files():
    source = (Path(__file__).resolve().parents[2] / "crates/tricktic-memory/src/agent_bundle.rs").read_text()
    names = re.findall(r'"([^"]+)",\s*include_str!\("\.\./\.\./\.\./clients/agent/([^"]+)"\)', source)
    return {name: (Path(__file__).parent / path).read_text() for name, path in names}


class Names(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home = Path(self.tmp.name).resolve()
        empty = self.home / "no-agents-bin"
        empty.mkdir()
        # Never run a native Codex; never touch the real home.
        patcher = patch.dict(os.environ, {"HOME": str(self.home), "PATH": str(empty)})
        patcher.start()
        self.addCleanup(patcher.stop)
        for d in (".claude", ".codex", ".grok", ".gemini", ".gemini/antigravity-cli", ".gemini/config",
                  ".config", ".config/muse", ".local", ".local/bin", ".local/share", ".local/state"):
            (self.home / d).mkdir(mode=0o700)
        (self.home / ".gemini/settings.json").write_text(json.dumps({"theme": "keep"}))
        self.files = bundle_files()

    def install(self):
        credential = {"token": "memhost_fixture", "credential_id": str(uuid.uuid4()),
                      "expires_at": int(time.time()) + 3600}
        return host.install(self.home, self.files, credential, "https://memory.example")

    def read(self, relative):
        return json.loads((self.home / relative).read_text())

    def snapshot(self):
        return {r: (self.home / r).read_bytes() for r in AGENT_FILES if (self.home / r).exists()} | {
            "bin": sorted((p.name, os.readlink(p)) for p in (self.home / ".local/bin").iterdir())}

    def run_command(self, name, *args):
        return subprocess.run([sys.executable, str(self.home / ".local/bin" / name), *args], capture_output=True,
                              text=True, env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}, timeout=60)

    def assert_registered(self, root):
        """One memory server per agent, under the new name, pointing at root."""
        script = [str(root / "tricktic_memory_mcp.py")]
        claude = self.read(".claude.json")["mcpServers"]
        gemini = self.read(".gemini/settings.json")["mcpServers"]
        agy = self.read(".gemini/config/mcp_config.json")["mcpServers"]
        muse_servers = self.read(".config/muse/settings.json")["mcpServers"]
        grok = tomllib.loads((self.home / ".grok/config.toml").read_text())["mcp_servers"]
        for servers in (claude, gemini, agy, muse_servers, grok):
            self.assertEqual(servers["tricktic-memory"]["args"], script)
            self.assertNotIn("metrix-memory", servers)
        self.assertEqual(agy["tricktic-memory"]["env"]["TRICKTIC_MEMORY_CLIENT_AGENT"], "agy")
        self.assertEqual(muse_servers["tricktic-memory"]["env"]["TRICKTIC_MEMORY_CLIENT_AGENT"], "muse")
        for env in (agy["tricktic-memory"]["env"], muse_servers["tricktic-memory"]["env"]):
            self.assertFalse([k for k in env if k.startswith("METRIX_")])

    def test_fresh_install_shows_only_tricktic_names(self):
        report = self.install()
        self.assertEqual(report["overall_state"], "healthy")  # Codex is absent here: unsupported.
        self.assertEqual({k: v["state"] for k, v in report["components"].items() if k != "codex"},
                         {"claude": "healthy", "muse": "healthy", "agy": "healthy",
                          "instructions": "healthy", "agents": "healthy"})
        active = self.home / ".local/share/tricktic-memory/memory-client"
        self.assertEqual(active.resolve().name, report["bundle_revision"])
        self.assertFalse((self.home / ".local/share/metrix").exists())
        self.assertEqual(sorted(p.name for p in (self.home / ".local/bin").iterdir()), ["tricktic-mem"])
        self.assertEqual(os.readlink(self.home / ".local/bin/tricktic-mem"), str(active / "tricktic-mem"))
        self.assert_registered(active)
        for relative in AGENT_FILES:
            if (self.home / relative).exists():
                self.assertNotIn("metrix", (self.home / relative).read_text().lower(), relative)
        claude_md = (self.home / ".claude/CLAUDE.md").read_text()
        self.assertIn("`tricktic-mem recall", claude_md)
        self.assertNotIn(agents.TRANSITION, claude_md)
        result = self.run_command("tricktic-mem", "--help")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("usage: tricktic-mem", result.stdout)
        self.assertNotIn("metrix", result.stdout.lower())

    def test_repeated_installs_change_nothing(self):
        self.install()
        before = self.snapshot()
        self.install()
        self.assertEqual(self.snapshot(), before)

    def earlier_install(self):
        """The layout an install made under the Metrix names left behind."""
        old = self.home / ".local/share/remote-session/memory-versions" / ("0" * 64)
        old.mkdir(parents=True)
        (old / "metrix-mem").write_text("old")
        (self.home / ".local/share/metrix").mkdir(mode=0o700)
        legacy = self.home / ".local/share/metrix/memory-client"
        legacy.symlink_to(old)
        (self.home / ".local/bin/metrix-mem").symlink_to(legacy / "metrix-mem")
        server = {"command": "python3", "args": [str(legacy / "metrix_memory_mcp.py")]}
        (self.home / ".claude.json").write_text(json.dumps({"mcpServers": {
            "metrix-memory": {**server, "type": "stdio", "env": {"OWNER": "keep"}}, "other": {"command": "keep"}}}))
        (self.home / ".gemini/settings.json").write_text(json.dumps({"theme": "keep", "mcpServers": {"metrix-memory": server}}))
        (self.home / ".gemini/config/mcp_config.json").write_text(json.dumps({"mcpServers": {"metrix-memory": {
            **server, "env": {"HOME": str(self.home), "METRIX_MEMORY_CLIENT_AGENT": "agy", "METRIX_MEMORY_CLIENT_LABEL": "mcp"}}}}))
        (self.home / ".config/muse/settings.json").write_text(json.dumps({"schema_version": 1, "mcpServers": {"metrix-memory": {
            **server, "type": "stdio", "enabled": True, "env": {"METRIX_MEMORY_CLIENT_AGENT": "muse", "OWNER": "keep"}}}}))
        (self.home / ".grok/config.toml").write_text(
            '[ui]\nyolo = false\n\n# >>> tricktic-memory (managed) >>>\n[mcp_servers.metrix-memory]\n'
            f'command = "python3"\nargs = ["{legacy}/metrix_memory_mcp.py"]\n# <<< tricktic-memory (managed) <<<\n')
        old_section = agents.BEGIN + "\nUse the `metrix-mem` command.\n" + agents.END + "\n"
        (self.home / ".claude/CLAUDE.md").write_text("# Mine\n\n" + old_section)
        return legacy

    def test_upgrade_moves_every_agent_to_the_new_names(self):
        legacy = self.earlier_install()
        report = self.install()
        # Registrations keep naming the path the owner's agents already trust.
        self.assertEqual(legacy.resolve().name, report["bundle_revision"])
        active = self.home / ".local/share/tricktic-memory/memory-client"
        self.assertEqual(active.resolve(), legacy.resolve())
        self.assert_registered(legacy)
        self.assertEqual(self.read(".claude.json")["mcpServers"]["tricktic-memory"]["env"], {"OWNER": "keep"})
        self.assertEqual(self.read(".claude.json")["mcpServers"]["other"], {"command": "keep"})
        self.assertEqual(self.read(".config/muse/settings.json")["mcpServers"]["tricktic-memory"]["env"]["OWNER"], "keep")
        self.assertIn("yolo = false", (self.home / ".grok/config.toml").read_text())
        # The old command name is an alias of the new command.
        for name in ("tricktic-mem", "metrix-mem"):
            self.assertEqual(os.readlink(self.home / ".local/bin" / name), str(active / "tricktic-mem"))
            result = self.run_command(name, "--help")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("usage: tricktic-mem", result.stdout)
        # Rules name both while the old name is in use, in one section.
        claude_md = (self.home / ".claude/CLAUDE.md").read_text()
        self.assertEqual(claude_md.count(agents.BEGIN), 1)
        self.assertIn("# Mine", claude_md)
        self.assertIn("`tricktic-mem recall", claude_md)
        self.assertIn(agents.TRANSITION, claude_md)
        self.assertEqual(agents.instructions(self.home, "status"), {a: "healthy" for a in ("claude", "codex", "grok", "gemini")})
        before = self.snapshot()
        self.install()
        self.assertEqual(self.snapshot(), before)

    def test_refresh_and_status_find_an_upgraded_install(self):
        legacy = self.earlier_install()
        self.assertEqual(main.active_root(self.home), legacy)
        self.install()
        self.assertEqual(main.active_root(self.home), legacy)
        self.assertTrue(native.claude(self.home, legacy, "status")["registered"])

    def test_another_clients_copy_at_the_old_path_is_refused(self):
        (self.home / ".local/share/metrix/memory-client").mkdir(parents=True)
        with self.assertRaises(ValueError) as caught:
            self.install()
        self.assertEqual(str(caught.exception), "unmanaged_install")
        self.assertFalse((self.home / ".local/bin/tricktic-mem").exists())

    def test_unrelated_old_command_is_left_alone(self):
        (self.home / ".local/bin/metrix-mem").symlink_to("/opt/elsewhere/metrix-mem")
        self.install()
        self.assertEqual(os.readlink(self.home / ".local/bin/metrix-mem"), "/opt/elsewhere/metrix-mem")
        self.assertNotIn(agents.TRANSITION, (self.home / ".claude/CLAUDE.md").read_text())

    def test_codex_entry_is_renamed_keeping_owner_options(self):
        root = self.home / "bundle"
        expected = codex.desired_hooks(root, native.SPECS)
        config = {"mcp_servers": {"metrix-memory": {"command": "python3", "args": ["/old/metrix_memory_mcp.py"],
                                                    "env": {"OWNER": "keep"}}, "other": {"command": "keep"}}}
        edits = codex.edits_for(config, expected)
        servers = next(e["value"] for e in edits if e["keyPath"] == "mcp_servers")
        self.assertEqual(servers, {"other": {"command": "keep"}, "tricktic-memory": {
            "command": "python3", "args": [str(root / "tricktic_memory_mcp.py")], "env": {"OWNER": "keep"},
            "tool_timeout_sec": 90}})
        again = {"mcp_servers": servers, "hooks": {e["keyPath"].split(".", 1)[1]: e["value"]
                                                   for e in edits if e["keyPath"].startswith("hooks.")}}
        self.assertEqual(codex.edits_for(again, expected), [])
        removed = next(e["value"] for e in codex.edits_for(config, expected, remove=True) if e["keyPath"] == "mcp_servers")
        self.assertEqual(removed, {"other": {"command": "keep"}})

    def test_muse_entry_is_renamed_and_status_reads_the_new_name(self):
        root = self.home / "bundle"
        settings = {"schema_version": 1, "mcpServers": {"metrix-memory": {"command": "python3", "enabled": False}}}
        updated = muse.desired(settings, root, "add")
        self.assertEqual(list(updated["mcpServers"]), ["tricktic-memory"])
        self.assertIs(updated["mcpServers"]["tricktic-memory"]["enabled"], False)  # The owner's choice stands.
        self.assertEqual(muse.inspect(updated, root), (True, False))
        self.assertEqual(muse.desired(updated, root, "remove")["mcpServers"], {})


class EnvironmentNames(unittest.TestCase):
    def test_new_names_first_then_the_earlier_ones(self):
        from host import client
        from capture.transport import internal_execution
        clean = {k: v for k, v in os.environ.items()
                 if not k.startswith(("TRICKTIC_MEMORY_", "METRIX_", "CODEX_THREAD_ID", "REMOTE_SESSION_INTERNAL"))}
        with patch.dict(os.environ, {**clean, "METRIX_MEMORY_CLIENT_AGENT": "muse", "METRIX_MEMORY_SESSION_ID": "s-old"}, clear=True):
            self.assertEqual(client.agent_name(), "muse")
            self.assertEqual(client.caller_session(), ("muse", "s-old"))
        with patch.dict(os.environ, {**clean, "TRICKTIC_MEMORY_CLIENT_AGENT": "agy", "METRIX_MEMORY_CLIENT_AGENT": "muse",
                                     "TRICKTIC_MEMORY_SESSION_ID": "s-new", "METRIX_MEMORY_SESSION_ID": "s-old"}, clear=True):
            self.assertEqual(client.agent_name(), "agy")
            self.assertEqual(client.caller_session(), ("agy", "s-new"))
        for name in ("TRICKTIC_MEMORY_INTERNAL_EXECUTION", "METRIX_INTERNAL_EXECUTION"):
            with patch.dict(os.environ, {**clean, name: "1"}, clear=True):
                self.assertTrue(internal_execution())
        with patch.dict(os.environ, clean, clear=True):
            self.assertFalse(internal_execution())


if __name__ == "__main__":
    unittest.main()
