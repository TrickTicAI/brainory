#!/usr/bin/env python3
"""Hermetic homes, host receipts and a scoped fake transport; never the Hub."""
import copy
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import uuid
from capture.transport import ClientError
from local_sync import files
from local_sync.client import sync, prepare, apply
from local_sync.state import State, MAX_ENTRIES
from memory_local_sync_hook import event_paths, process


class Fake:
    def __init__(self, roots):
        self.roots = roots
        self.config = {"token": "fixture-only", "binding_id": "fixture-binding", "credential_id": "fixture-credential"}
        self.epochs = [1, 1, 1]
        self.items = {}
        self.calls = []
        self.fail = False
        self.denied = False
        self.reviewed = set()
        self.admissions = {}
        self.previews = {}
        self.current = True

    def assert_current(self):
        if not self.current:
            raise ClientError("credential_changed")

    def request(self, path, body=None, key=None):
        self.assert_current()
        self.calls.append((path, copy.deepcopy(body)))
        if path == "/local-sync/roots":
            return {"roots": self.roots}
        if path == "/local-sync/paths":
            return {"paths": [p for p in self.items if str(Path(p).parent) == next(r["directory"] for r in self.roots if r["id"] == body["root_id"])]}
        if path == "/local-sync/admission":
            status = "policy_denied" if self.denied else "admitted" if body["review"] or body["path"] in self.reviewed else "review_required"
            identity = str(uuid.uuid4())
            admission = {"admission_id": identity, "disposition": status, "policy_epochs": list(self.epochs), "deletion_watermark": 0, "user_opt_in": False}
            self.admissions[identity] = (body["path"], list(self.epochs))
            return admission
        if self.denied:
            raise ClientError("policy_denied")
        actual = body if path == "/local-sync/preview" else body["input"]
        name, epochs = self.admissions[actual["admission_id"]]
        if epochs != self.epochs:
            raise ClientError("policy_changed")
        old = self.items.get(name)
        action = "unchanged" if actual["file"] == old else "archived" if actual["file"] is None else "created" if old is None else "corrected"
        if path == "/local-sync/preview":
            identity = str(uuid.uuid4())
            self.previews[identity] = copy.deepcopy(actual)
            return {"id": identity, "digest": identity, "impact": {"disposition": action}}
        if self.fail:
            raise ClientError("unavailable", True)
        if body["confirmation"] and self.previews[body["confirmation"]["preview_id"]] != actual:
            raise ClientError("review_changed")
        self.items[name] = actual["file"]
        self.reviewed.add(name)
        return {"id": str(uuid.uuid4()), "source_id": str(uuid.uuid4()), "disposition": action}


