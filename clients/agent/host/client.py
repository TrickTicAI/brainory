"""Host credential transport: one account-scoped agent credential per host home.

Sessions started outside the ADE have no attested workspace. Each request
names its scope (global memory, or the project the checkout's origin names);
the service selects that account's one binding and acts with a per-binding
agent grant. The credential never authorizes owner administration.
"""
from __future__ import annotations
import contextlib
import contextvars
import json
import os
from pathlib import Path
import stat
import subprocess
import time
import urllib.request
from capture.transport import Client, ClientError, NoRedirect, private_file, safe_authority, setting

GLOBAL = "global_user"


def explicit_host_config():
    """A per-invocation host profile overrides installed host/ADE routing."""
    named = os.environ.get("REMOTE_SESSION_MEMORY_CONFIG")
    if named is None:
        return None
    try:
        config = private_file(Path(named))
        if not isinstance(config, dict):
            raise ClientError("unsupported_client")
        token = config.get("token")
        if isinstance(token, str) and token.startswith("memhost_"):
            return Path(named)
        # ADE profiles continue through the existing ADE transport.
        if config.get("version") != 2 and (config.get("version") != 1 or not isinstance(token, str)):
            raise ClientError("unsupported_client")
        return None
    except (OSError, ValueError, TypeError):
        raise ClientError("unsafe_config") from None


def config_path():
    return explicit_host_config() or Path(os.environ.get("TRICKTIC_MEMORY_HOST_CONFIG",
                               str(Path.home()/".config/tricktic-memory/host-client.json")))


def state_path():
    return Path(os.environ.get("TRICKTIC_MEMORY_HOST_STATE",
                               str(Path.home()/".local/state/tricktic-memory/host")))


def load_config(path=None):
    path = path or config_path()
    config = private_file(path)
    if (config.get("version") != 1 or not isinstance(config.get("token"), str)
            or not config["token"].startswith("memhost_") or len(config["token"]) > 4096
            or not isinstance(config.get("url"), str)):
        raise ClientError("unsupported_client")
    safe_authority(config["url"])
    if config.get("expires_at", 0) <= time.time():
        raise ClientError("credential_expired")
    return config


def available():
    try:
        load_config()
        return True
    except (ClientError, OSError, ValueError):
        return False


def agent_name():
    """Provenance only: the agent this process serves, from a fixed set."""
    named = setting("CLIENT_AGENT")
    if named in {"claude", "codex", "muse", "agy"}:
        return named
    return "codex" if os.environ.get("CODEX_THREAD_ID") else "claude"


AGENTS = ("claude", "codex", "muse", "agy")
# The variable each agent sets for the commands it runs, naming its own session.
SHELL_SESSION = {"claude": "CLAUDE_CODE_SESSION_ID", "codex": "CODEX_THREAD_ID",
                 "agy": "ANTIGRAVITY_CONVERSATION_ID"}
# MCP clients by the name they give at initialize, and the `_meta` key with
# which each names the calling session on every tools/call.
MCP_CLIENTS = {"claude-code": "claude", "codex-mcp-client": "codex", "antigravity-client": "agy"}
MCP_META = {"codex": "threadId", "agy": "antigravity.google/conversation_id"}
_UNSET = object()
_INVOCATION = contextvars.ContextVar("memory_invocation", default=_UNSET)


def _identity(agent, session_id):
    if (agent not in AGENTS or not isinstance(session_id, str)
            or not 1 <= len(session_id) <= 200 or not all(33 <= ord(c) <= 126 for c in session_id)):
        return None
    return agent, session_id


def caller_session(session_id=None, agent=None):
    """Provider identity from this invocation only, never the last local session."""
    if session_id is None:
        current = _INVOCATION.get()
        if current is not _UNSET:
            return current  # An MCP call: its own evidence or nothing.
        session_id = setting("SESSION_ID")
        if session_id:
            agent = agent or setting("CLIENT_AGENT")
        else:
            named = setting("CLIENT_AGENT") or None
            present = {a: os.environ[v] for a, v in SHELL_SESSION.items() if os.environ.get(v)}
            if named:
                session_id, agent = present.get(named), named
            elif len(present) == 1:
                (agent, session_id), = present.items()
            # Nested agents inherit each other's variables; two are ambiguous.
    if not session_id:
        return None
    agent = agent or setting("CLIENT_AGENT")
    identity = _identity(agent, session_id)
    if identity is None:
        raise ClientError("invalid_session")
    return identity


