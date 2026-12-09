"""EX-15: local memory-file sync through the host credential.

Used when the home has no ADE local-memory credential. The owner authorizes
the host credential for local sync on the service host; until then every
request is refused. Each Claude memory directory (`~/.claude/projects/<slug>/
memory`) syncs into the project its folder belongs to (the checkout's origin,
as host saves use), or into global memory for a folder outside any repository.
A folder that no longer exists, or a repository without project memory, is
skipped rather than guessed. Files keep the same whole-file gates as the ADE
path; owner review stays with an owner client.
"""
from __future__ import annotations
import json
import os
from pathlib import Path
import re
import stat
from capture.transport import ClientError
from host.client import GLOBAL, HostClient, detect_project, load_config
from .client import prepare, apply
from .files import file_id
from .state import State

METRIX_QUEUE = ".local/state/metrix/memory-capture/local-memory/queue"
# Outcomes after which a file needs nothing more from the import: synced,
# skipped as a duplicate, or refused for a reason a retry cannot change.
SETTLED = {"created", "corrected", "unchanged", "archived", "duplicate", "instruction_duplicate",
           "skip_user", "secret_prohibited", "unsafe_file", "unsafe_path", "invalid_memory", "invalid_utf8"}


def projects_root():
    return Path(os.environ.get("TRICKTIC_MEMORY_CLAUDE_PROJECTS",
                               str(Path.home()/".claude/projects")))


def state():
    return State(os.environ.get("TRICKTIC_MEMORY_LOCAL_SYNC_STATE",
                                str(Path.home()/".local/state/tricktic-memory/local-memory")))


def available():
    """Host mode: no ADE local-memory credential, and a host credential."""
    ade = Path(os.environ.get("REMOTE_SESSION_LOCAL_MEMORY_CONFIG",
                              str(Path.home()/".config/remote-session/local-memory-client.json")))
    if ade.exists() or ade.is_symlink():
        return False
    try:
        load_config()
        return True
    except (ClientError, OSError, ValueError):
        return False


def memory_directory(path):
    """The Claude memory directory a local memory file lives in, or None."""
    path = Path(path)
    if path.suffix.lower() != ".md" or path.name.upper() == "MEMORY.MD":
        return None
    directory = path.parent
    if directory.name != "memory" or directory.parent.parent != projects_root():
        return None
    return directory


def decode_slug(slug):
    """Claude's folder name for a project (every character other than a letter
    or digit becomes `-`), back to the folder. Hyphens inside names make plain
    replacement ambiguous, so only existing folders match."""
    remaining = slug.lstrip("-")
    if not remaining:
        return Path("/")

    def walk(parent, suffix, depth):
        if depth > 24:
            return None
        try:
            children = sorted((c for c in parent.iterdir() if c.is_dir() and not c.is_symlink()),
                              key=lambda c: (-len(c.name), c.name))
        except OSError:
            return None
        for child in children:
            name = re.sub(r"[^A-Za-z0-9]", "-", child.name)
            if suffix == name:
                return child
            if suffix.startswith(name + "-"):
                found = walk(child, suffix[len(name)+1:], depth+1)
                if found is not None:
                    return found
        return None
    return walk(Path("/"), remaining, 0)


def scope_of(directory):
    """(scope, workspace) for a memory directory, or (None, None) if unmapped."""
    workspace = decode_slug(Path(directory).parent.name)
    if workspace is None:
        return None, None
    project = detect_project(workspace)
    if project:
        return "project:" + project, workspace
    # A folder that is not a checkout belongs to global memory; a checkout
    # whose project cannot be named never falls back to it.
    if (workspace/".git").exists():
        return None, None
    return GLOBAL, workspace


def tighten(directory, name=None):
    """Drop group/other write from an owned memory directory or file, which
    Claude Code creates under the account's umask. The read guards still
    refuse anything not owned, linked or replaced."""
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        target = fd
        if name is not None:
            try:
                target = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
            except FileNotFoundError:
                return
        try:
            info = os.fstat(target)
            if info.st_uid == os.getuid() and (stat.S_ISDIR(info.st_mode) or stat.S_ISREG(info.st_mode)) and info.st_mode & 0o022:
                os.fchmod(target, stat.S_IMODE(info.st_mode) & ~0o022)
        finally:
            if target != fd:
                os.close(target)
    finally:
        os.close(fd)


