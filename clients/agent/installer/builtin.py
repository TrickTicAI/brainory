"""EX-79: Claude Code's and Codex's own memories stay off.

TrickTic Memory is the one memory these agents use. Claude Code decides when a
conversation starts whether to give it its built-in "auto memory"
instructions: `autoMemoryEnabled: false` in any settings layer turns them off,
and a truthy `CLAUDE_CODE_DISABLE_AUTO_MEMORY` wins over every settings layer
(including an ADE's `--settings` file or a project's own settings). The
installer sets both in the user settings, the variable through its `env`
block. Codex has a `memories` feature, pinned off in its own configuration.

A conversation keeps the system prompt it started with: Claude Code records it
and replays it on every request and every resume until the conversation is
compacted. Switching memory off therefore reaches new conversations only;
`stale_conversations` counts the recent ones that would still bring the old
instructions back on resume. See docs/ops/builtin-agent-memory.md.

States reported per client: off, on, unknown_version, not_installed.
"""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import threading
import time

CLAUDE_ENV = "CLAUDE_CODE_DISABLE_AUTO_MEMORY"
# The oldest Claude Code on which both switches were shown to work with a
# fresh session against a stand-in API (EX-79: 2.1.286, 2.1.292, 2.1.299).
CLAUDE_FLOOR = (2, 1, 286)
# Claude Code's built-in memory section, as its prompt words it. The probe
# also matches the memory folder Claude names for the probe's own directory.
MARKERS = ("persistent file-based memory", "persistent, file-based memory")
# Variables that would send the probe to a real provider or account.
PROVIDER_ENV = ("ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CODE_USE_BEDROCK",
                "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_FOUNDRY", "ANTHROPIC_BEDROCK_BASE_URL",
                "ANTHROPIC_VERTEX_BASE_URL", CLAUDE_ENV)


def claude_settings(config):
    """Claude's user settings with both switches set; everything else kept."""
    env = config.get("env", {})
    if not isinstance(env, dict):
        raise ValueError("unsafe_file")
    return {**config, "autoMemoryEnabled": False, "env": {**env, CLAUDE_ENV: "1"}}


def claude_switched_off(config):
    env = config.get("env")
    return (isinstance(config, dict) and config.get("autoMemoryEnabled") is False
            and isinstance(env, dict) and env.get(CLAUDE_ENV) == "1")


def which(name, home):
    path = os.pathsep.join(p for p in (os.environ.get("PATH", ""), str(Path(home) / ".local/bin")) if p)
    return shutil.which(name, path=path)


def version(binary):
    try:
        out = subprocess.run([binary, "--version"], stdin=subprocess.DEVNULL, capture_output=True,
                             text=True, timeout=15).stdout
    except (OSError, subprocess.SubprocessError):
        return None
    found = re.search(r"(\d+)\.(\d+)\.(\d+)", out or "")
    return tuple(int(v) for v in found.groups()) if found else None


def claude_state(home, binary=None):
    """What the installed Claude Code does in a new conversation, from its
    settings and version; the probe below checks it with a real session."""
    binary = binary or which("claude", home)
    if binary is None:
        return {"state": "not_installed"}
    found = version(binary)
    try:
        config = json.loads((Path(home) / ".claude/settings.json").read_bytes())
    except (OSError, ValueError):
        config = {}
    if not claude_switched_off(config):
        state = "on"
    elif found is None or found < CLAUDE_FLOOR:
        state = "unknown_version"
    else:
        state = "off"
    return {"state": state, "version": ".".join(map(str, found)) if found else None}


def codex_feature(binary, home):
    """Codex's own effective `memories` feature: True, False, or None when this
    Codex does not have one (or cannot say)."""
    env = {**os.environ, "HOME": str(home), "CODEX_HOME": str(Path(home) / ".codex")}
    try:
        out = subprocess.run([binary, "features", "list"], stdin=subprocess.DEVNULL, env=env,
                             capture_output=True, text=True, timeout=10).stdout
    except (OSError, subprocess.SubprocessError):
        return None
    for line in (out or "").splitlines():
        parts = line.split()
        if parts and parts[0] == "memories":
            return {"true": True, "false": False}.get(parts[-1])
    return None


def codex_state(home, binary=None):
    binary = binary or which("codex", home)
    if binary is None:
        return {"state": "not_installed"}
    feature = codex_feature(binary, home)
    return {"state": "unknown_version" if feature is None else "on" if feature else "off"}


def states(home):
    """Each client's built-in memory state, as install reports carry it."""
    return {"claude": claude_state(home)["state"], "codex": codex_state(home)["state"]}


# ------------------------------------------------------------- the probe

def slug(path):
    """Claude's folder name for a directory under its projects folder."""
    return re.sub(r"[^A-Za-z0-9]", "-", str(path))


def notes(projects, limit=50000):
    """Every file in Claude's memory folders, with size and modification time."""
    found = {}
    try:
        folders = sorted(p for p in Path(projects).glob("*/memory") if p.is_dir() and not p.is_symlink())
    except OSError:
        return found
    for folder in folders:
        for path in folder.rglob("*"):
            if len(found) >= limit:
                return found
            try:
                info = path.lstat()
            except OSError:
                continue
            if path.is_file() and not path.is_symlink():
                found[str(path)] = (info.st_mtime_ns, info.st_size)
    return found