def mcp_session(meta, client_name=None):
    """The session of one MCP tool call, or None when it cannot be known.

    Codex and AGY name the calling session in each call's `_meta`; one server
    process may serve several of their sessions. Claude Code names it in the
    server's environment, which `/clear` and `/resume` leave behind, so the
    SessionStart hook's record for the same Claude process takes precedence.
    """
    if setting("SESSION_ID"):
        return _identity(setting("CLIENT_AGENT"), setting("SESSION_ID"))
    named = setting("CLIENT_AGENT") or None
    client = MCP_CLIENTS.get(client_name)
    if named and client and named != client:
        return None
    agent = named or client
    meta = meta if isinstance(meta, dict) else {}
    if agent in MCP_META:
        value = meta.get(MCP_META[agent])
        if agent == "codex" and value is None and isinstance(meta.get("x-codex-turn-metadata"), dict):
            value = meta["x-codex-turn-metadata"].get("thread_id")
        return _identity(agent, value)
    if agent == "claude":
        return _identity(agent, process_session(agent) or os.environ.get(SHELL_SESSION[agent]))
    return None


@contextlib.contextmanager
def invocation(identity):
    """Every lookup inside uses `identity` (None: unlinked) as its caller."""
    token = _INVOCATION.set(identity)
    try:
        yield
    finally:
        _INVOCATION.reset(token)


def _process(pid):
    """(parent pid, command name, start time) of a live process, from /proc."""
    try:
        stat = Path(f"/proc/{int(pid)}/stat").read_text()
        head, _, rest = stat.rpartition(")")
        fields = rest.split()
        return int(fields[1]), head.split("(", 1)[1], fields[19]
    except (OSError, ValueError, IndexError):
        return None


def agent_process(agent, pid=None):
    """The nearest ancestor process running `agent`, as `pid-start`, or None."""
    pid = os.getppid() if pid is None else pid
    for _ in range(16):
        info = _process(pid)
        if info is None:
            return None
        parent, name, start = info
        if name == agent:
            return f"{pid}-{start}"
        if parent <= 1:
            return None
        pid = parent
    return None


def _processes():
    return state_path() / "processes"


def note_process_session(agent, session_id):
    """Record the session an agent process runs now (SessionStart, incl. /clear)."""
    key = agent_process(agent)
    if key is None or _identity(agent, session_id) is None:
        return
    root = _processes()
    root.mkdir(parents=True, exist_ok=True, mode=0o700)
    path = root / f"{agent}-{key}"
    temp = root / f".{path.name}.{os.getpid()}"
    fd = os.open(temp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "w") as f:
        json.dump({"session_id": session_id, "updated": time.time()}, f)
    os.replace(temp, path)
    for old in root.glob(f"{agent}-*"):
        pid, _, start = old.name[len(agent) + 1:].partition("-")
        info = _process(pid) if pid.isdigit() else None
        if info is None or info[2] != start:
            old.unlink(missing_ok=True)  # That process has exited.


def process_session(agent):
    """The session the hook last recorded for this process's `agent` ancestor."""
    key = agent_process(agent)
    if key is None:
        return None
    try:
        value = json.loads((_processes() / f"{agent}-{key}").read_text()).get("session_id")
    except (OSError, ValueError, AttributeError):
        return None
    return value if isinstance(value, str) else None


def canonical(value):
    """Canonical repository name: the last path segment, lower case."""
    candidate = (value or "").strip().replace("\\", "/").rstrip("/").rsplit("/", 1)[-1].strip().lower()
    if candidate.endswith(".git"):
        candidate = candidate[:-4].strip()
    if (not candidate or candidate in {".", ".."} or len(candidate) > 200
            or not all(c.isascii() and (c.isalnum() or c in "-_.") for c in candidate)):
        return None
    return candidate


