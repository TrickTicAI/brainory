# Adapted from Metrix 2f02e08c; EXUSE-36/37 owner home and flock contract.
#!/usr/bin/env python3
"""Shared shell/daemon Muse writer; never starts Muse or reads auth/trust files.

The settings schema and probe evidence live in fixtures/muse-hook-contract.md.
Muse keeps .settings.json.lock in place and serializes writers with flock; a
lock another writer holds is never stolen. A leftover, unheld file is not a lock.
"""
from __future__ import annotations

import copy
import json
import os
from pathlib import Path
import shlex
import sys
import tempfile

try:
    import fcntl
except ImportError:  # Windows: no Muse settings writer shares a flock there.
    fcntl = None

EVENTS = ("SessionStart", "UserPromptSubmit")
ENTRYPOINT = "muse_session_hook.py"
# Muse fires the Claude-compatible end-of-turn and end-of-session events.
CAPTURE_EVENTS = ("Stop", "SessionEnd", "PreCompact")
CAPTURE_ENTRYPOINT = "muse_capture_hook.py"
SERVER = "tricktic-memory"
LEGACY_SERVER = "metrix-memory"  # Renamed on upgrade; never kept beside SERVER.


def settings_path(home: Path) -> Path:
    return home / ".config/muse/settings.json"


def available(home: Path, path: Path) -> bool:
    # A PATH executable named muse may be MuseScore. Never execute a launcher
    # (it self-updates), and require Muse Code's config or versioned binary.
    return path.parent.is_dir() or any((home / ".local/bin").glob("muse-bin-*"))


def owned(handler: object) -> bool:
    if not isinstance(handler, dict) or handler.get("type") != "command":
        return False
    try:
        argv = shlex.split(handler.get("command", ""))
    except (ValueError, TypeError):
        return False
    return len(argv) == 2 and argv[0] == "python3" and Path(argv[1]).name in (ENTRYPOINT, CAPTURE_ENTRYPOINT)


def desired(settings: dict, root: Path, mode: str) -> dict:
    result = copy.deepcopy(settings)
    if result.get("schema_version", 1) != 1:
        raise ValueError("unsupported schema")
    if mode in ("add", "hook-add", "hook-remove", "remove"):
        hooks = result.setdefault("hooks", {})
        if not isinstance(hooks, dict):
            raise ValueError("invalid hooks")
        for event in EVENTS + CAPTURE_EVENTS:
            entrypoint = ENTRYPOINT if event in EVENTS else CAPTURE_ENTRYPOINT
            groups = hooks.get(event, [])
            if not isinstance(groups, list):
                raise ValueError("invalid hook groups")
            kept = []
            for group in groups:
                if not isinstance(group, dict) or not isinstance(group.get("hooks"), list):
                    raise ValueError("invalid hook group")
                handlers = [h for h in group["hooks"] if not owned(h)]
                if handlers or not group["hooks"]:
                    kept.append({**group, "hooks": handlers})
            if mode in ("add", "hook-add"):
                kept.append({"hooks": [{"type": "command", "command": shlex.join(
                    ["python3", str(root / entrypoint)])}]})
            if kept:
                hooks[event] = kept
            else:
                hooks.pop(event, None)
    if mode in ("add", "mcp-add", "mcp-remove", "remove"):
        # Two aliases disable MCP upstream. Refuse instead of guessing ownership.
        if "mcp_servers" in result:
            raise ValueError("legacy MCP settings require owner migration")
        servers = result.setdefault("mcpServers", {})
        if not isinstance(servers, dict):
            raise ValueError("invalid MCP settings")
        legacy = servers.pop(LEGACY_SERVER, None)
        if mode in ("add", "mcp-add"):
            server = servers.setdefault(SERVER, legacy if legacy is not None else {})
            if not isinstance(server, dict):
                raise ValueError("invalid memory MCP server")
            # Preserve owner options, including explicit disabled state. Remove
            # legacy discriminators only when normalizing this owned entry.
            server.pop("transport", None)
            if "mode" in server:
                server.setdefault("required", server.pop("mode") == "required")
            env = server.setdefault("env", {})
            if not isinstance(env, dict):
                raise ValueError("invalid MCP environment")
            env.pop("METRIX_MEMORY_CLIENT_AGENT", None)
            env.pop("METRIX_MEMORY_CLIENT_LABEL", None)
            env["TRICKTIC_MEMORY_CLIENT_AGENT"] = "muse"
            env["TRICKTIC_MEMORY_CLIENT_LABEL"] = "mcp"
            server.update({"type": "stdio", "command": "python3",
                "args": [str(root / "tricktic_memory_mcp.py")]})
        else:
            servers.pop(SERVER, None)
    if mode in ("add", "hook-add", "mcp-add"):
        result.setdefault("schema_version", 1)
    return result