class LocalTests(unittest.TestCase):
    def setUp(self):
        previous_umask = os.umask(0o077)
        self.addCleanup(os.umask, previous_umask)
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home = Path(self.tmp.name)
        self.directory = self.home/".claude/projects/-fixture-repo/memory"
        self.directory.mkdir(parents=True, mode=0o700)
        self.workspace = self.home/"repository-with-hyphens"
        self.workspace.mkdir()
        self.root = {"id": str(uuid.uuid4()), "directory": str(self.directory), "directory_file_id": files.file_id(self.directory.stat()), "workspace_root": str(self.workspace)}
        self.client = Fake([self.root])
        self.state = State(self.home/"state")
        self.addCleanup(self.state.close)
        self.path = self.directory/"constraints.md"
        self.path.write_text("---\nname: Owner constraints\ndescription: Useful notes\nmetadata:\n  type: project\n---\n# Constraints\nKeep the verified source identity.\n")

    def run_sync(self, **kwargs):
        with self.state.locked():
            return sync(self.client, self.state, cwd=str(self.workspace), **kwargs)

    def review(self):
        return self.run_sync(review=True, confirm=lambda *_: True)

    def test_discovery_dry_run_index_and_user_opt_in(self):
        (self.directory/"MEMORY.md").write_text("Excluded index.")
        (self.directory/"user.md").write_text("---\nmetadata:\n  type: user\n---\nA personal preference.")
        result = self.run_sync(dry_run=True)
        self.assertEqual([r["disposition"] for r in result], ["created", "skip_user"])
        self.assertEqual(self.client.items, {})
        self.assertEqual(files.discover([self.root], directory=str(self.directory)), [self.root])
        self.assertEqual(files.discover([self.root], all_projects=True), [self.root])
        with self.assertRaises(ClientError):
            files.discover([self.root], directory=str(self.directory), all_projects=True)
        result = self.run_sync(review=True, include_user=True, confirm=lambda *_: True)
        self.assertEqual([r["disposition"] for r in result], ["created", "created"])
        self.assertNotIn(str(self.directory/"MEMORY.md"), self.client.items)

    def test_selected_and_all_projects_do_not_cross_bindings(self):
        other = self.home/"other-memory"
        other.mkdir(mode=0o700)
        (other/"other.md").write_text("Second project constraint.")
        other_root = {**self.root, "id": str(uuid.uuid4()), "directory": str(other), "directory_file_id": files.file_id(other.stat()), "workspace_root": str(self.home/"other-project")}
        self.client.roots.append(other_root)
        self.assertEqual(len(self.run_sync(dry_run=True)), 1)
        self.assertEqual(len(self.run_sync(dry_run=True, all_projects=True)), 2)
        # Another host's unavailable root must not block a selected local project.
        self.client.roots.append({**other_root, "id": str(uuid.uuid4()),
                                 "directory": str(self.home/"unavailable-memory")})
        self.assertEqual(len(self.run_sync(dry_run=True)), 1)

    def test_create_edit_unchanged_rename_delete(self):
        self.assertEqual(self.review()[0]["disposition"], "created")
        self.assertEqual(self.run_sync()[0]["disposition"], "unchanged")
        self.path.write_text("Revised constraint.")
        self.assertEqual(self.run_sync()[0]["disposition"], "corrected")
        renamed = self.directory/"renamed.md"
        self.path.rename(renamed)
        result = self.run_sync()
        self.assertEqual([r["disposition"] for r in result], ["archived", "review_required"])
        self.assertEqual(self.run_sync(review=True, confirm=lambda *_: True)[1]["disposition"], "created")

    def test_pause_denies_reads_and_resume_all_requires_review(self):
        self.review()
        self.client.denied = True
        self.client.epochs[0] += 1
        self.path.write_text("Edited while paused.")
        with patch("local_sync.client.read", side_effect=AssertionError("must not open source")):
            self.assertEqual(self.run_sync(all_projects=True)[0]["disposition"], "policy_denied")
        self.client.denied = False
        self.client.epochs[0] += 1
        self.client.reviewed.clear()
        with patch("local_sync.client.read", side_effect=AssertionError("must not backfill")):
            self.assertEqual(self.run_sync(all_projects=True)[0]["disposition"], "review_required")
        self.assertEqual(self.review()[0]["disposition"], "corrected")

    def test_changed_queued_file_is_reread_without_body_or_secret_metadata(self):
        self.review()
        self.client.fail = True
        self.path.write_text("First failed delivery.")
        self.assertEqual(self.run_sync()[0]["disposition"], "queued")
        raw = self.state.db.execute("SELECT metadata FROM local_retries").fetchone()[0]
        self.assertNotIn("failed delivery", raw)
        self.assertNotIn(self.client.config["token"], raw)
        self.path.write_text("Current changed content.")
        self.client.fail = False
        with self.state.locked():
            self.assertEqual(self.state.drain(self.client, [self.root]), 1)
        self.assertEqual(self.client.items[str(self.path)]["content"], "Current changed content.")
        self.assertEqual(self.state.status()["queued"], 0)

    def test_retry_pause_secret_symlink_and_cross_host_cannot_substitute(self):
        self.review()
        for change in ["pause", "secret", "symlink", "host", "credential", "scope"]:
            if self.path.is_symlink():
                self.path.unlink()
            self.path.write_text("A permitted pending edit.")
            self.client.denied = False
            self.client.fail = True
            self.client.reviewed.add(str(self.path))
            self.run_sync()
            self.client.fail = False
            if change == "pause":
                self.client.epochs[0] += 1
            elif change == "secret":
                self.path.write_text("Late credential: "+"ghp_"+"AbCdEfGhIjKlMnOpQrStUvWxYz0123456789")
            elif change == "symlink":
                self.path.unlink(); self.path.symlink_to(self.home/"outside.md")
            elif change == "credential":
                self.client.config["credential_id"] = "different"
            elif change == "scope":
                self.client.config["binding_id"] = "different"
            with patch("local_sync.state.host_guard", return_value="different-host") if change == "host" else patch("local_sync.state.MAX_AGE", 7*86400):
                with self.state.locked():
                    self.assertEqual(self.state.drain(self.client, [self.root]), 0)
            self.assertEqual(self.state.status()["queued"], 0)

    def test_symlink_escape_wrong_owner_reused_directory_and_frontmatter_secret(self):
        alias = self.directory/"alias.md"
        alias.symlink_to(self.path)
        with self.assertRaises(ClientError):
            files.read(self.root, alias)
        with patch("local_sync.files.os.getuid", return_value=os.getuid()+1):
            with self.assertRaises(ClientError):
                files.read(self.root, self.path)
        old = self.directory.with_name("old")
        self.directory.rename(old);self.directory.mkdir(mode=0o700)
        self.path.write_text("Reused path.")
        with self.assertRaises(ClientError):
            files.read(self.root, self.path)
        self.root["directory_file_id"] = files.file_id(self.directory.stat())
        self.path.write_text("---\nignored: "+"ghp_"+"AbCdEfGhIjKlMnOpQrStUvWxYz0123456789\n---\nSafe body.")
        with self.assertRaises(ClientError):
            files.read(self.root, self.path)

    def test_review_rereads_after_confirmation_and_decline_does_not_write(self):
        self.assertEqual(self.run_sync(review=True, confirm=lambda *_: False)[0]["disposition"], "not_confirmed")
        self.assertFalse(self.client.items)
        def edit(*_):
            self.path.write_text("Changed after owner preview.")
            return True
        self.assertEqual(self.run_sync(review=True, confirm=edit)[0]["disposition"], "source_changed")
        self.assertFalse(self.client.items)

    def test_hook_paths_and_internal_marker_are_silent(self):
        payload = {"hook_event_name": "PostToolUse", "tool_name": "Edit", "cwd": str(self.directory), "tool_input": {"file_path": "constraints.md"}}
        self.assertEqual(event_paths(payload), [str(self.path)])
        self.review()
        self.path.write_text("Hook current edit.")
        with self.state.locked():
            process(payload, self.client, self.state)
        self.assertEqual(self.client.items[str(self.path)]["content"], "Hook current edit.")
        for marker in ["METRIX_INTERNAL_EXECUTION", "REMOTE_SESSION_INTERNAL_EXECUTION"]:
            process_result = subprocess.run([sys.executable, str(Path(__file__).parent/"memory_local_sync_hook.py")], input=json.dumps(payload), text=True, capture_output=True, env={**os.environ, marker: "1"})
            self.assertEqual((process_result.returncode, process_result.stdout, process_result.stderr), (0, "", ""))

    def test_retry_bounds_age_attempts_and_private_state(self):
        self.review()
        body, (guard, admission) = prepare(self.client, self.root, str(self.path))
        with self.state.locked():
            for i in range(MAX_ENTRIES):
                self.state.enqueue(self.client, self.root, str(self.directory/f"{i}.md"), guard, admission)
            with self.assertRaises(ClientError):
                self.state.enqueue(self.client, self.root, str(self.path), guard, admission)
            self.state.db.execute("UPDATE local_retries SET created=0")
            self.assertEqual(self.state.drain(self.client, [self.root]), 0)
        self.assertEqual((self.home/"state/state.sqlite3").stat().st_mode & 0o777, 0o600)

    def test_complete_controls_and_universal_newline_hash_match_source(self):
        import hashlib
        raw="---\r\nname: \"Quoted \\\"title\\\"\"\r\nmetadata:\r\n  type: custom\r\n---\r\nNUL=\x00 unit=\x1f delete=\x7f vertical=\x0b done\r\n"
        parsed=files.parse(raw,"notes.md")
        self.assertEqual(parsed["content"],r"NUL=\u0000 unit=\u001f delete=\u007f vertical=\u000b done")
        self.assertEqual(parsed["title"], 'Quoted "title"')
        self.assertEqual(parsed["memory_type"],"custom")
        self.assertEqual(parsed["source_sha256"],hashlib.sha256(raw.replace("\r\n","\n").encode()).hexdigest())

    def test_reappeared_deletion_and_expired_retry_are_reviewed(self):
        self.review();self.path.unlink()
        body,(guard,admission)=prepare(self.client,self.root,str(self.path))
        self.state.enqueue(self.client,self.root,str(self.path),guard,admission)
        self.path.write_text("A different file reused the deleted path.")
        with self.state.locked():
            self.assertEqual(self.state.drain(self.client,[self.root]),0)
        self.assertEqual(self.state.status()["queued"],0)
        body,(guard,admission)=prepare(self.client,self.root,str(self.path))
        self.state.enqueue(self.client,self.root,str(self.path),guard,admission)
        self.client.fail=True
        with self.state.locked():
            self.state.db.execute("UPDATE local_retries SET attempts=7")
            self.assertEqual(self.state.drain(self.client,[self.root]),0)
        self.assertEqual(self.state.status()["queued"],0)