def detect_project(cwd=None):
    """Stable across clones and worktrees: origin, then shared git dir, then root."""
    wd = str(cwd or os.getcwd())

    def git(*args):
        try:
            r = subprocess.run(["git", *args], cwd=wd, capture_output=True, text=True, timeout=3, check=False)
        except (OSError, subprocess.SubprocessError):
            return None
        return r.stdout.strip() if r.returncode == 0 and r.stdout.strip() else None

    remote = git("config", "--get", "remote.origin.url")
    if remote and canonical(remote):
        return canonical(remote)
    common = git("rev-parse", "--git-common-dir")
    if common:
        path = Path(common if os.path.isabs(common) else os.path.join(wd, common))
        if path.name == ".git" and canonical(path.parent.name):
            return canonical(path.parent.name)
    top = git("rev-parse", "--show-toplevel")
    return canonical(Path(top).name) if top else None


def scope_name(value):
    """`{"type","id"}` as agents pass it, or a scope string, to a request scope."""
    if isinstance(value, str):
        value = {"type": GLOBAL} if value == GLOBAL else {"type": "project", "id": value.split(":", 1)[-1]}
    if not isinstance(value, dict):
        raise ClientError("scope_denied")
    if value.get("type") == GLOBAL:
        return GLOBAL
    project = canonical(value.get("id")) if value.get("type") == "project" else None
    if not project:
        raise ClientError("scope_denied")
    return "project:" + project


class HostClient(Client):
    """Same bounded transport as the ADE profile client, scoped per request."""

    def __init__(self, scope, config=None):
        self.config_path = None if config is not None else config_path()
        self.config = config if config is not None else load_config(self.config_path)
        self.scope = scope_name(scope)
        # "asked" or "automatic": ask the service to admit both lookups at once.
        self.request_parallel, self.parallel_ready = None, False
        self.profile_root = None
        self.global_profiles = []
        self.epochs = None
        self.base = self.config["url"].rstrip("/")+"/api/memory/v1"
        self.opener = urllib.request.build_opener(NoRedirect(), urllib.request.ProxyHandler({}))

    def assert_current(self):
        if self.config_path is not None:
            try:
                current = private_file(self.config_path)
            except (OSError, ValueError):
                raise ClientError("credential_changed") from None
            if current.get("token") != self.config.get("token"):
                raise ClientError("credential_changed")

    def current_config(self):
        return self.config

    def headers(self):
        headers = {"X-Memory-Contract": "ade.memory.facade.v1", "Authorization": "Bearer "+self.config["token"],
                   "Content-Type": "application/json", "X-Memory-Scope": self.scope}
        if self.request_parallel:
            headers["X-Memory-Parallel-" + self.request_parallel.capitalize()] = "1"
        if getattr(self, "recall_session", None):
            agent, session = self.recall_session
            headers.update({"X-Memory-Session-Agent": agent, "X-Memory-Session-Id": session})
        return headers

    def request(self, path, body=None, key=None):
        try:
            reply = super().request(path, body, key)
            if path == "/recall-events" and body and body.get("action") == "begin":
                self.parallel_ready = reply.get(f"parallel_{self.request_parallel}") is True
            return reply
        except ClientError as exc:
            if exc.status == 501:
                # The engine does not capture this scope yet; keep the work.
                raise ClientError("unsupported", True, 501) from None
            raise

    def binding(self):
        if not hasattr(self, "_binding"):
            self._binding = self.request("/binding").get("scope", {})
        return self._binding


def private_dir(name):
    """A directory of this client's own state, readable by its owner only."""
    root = state_path() / name
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    info = root.lstat()
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise ClientError("unsafe_state")
    return root


def mark(path):
    """An empty file whose name says everything. It needs no lock, and usually
    still works when the disk is full."""
    os.close(os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY | os.O_NOFOLLOW, 0o600))


def remove_old(paths, seconds):
    """Remove files nobody has written to for this long. No running process
    still needs one: the caller names a time far beyond a session's."""
    since = time.time() - seconds
    for path in paths:
        try:
            if path.lstat().st_mtime < since:
                path.unlink()
        except OSError:
            pass  # Another session cleaned it up.


def legs(cwd=None, config=None, project=_UNSET):
    """The scopes a session in `cwd` uses, project first, then global memory.
    A hook that already detected the project passes it."""
    project = detect_project(cwd) if project is _UNSET else project
    return ([HostClient("project:"+project, config)] if project else []) + [HostClient(GLOBAL, config)]