def inspect(settings: dict, root: Path) -> tuple[bool, bool]:
    return (desired(settings, root, "hook-add") == settings,
            desired(settings, root, "mcp-add") == settings
            and settings.get("mcpServers", {}).get(SERVER, {}).get("enabled") is not False)


def acquire_lock(lock: Path) -> int:
    """Hold Muse's settings lock for a write; refuse while another writer holds it."""
    if fcntl is None:
        return os.open(lock, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    fd = os.open(lock, os.O_CREAT | os.O_WRONLY, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        os.close(fd)
        raise ValueError("settings locked")
    return fd


def lock_held(lock: Path) -> bool:
    if fcntl is None:
        return lock.exists()
    try:
        fd = os.open(lock, os.O_RDONLY)
    except FileNotFoundError:
        return False
    try:
        fcntl.flock(fd, fcntl.LOCK_SH | fcntl.LOCK_NB)
    except OSError:
        return True
    finally:
        os.close(fd)
    return False


def configure(home: Path, root: Path, mode: str) -> dict:
    path = settings_path(home)
    report = {"available": available(home, path), "registered": False,
              "hooks": False, "mcp": False, "changed": False,
              "state": "not_installed", "reason": "Muse memory is not installed"}
    if not report["available"]:
        return report
    lock = path.with_name(".settings.json.lock")
    lock_fd = None
    try:
        if mode != "status":
            path.parent.mkdir(parents=True, exist_ok=True)
            lock_fd = acquire_lock(lock)
        elif lock_held(lock):
            raise ValueError("settings locked")
        if path.is_symlink():
            raise ValueError("settings symlink")
        try:
            raw = path.read_bytes()
            settings = json.loads(raw)
        except FileNotFoundError:
            settings = {}
        if not isinstance(settings, dict):
            raise ValueError("invalid settings")
        if mode != "status":
            updated = desired(settings, root, mode)
            if updated != settings:
                fd, temp = tempfile.mkstemp(prefix=".tricktic-memory-settings-", dir=path.parent)
                try:
                    with os.fdopen(fd, "w", encoding="utf-8") as out:
                        json.dump(updated, out, indent=2, ensure_ascii=False, sort_keys=True)
                        out.write("\n")
                        out.flush()
                        os.fsync(out.fileno())
                    os.replace(temp, path)
                finally:
                    if os.path.exists(temp):
                        os.unlink(temp)
                report["changed"] = True
            settings = updated
        report["hooks"], report["mcp"] = inspect(settings, root)
        report["registered"] = report["hooks"] and report["mcp"]
        report["state"] = "healthy" if report["registered"] else "broken"
        report["reason"] = None if report["registered"] else "Muse memory registration is missing or stale"
    except (OSError, ValueError, TypeError):
        # Config can contain secrets. Never echo the parser error or input.
        report["state"] = "broken"
        report["reason"] = "Muse settings unavailable, invalid, or locked; retry after repair"
        report["error"] = True
    finally:
        if lock_fd is not None:
            os.close(lock_fd)
            if fcntl is None:
                lock.unlink()
    return report


def main() -> int:
    mode, home, root = sys.argv[1:]
    if mode not in ("add", "remove", "status", "hook-add", "hook-remove", "mcp-add", "mcp-remove"):
        return 2
    report = configure(Path(home), Path(root), mode)
    print(json.dumps(report))
    return int(bool(report.get("error")) and mode != "status")


if __name__ == "__main__":
    raise SystemExit(main())