class HostModeTests(unittest.TestCase):
    """EX-15: folder-to-scope mapping, permission tightening, the read-only
    Metrix queue step and per-scope retries, in a temporary home."""

    def setUp(self):
        from local_sync import host
        self.host = host
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home = Path(self.tmp.name).resolve()
        patcher = patch.dict(os.environ, {"HOME": str(self.home), "TRICKTIC_MEMORY_CLAUDE_PROJECTS": str(self.home/".claude/projects"),
                                          "REMOTE_SESSION_LOCAL_MEMORY_CONFIG": str(self.home/"ade-local.json"),
                                          "TRICKTIC_MEMORY_HOST_CONFIG": str(self.home/"host.json"),
                                          "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1"})
        patcher.start()
        self.addCleanup(patcher.stop)

    def folder(self, *parts):
        path = self.home.joinpath(*parts)
        path.mkdir(parents=True, exist_ok=True)
        memory = self.home/".claude/projects"/re.sub(r"[^A-Za-z0-9]", "-", str(path))/"memory"
        memory.mkdir(parents=True, exist_ok=True)
        return path, memory

    def test_folders_map_to_project_global_or_nothing(self):
        repo, repo_memory = self.folder("dev", "my-repo.v2")
        subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
        subprocess.run(["git", "remote", "add", "origin", "https://example.invalid/o/Shared-Name.git"], cwd=repo, check=True)
        plain, plain_memory = self.folder("notes")
        removed = self.home/".claude/projects/-gone-folder-x/memory"
        removed.mkdir(parents=True)
        self.assertEqual(self.host.decode_slug(repo_memory.parent.name), repo)
        self.assertEqual(self.host.scope_of(repo_memory), ("project:shared-name", repo))
        self.assertEqual(self.host.scope_of(plain_memory), ("global_user", plain))
        self.assertEqual(self.host.scope_of(removed), (None, None))
        self.assertEqual(self.host.memory_directory(repo_memory/"a.md"), repo_memory)
        for other in [repo_memory/"MEMORY.md", repo_memory/"a.txt", repo/"a.md", self.home/".claude/projects/x/a.md"]:
            self.assertIsNone(self.host.memory_directory(other))
        self.assertEqual(self.host.directories(cwd=str(repo)), [repo_memory])
        self.assertEqual(self.host.directories(str(plain_memory)), [plain_memory])
        self.assertEqual(len(self.host.directories(all_projects=True)), 3)
        with self.assertRaises(ClientError):
            self.host.directories(cwd=str(self.home))

    def test_host_mode_only_without_ade_local_memory_credential(self):
        config = self.home/"host.json"
        fd = os.open(config, os.O_WRONLY | os.O_CREAT, 0o600)
        with os.fdopen(fd, "w") as f:
            json.dump({"version": 1, "url": "http://127.0.0.1:1", "token": "memhost_x", "expires_at": 4102444800}, f)
        self.assertTrue(self.host.available())
        (self.home/"ade-local.json").write_text("{}")
        self.assertFalse(self.host.available())

    def test_tighten_drops_group_write_only_for_owned_files(self):
        _, memory = self.folder("notes")
        path = memory/"a.md"
        path.write_text("x")
        os.chmod(memory, 0o775)
        os.chmod(path, 0o664)
        self.host.tighten(memory)
        self.host.tighten(memory, "a.md")
        self.host.tighten(memory, "missing.md")
        self.assertEqual((memory.stat().st_mode & 0o777, path.stat().st_mode & 0o777), (0o755, 0o644))
        link = memory/"link.md"
        link.symlink_to(path)
        with self.assertRaises(OSError):
            self.host.tighten(memory, "link.md")

    def test_metrix_queue_is_read_only_and_bounded_to_memory_files(self):
        _, memory = self.folder("notes")
        queue = self.home/"queue"
        queue.mkdir()
        named = [str(memory/"a.md"), str(memory/"a.md"), str(memory/"MEMORY.md"), "/etc/passwd", "relative.md"]
        for i, path in enumerate(named):
            (queue/f"{i}.json").write_text(json.dumps({"version": 1, "handoff": {"local_memory_path": path}}))
        (queue/"bad.json").write_text("{")
        (queue/"v2.json").write_text(json.dumps({"version": 2, "handoff": {"local_memory_path": str(memory/"b.md")}}))
        before = {p.name: (p.read_bytes(), p.stat().st_mtime_ns) for p in queue.iterdir()}
        paths, skipped = self.host.metrix_queue(str(queue))
        self.assertEqual((paths, skipped), ([str(memory/"a.md")], 5))
        self.assertEqual(before, {p.name: (p.read_bytes(), p.stat().st_mtime_ns) for p in queue.iterdir()})

    def import_fixture(self):
        """A memory folder for a repository whose AGENTS.md already says one
        of the notes, and a stand-in service that skips that note when the
        import sends instruction fingerprints."""
        from host.instructions import fingerprint
        repo, memory = self.folder("dev", "repo")
        (repo/"AGENTS.md").write_text("# Rules\n\nAlways run the validator before opening a pull request.\n")
        os.chmod(memory, 0o700)
        for name, text in (("validator.md", "Always run the validator before opening a pull request."),
                           ("ports.md", "The staging service listens on port 8443.")):
            (memory/name).write_text(text)
            os.chmod(memory/name, 0o600)
        (memory/"MEMORY.md").write_text("- index")
        root = {"id": str(uuid.uuid4()), "directory": str(memory), "directory_file_id": files.file_id(memory.stat()),
                "workspace_root": str(repo)}
        service = Fake([root])
        service.reviewed.update(str(memory/name) for name in ("validator.md", "ports.md"))
        service.dedupes = []
        plain = service.request

        def request(path, body=None, key=None):
            dedupe = body.get("input", {}).get("dedupe") if path == "/local-sync/apply" else None
            if dedupe is not None:
                service.dedupes.append(dedupe)
                file = body["input"]["file"]
                if file and fingerprint(file["content"]) in dedupe["instruction_fingerprints"]:
                    return {"id": str(uuid.uuid4()), "source_id": str(uuid.uuid4()), "disposition": "instruction_duplicate"}
            return plain(path, body, key)
        service.request = request
        state = State(self.home/"state")
        self.addCleanup(state.close)
        target = patch.object(self.host.Session, "target", lambda _, d: (service, root, "project:repo"))
        scope = patch.object(self.host, "scope_of", lambda d: ("project:repo", repo))
        target.start(), scope.start()
        self.addCleanup(target.stop)
        self.addCleanup(scope.stop)
        return memory, service, state

    def run_import(self, memory, state, **kwargs):
        with state.locked():
            results, folders = self.host.import_directories([memory], state, **kwargs)
        return {Path(r["path"]).name: r["disposition"] for r in results}, folders

    def test_final_import_skips_instruction_duplicates_and_is_idempotent(self):
        memory, service, state = self.import_fixture()
        before = {p.name: p.read_bytes() for p in memory.iterdir()}
        dry, folders = self.run_import(memory, state, dry_run=True)
        self.assertEqual(dry, {"ports.md": "would_sync", "validator.md": "would_sync"})
        self.assertFalse(folders[0]["imported"])
        first, folders = self.run_import(memory, state)
        self.assertEqual(first, {"ports.md": "created", "validator.md": "instruction_duplicate"})
        self.assertTrue(folders[0]["imported"])
        self.assertTrue(service.dedupes and all(len(d["instruction_fingerprints"]) > 0 for d in service.dedupes))
        saved = dict(service.items)
        again, folders = self.run_import(memory, state)
        self.assertEqual(again, {"ports.md": "unchanged", "validator.md": "instruction_duplicate"})
        self.assertEqual(service.items, saved)
        self.assertTrue(folders[0]["imported"])
        # Nothing on disk changes: the notes stay where Claude wrote them.
        self.assertEqual(before, {p.name: p.read_bytes() for p in memory.iterdir()})
        with state.locked():
            self.assertTrue(state.imported(memory))
            self.assertEqual(state.status()["imported_folders"], 1)

    def test_import_with_work_left_keeps_the_folder_live(self):
        memory, service, state = self.import_fixture()
        service.fail = True
        first, folders = self.run_import(memory, state)
        self.assertEqual(first["ports.md"], "retry_later")
        self.assertFalse(folders[0]["imported"])
        with state.locked():
            self.assertFalse(state.imported(memory))
            self.assertEqual(state.status()["queued"], 0)
        service.fail = False
        _, folders = self.run_import(memory, state)
        self.assertTrue(folders[0]["imported"])

    def test_imported_folder_is_no_longer_synced_by_the_hook(self):
        import memory_local_sync_hook as hook
        memory, service, state = self.import_fixture()
        self.run_import(memory, state)
        calls = len(service.calls)
        payload = {"hook_event_name": "PostToolUse", "tool_name": "Write", "tool_input": {"file_path": str(memory/"ports.md")}}
        with patch.object(self.host, "state", lambda: State(self.home/"state")):
            hook.process_host(payload)
        self.assertEqual(len(service.calls), calls)
        # A replaced folder is a new one: live again until it is imported.
        os.rename(memory, memory.with_name("old-memory"))
        memory.mkdir(mode=0o700)
        with state.locked():
            self.assertFalse(state.imported(memory))

    def test_host_retries_wait_for_their_own_scope(self):
        directory = self.home/"memory"
        directory.mkdir(mode=0o700)
        path = directory/"a.md"
        path.write_text("Pending fact.")
        os.chmod(path, 0o600)
        root = {"id": str(uuid.uuid4()), "directory": str(directory), "directory_file_id": files.file_id(directory.stat()), "workspace_root": str(self.home)}
        project, other = Fake([root]), Fake([root])
        project.multi_scope = other.multi_scope = True
        other.config = dict(other.config, binding_id="other-binding")
        project.reviewed.add(str(path))
        state = State(self.home/"state")
        self.addCleanup(state.close)
        body, (guard, admission) = prepare(project, root, str(path))
        with state.locked():
            state.enqueue(project, root, str(path), guard, admission)
            self.assertEqual(state.drain(other, [root]), 0)
            self.assertEqual(state.status()["queued"], 1)
            self.assertEqual(state.drain(project, [root]), 1)
        self.assertEqual(state.status()["queued"], 0)


if __name__ == "__main__":
    unittest.main()