class _Capture(BaseHTTPRequestHandler):
    """A loopback stand-in for the Messages API: records each request's system
    prompt and answers "ok", so the probe spends nothing and reaches nobody."""

    def log_message(self, *_):
        pass

    def do_POST(self):
        size = int(self.headers.get("content-length") or 0)
        try:
            request = json.loads(self.rfile.read(min(size, 16 * 1024 * 1024)))
        except ValueError:
            request = {}
        if "count_tokens" in self.path:
            self.reply("application/json", json.dumps({"input_tokens": 1}).encode())
            return
        system = request.get("system", "")
        if isinstance(system, list):
            system = "\n".join(b.get("text", "") for b in system if isinstance(b, dict))
        self.server.prompts.append(str(system) + "\n" + json.dumps(request.get("messages", [])))
        model = request.get("model", "probe")
        events = [
            ("message_start", {"type": "message_start", "message": {
                "id": "msg_probe", "type": "message", "role": "assistant", "model": model, "content": [],
                "stop_reason": None, "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 1}}}),
            ("content_block_start", {"type": "content_block_start", "index": 0,
                                     "content_block": {"type": "text", "text": ""}}),
            ("content_block_delta", {"type": "content_block_delta", "index": 0,
                                     "delta": {"type": "text_delta", "text": "ok"}}),
            ("content_block_stop", {"type": "content_block_stop", "index": 0}),
            ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": None},
                               "usage": {"output_tokens": 1}}),
            ("message_stop", {"type": "message_stop"})]
        self.reply("text/event-stream", b"".join(
            f"event: {name}\ndata: {json.dumps(data)}\n\n".encode() for name, data in events))

    def reply(self, kind, body):
        self.send_response(200)
        self.send_header("content-type", kind)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def probe_claude(home, binary=None, timeout=90):
    """Start one fresh headless Claude Code conversation, as this home's user
    settings make it, against a loopback stand-in for the API. The session
    runs in a throwaway home and config folder holding a copy of the user
    settings, with hooks, MCP servers and the transcript off, so it reaches no
    service and changes nothing in this home (Claude Code rewrites its own
    state files on every start). Reports whether the conversation received the
    built-in memory instructions and whether any note file appeared."""
    home = Path(home)
    binary = binary or which("claude", home)
    if binary is None:
        return {"state": "not_installed"}
    config = Path(os.environ.get("CLAUDE_CONFIG_DIR") or home / ".claude")
    before = notes(config / "projects")
    server = ThreadingHTTPServer(("127.0.0.1", 0), _Capture)
    server.prompts = []
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    with tempfile.TemporaryDirectory(prefix="tricktic-memory-probe-") as work:
        work = Path(work).resolve()
        flag = work / "settings.json"
        flag.write_text(json.dumps({"disableAllHooks": True}))
        cwd, scratch, own = work / "project", work / "home", work / "config"
        for path in (cwd, scratch, own):
            path.mkdir()
        try:
            shutil.copyfile(config / "settings.json", own / "settings.json")
        except OSError:
            pass
        env = {k: v for k, v in os.environ.items() if k not in PROVIDER_ENV}
        env.update({"HOME": str(scratch), "CLAUDE_CONFIG_DIR": str(own),
                    "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{server.server_address[1]}",
                    "ANTHROPIC_API_KEY": "sk-ant-memory-probe-not-a-key",
                    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"})
        try:
            subprocess.run([binary, "-p", "Reply with ok.", "--settings", str(flag), "--strict-mcp-config",
                            "--mcp-config", '{"mcpServers":{}}', "--no-session-persistence"],
                           cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL, timeout=timeout)
        except (OSError, subprocess.SubprocessError):
            pass
        finally:
            server.shutdown()
            server.server_close()
            thread.join()
        markers = (*MARKERS, slug(cwd) + "/memory")
        prompted = any(m in prompt for prompt in server.prompts for m in markers)
        folder = any((own / "projects").glob("*/memory"))
        written = len(notes(own / "projects"))
    after = notes(config / "projects")
    written += sum(1 for p, stamp in after.items() if before.get(p) != stamp)
    state = ("unknown_version" if not server.prompts else
             "on" if prompted or written else "off")
    return {"state": state, "requests": len(server.prompts), "memory_instructions": prompted,
            "memory_folder_created": folder, "new_note_files": written}


def stale_conversations(home, days=7, budget=2 << 30):
    """Recent Claude conversations whose recorded system prompt still carries
    the built-in memory section: resuming one brings the instructions back.
    Reads at most `budget` bytes; `complete` says whether it read them all."""
    projects = Path(os.environ.get("CLAUDE_CONFIG_DIR") or Path(home) / ".claude") / "projects"
    since = time.time() - days * 86400
    found = scanned = used = 0
    complete = True
    try:
        paths = sorted((p for p in projects.glob("*/*.jsonl") if p.stat().st_mtime >= since),
                       key=lambda p: p.stat().st_mtime, reverse=True)
    except OSError:
        return {"conversations": 0, "scanned": 0, "complete": False}
    for path in paths:
        try:
            size = path.stat().st_size
            if used + size > budget:
                complete = False
                break
            used += size
            latest = None
            with path.open("rb") as stream:
                for line in stream:
                    if b'"prompt_snapshot"' in line:
                        latest = line
        except OSError:
            complete = False
            continue
        scanned += 1
        if latest is not None and any(m.encode() in latest for m in MARKERS):
            found += 1
    return {"conversations": found, "scanned": scanned, "complete": complete}
