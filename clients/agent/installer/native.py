"""Converge only owned registrations, retaining native options and owner trust."""
import copy
import json
import os
import shlex
import subprocess
import sys
from pathlib import Path
from .files import checked, read, atomic
from . import agents, agy, builtin, muse

SPECS = [{"event": event, "script": "codex_session_hook.py", "clients": ["codex"]}
         for event in ("SessionStart", "UserPromptSubmit")]
SPECS.append({"event": "PreToolUse", "script": "memory_search_hint.py", "args": ["--codex"],
              "timeout": 1, "clients": ["codex"]})
# Claude Code: briefing and recall, local memory sync, and capture at the end
# of every turn, at session end and before compaction.
CLAUDE = {"SessionStart": "memory_session_hook.py", "UserPromptSubmit": "memory_session_hook.py",
          "PreToolUse": "memory_search_hint.py", "PostToolUse": "memory_local_sync_hook.py", "Stop": "memory_capture_hook.py",
          "SessionEnd": "memory_capture_hook.py", "PreCompact": "memory_capture_hook.py"}
# Every memory client script ever registered for Claude, including the retired
# Metrix idle sweep (`--sweep-idle`) and proactive hook, so a switch converges.
OWNED = set(CLAUDE.values()) | {"memory_proactive_hook.py"}


def claude(home, root, mode):
    path = checked(home, ".claude/settings.json")
    config = read(path, {})
    updated = copy.deepcopy(config)
    hooks = updated.setdefault("hooks", {})
    for event in CLAUDE:
        script = CLAUDE.get(event)
        groups = hooks.get(event, [])
        kept = []
        for group in groups:
            handlers = []
            for h in group["hooks"]:
                try:
                    argv = shlex.split(h.get("command", "")) if h.get("type") == "command" else []
                except ValueError:
                    argv = []
                if not (len(argv) >= 2 and argv[0] == "python3" and Path(argv[1]).name in OWNED
                        and all(a in {"--sweep-idle"} for a in argv[2:])):
                    handlers.append(h)
            if handlers or not group["hooks"]:
                kept.append({**group, "hooks": handlers})
        if mode != "remove" and script:
            handler = {"type": "command", "command": shlex.join(["python3", str(root / script)])}
            if script == "memory_session_hook.py":
                handler["timeout"] = 90  # Two lookup legs, registration and acknowledgement.
            if event == "PreToolUse":
                handler["timeout"] = 1
                kept.append({"matcher": "Grep|Glob|Bash", "hooks": [handler]})
            else:
                kept.append({"hooks": [handler]})
        if kept or event in hooks:
            hooks[event] = kept
    # EX-79: Claude's own memory stays off. Removal leaves it off: turning
    # it back on is the owner's choice, not an uninstall side effect.
    if mode != "remove":
        updated = builtin.claude_settings(updated)
    mcp_path = checked(home, ".claude.json")
    mcp = read(mcp_path, {})
    new_mcp = copy.deepcopy(mcp)
    servers = new_mcp.setdefault("mcpServers", {})
    # An upgrade renames the earlier entry, keeping the owner's options on it.
    legacy = servers.pop(agents.LEGACY_SERVER, None)
    if mode == "remove":
        servers.pop(agents.SERVER, None)
    else:
        server = servers.setdefault(agents.SERVER, legacy if isinstance(legacy, dict) else {})
        server.update({"type": "stdio", "command": "python3",
                       "args": [str(root / agents.MCP_SCRIPT)]})
    if mode != "status":
        if updated != config:
            atomic(path, updated)
        if new_mcp != mcp:
            atomic(mcp_path, new_mcp)
    return {"registered": mode != "remove" and
            (mode != "status" or updated == config and new_mcp == mcp)}


def configure(home, root, mode, replace_metrix=False):
    result = {}
    for name in ("claude", "muse", "codex", "agy"):
        try:
            if name == "claude":
                report = claude(home, root, mode)
            elif name == "muse":
                checked(home, ".config/muse/settings.json")
                checked(home, ".config/muse/.settings.json.lock")
                report = muse.configure(home, root, mode)
            elif name == "agy":
                report = agy.configure(home, root, mode)
            else:
                checked(home, ".codex/config.toml")
                env = {**os.environ, "HOME": str(home)}
                env.pop("CODEX_HOME", None)
                env.pop("XDG_CONFIG_HOME", None)
                process = subprocess.run([sys.executable, str(root / "installer/codex.py"),
                    mode, str(home), str(root), json.dumps(SPECS)], env=env,
                    stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=12)
                report = json.loads(process.stdout)
                if process.returncode:
                    report["error"] = True
            if report.get("error"):
                raise ValueError("native_config_unavailable")
            good = report.get("registered", False) and report.get("state") not in {"broken", "failed"}
            result[name] = {"state": "healthy" if good else "misconfigured" if
                report.get("available", True) else "unsupported", "installed": good,
                "current": good, "working": None}
        except (OSError, ValueError, TypeError, KeyError, subprocess.TimeoutExpired):
            result[name] = {"state": "failed", "installed": False,
                            "current": False, "working": None}
    for name, run in (("instructions", lambda: agents.instructions(home, mode, replace_metrix)),
                      ("agents", lambda: agents.mcp(home, root, mode))):
        try:
            states = run()
            good = all(v in {"healthy", "removed"} for v in states.values())
            result[name] = {"state": "healthy" if good else "misconfigured", "installed": good,
                            "current": good, "working": None}
        except (OSError, ValueError, TypeError):
            result[name] = {"state": "failed", "installed": False, "current": False, "working": None}
    return result