class LocalHostClient(HostClient):
    """The host credential's local-sync operations for one scope."""

    multi_scope = True

    def __init__(self, scope, config=None):
        super().__init__(scope, config)
        self.config = dict(self.config, binding_id=self.binding()["binding_id"])

    def request(self, path, body=None, key=None):
        if path.startswith("/local-sync/"):
            path = "/host" + path
        return super().request(path, body, key)

    def root(self, directory, workspace):
        directory = Path(directory)
        tighten(directory)
        current = file_id(os.stat(directory, follow_symlinks=False))
        for root in self.request("/local-sync/roots")["roots"]:
            if (root["directory"] == str(directory) and root["workspace_root"] == str(workspace)
                    and root["directory_file_id"] == current):
                return root
        return self.request("/local-sync/roots", {"directory": str(directory), "workspace_root": str(workspace),
                                                  "directory_file_id": current})["root"]


class Session:
    """One client and root per memory directory, for one hook or command."""

    def __init__(self, config=None):
        self.config = config
        self.clients = {}
        self.roots = {}

    def target(self, directory):
        directory = Path(directory)
        if directory not in self.roots:
            scope, workspace = scope_of(directory)
            if scope is None:
                raise ClientError("unmapped_project")
            if scope not in self.clients:
                self.clients[scope] = LocalHostClient(scope, self.config)
            client = self.clients[scope]
            self.roots[directory] = (client, client.root(directory, workspace), scope)
        return self.roots[directory]

    def sync(self, path, store, dry_run=False, dedupe=None):
        """One file (or its deletion): its disposition and scope. With
        `dedupe` (the import) the service skips a note that repeats a memory
        or a loaded instruction, and a retryable failure is left for the next
        import run instead of a retry without that check."""
        directory = memory_directory(path)
        if directory is None:
            raise ClientError("not_local_memory")
        if dry_run:
            scope, _ = scope_of(directory)
            if scope is None:
                raise ClientError("unmapped_project")
            return {"disposition": "would_sync", "scope": scope}
        client, root, scope = self.target(directory)
        tighten(directory, Path(path).name)
        body, receipt = prepare(client, root, str(path))
        if dedupe is not None:
            body["dedupe"] = dedupe
        try:
            result = apply(client, body)
        except ClientError as error:
            if not error.retryable:
                raise
            if dedupe is not None:
                return {"disposition": "retry_later", "scope": scope}
            store.enqueue(client, root, str(path), receipt[0], receipt[1])
            return {"disposition": "queued", "scope": scope}
        return {"disposition": result["disposition"], "scope": scope}

    def drain(self, store):
        delivered = 0
        for client in self.clients.values():
            try:
                delivered += store.drain(client, client.request("/local-sync/roots")["roots"])
            except ClientError:
                pass
        return delivered


def sync_paths(paths, store, dry_run=False, config=None):
    session = Session(config)
    results = []
    for path in paths:
        try:
            result = session.sync(path, store, dry_run)
        except ClientError as error:
            result = {"disposition": error.reason}
        except OSError:
            result = {"disposition": "unsafe_file"}
        results.append({"path": str(path), **result})
    if not dry_run:
        session.drain(store)
    return results


def directories(directory=None, all_projects=False, cwd=None):
    """The memory directories a command selects: one named directory or its
    project folder, every project, or the current folder's project."""
    if directory and all_projects:
        raise ClientError("choose_directory_or_all")
    available = sorted(p for p in projects_root().glob("*/memory") if p.is_dir() and not p.is_symlink())
    if all_projects:
        return available
    wanted = Path(directory or cwd or os.getcwd()).expanduser().resolve()
    selected = [p for p in available if p == wanted or decode_slug(p.parent.name) == wanted]
    if not selected and not directory:
        # A worktree or subfolder: the project's own folder, by origin.
        project = detect_project(wanted)
        selected = [p for p in available if project and scope_of(p)[0] == "project:" + project]
    if not selected:
        raise ClientError("select_memory_directory")
    return selected


def files_in(directory, session=None):
    paths = {p for p in Path(directory).glob("*.md") if p.name.upper() != "MEMORY.MD"}
    if session is not None:
        # Deleted files the service still links, so their twins are archived.
        client, root, _ = session.target(directory)
        paths.update(Path(p) for p in client.request("/local-sync/paths", {"root_id": root["id"]})["paths"])
    if len(paths) > 1024:
        raise ClientError("too_many_sources")
    return sorted(paths)


def sync_directories(selected, store, dry_run=False, config=None):
    session = Session(config)
    results = []
    for directory in selected:
        try:
            paths = files_in(directory, None if dry_run else session)
        except ClientError as error:
            results.append({"path": str(directory), "disposition": error.reason})
            continue
        for path in paths:
            try:
                result = session.sync(path, store, dry_run)
            except ClientError as error:
                result = {"disposition": error.reason}
            except OSError:
                result = {"disposition": "unsafe_file"}
            results.append({"path": str(path), **result})
    if not dry_run:
        session.drain(store)
    return results


def instruction_fingerprints(workspace):
    """Content-free fingerprints of what a session in this folder already
    loads: its own and its parents' AGENTS.md and CLAUDE.md with their
    @-includes, and the account's ~/.claude/CLAUDE.md."""
    from host.instructions import fingerprints
    return fingerprints(workspace, [str(Path.home()/".claude/CLAUDE.md")])


def import_directories(selected, store, dry_run=False, config=None):
    """EX-79: bring Claude's own notes into TrickTic Memory once its own
    memory is off. Every file passes the same gates as automatic sync; the
    service skips a note that repeats an existing memory or an instruction its
    project already loads, and keeps the note's path and digest on what it
    saves. A folder whose files all settled is recorded as imported: automatic
    sync leaves it alone from then on. A folder with work left stays live, and
    running the import again finishes it. Nothing on disk is changed."""
    session = Session(config)
    results, folders = [], []
    for directory in selected:
        scope, workspace = scope_of(directory)
        own = []
        if scope is None:
            own.append({"path": str(directory), "disposition": "unmapped_project"})
        else:
            dedupe = {"instruction_fingerprints": instruction_fingerprints(workspace)}
            try:
                paths = files_in(directory, None if dry_run else session)
            except ClientError as error:
                paths = []
                own.append({"path": str(directory), "disposition": error.reason})
            for path in paths:
                try:
                    result = session.sync(path, store, dry_run, dedupe)
                except ClientError as error:
                    result = {"disposition": error.reason}
                except OSError:
                    result = {"disposition": "unsafe_file"}
                own.append({"path": str(path), **result})
        settled = not dry_run and all(r["disposition"] in SETTLED for r in own)
        if settled:
            store.mark_imported(directory, len(own))
        results.extend(own)
        folders.append({"directory": str(directory), "files": len(own), "imported": settled})
    return results, folders


def metrix_queue(queue=None):
    """The files a Metrix local-memory queue names, read only. Each entry
    names one file; the queue itself is left exactly as it is."""
    root = Path(queue) if queue else Path.home()/METRIX_QUEUE
    paths, skipped = [], 0
    for entry in sorted(root.glob("*.json")):
        try:
            if entry.is_symlink() or entry.stat().st_size > 65536:
                raise ValueError
            data = json.loads(entry.read_text())
            path = data["handoff"]["local_memory_path"] if data.get("version") == 1 else None
            if not isinstance(path, str) or not path.startswith("/") or memory_directory(path) is None:
                raise ValueError
        except (OSError, ValueError, KeyError, TypeError):
            skipped += 1
            continue
        if path not in paths:
            paths.append(path)
    return paths, skipped


def summary(results, **extra):
    counts = {}
    for r in results:
        counts[r["disposition"]] = counts.get(r["disposition"], 0) + 1
    scopes = {}
    for r in results:
        if "scope" in r:
            scopes[r["scope"]] = scopes.get(r["scope"], 0) + 1
    return {"mode": "host", **extra, "files": len(results), "dispositions": counts, "scopes": scopes,
            "not_synced": [r for r in results if r["disposition"] not in {
                "created", "corrected", "unchanged", "archived", "would_sync", "queued",
                "duplicate", "instruction_duplicate"}]}
