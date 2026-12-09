"""AGY (Antigravity CLI) memory registration in AGY's own user configuration.

AGY's global customization root is `<AGY home>/.gemini/config/`: lifecycle hooks
in `hooks.json` (named hook -> event -> handlers) and MCP servers in
`mcp_config.json`. On memory-host AGY runs from a launcher that sets HOME to
the Snap app-data home, so every AGY home present is registered. The hook and
MCP commands name the owner's home, because AGY passes its own HOME to them.

Only the named hook `tricktic-memory` and the MCP server `tricktic-memory`
(`metrix-memory` in earlier installs) are changed, and only when this installer
wrote them; every other hook, server and setting is preserved. The MCP file is
written under the same flock the ADE's launcher holds for it
(`mcp_config.json.rs-lock`). No global rules file is written: AGY 1.2.15
documents only directory rules, and the MCP tool descriptions carry the usage.
"""
from __future__ import annotations
import copy
import fcntl
import json
import os
from pathlib import Path
import shlex
from .files import atomic, checked

HOMES = ("", "snap/antigravity-cli/common")
NAME = "tricktic-memory"
SERVER = "tricktic-memory"
LEGACY_SERVER = "metrix-memory"  # Renamed on upgrade; never kept beside SERVER.
MCP_SCRIPTS = {"tricktic_memory_mcp.py", "metrix_memory_mcp.py"}
ENTRYPOINT = "agy_hook.py"
EVENTS = ("PreInvocation", "Stop")
TIMEOUT = 20


def homes(home: Path) -> list[str]:
    """AGY homes (relative to the owner's) where AGY has run: its state exists."""
    return [h for h in HOMES if (home / h / ".gemini/antigravity-cli").is_dir()]


def command(home: Path, root: Path, event: str) -> str:
    return shlex.join(["python3", str(root / ENTRYPOINT), "--home", str(home), event])


def owned_handler(handler) -> bool:
    if not isinstance(handler, dict):
        return False
    try:
        argv = shlex.split(handler.get("command", ""))
    except (ValueError, TypeError):
        return False
    return len(argv) >= 2 and argv[0] == "python3" and Path(argv[1]).name == ENTRYPOINT


def owned_hook(spec) -> bool:
    if not isinstance(spec, dict):
        return False
    handlers = [h for k, v in spec.items() if k != "enabled" for h in (v if isinstance(v, list) else [None])]
    return bool(handlers) and all(owned_handler(h) for h in handlers)


def desired_hooks(config: dict, home: Path, root: Path, mode: str) -> dict:
    if not isinstance(config, dict):
        raise ValueError("invalid hooks")
    result = copy.deepcopy(config)
    current = result.get(NAME)
    if current is not None and not owned_hook(current):
        raise ValueError("unmanaged hook")  # Never guess ownership.
    if mode == "remove":
        result.pop(NAME, None)
        return result
    spec = {event: [{"type": "command", "command": command(home, root, event), "timeout": 90 if event == "PreInvocation" else TIMEOUT}]
            for event in EVENTS}
    if isinstance(current, dict) and current.get("enabled") is False:
        spec["enabled"] = False  # The owner's choice to disable it stands.
    result[NAME] = spec
    return result


def desired_mcp(config: dict, home: Path, root: Path, mode: str) -> dict:
    if not isinstance(config, dict) or not isinstance(config.get("mcpServers", {}), dict):
        raise ValueError("invalid MCP settings")
    result = copy.deepcopy(config)
    servers = result.setdefault("mcpServers", {})
    for name in (SERVER, LEGACY_SERVER):
        entry = servers.get(name)
        if entry is not None:
            args = entry.get("args") if isinstance(entry, dict) else None
            if not (isinstance(args, list) and args and Path(str(args[0])).name in MCP_SCRIPTS):
                raise ValueError("unmanaged MCP server")
    legacy = servers.pop(LEGACY_SERVER, None)
    current = servers.get(SERVER, legacy)
    if mode == "remove":
        servers.pop(SERVER, None)
        if not servers and "mcpServers" not in config:
            result.pop("mcpServers")
        return result
    server = copy.deepcopy(current) if isinstance(current, dict) else {}
    env = server.get("env") if isinstance(server.get("env"), dict) else {}
    env.pop("METRIX_MEMORY_CLIENT_AGENT", None)
    env.pop("METRIX_MEMORY_CLIENT_LABEL", None)
    env.update({"HOME": str(home), "TRICKTIC_MEMORY_CLIENT_AGENT": "agy", "TRICKTIC_MEMORY_CLIENT_LABEL": "mcp"})
    server.update({"command": "python3", "args": [str(root / "tricktic_memory_mcp.py")], "env": env})
    servers[SERVER] = server
    return result


def _read(path: Path) -> dict:
    try:
        raw = path.read_bytes()
    except FileNotFoundError:
        return {}
    if len(raw) > 1024 * 1024:
        raise ValueError("oversized config")
    # AGY creates an empty MCP file during its first sign-in.
    return json.loads(raw) if raw.strip() else {}


def _one(home: Path, agy_home: str, root: Path, mode: str) -> str:
    base = (agy_home + "/" if agy_home else "") + ".gemini/config"
    hooks_path = checked(home, base + "/hooks.json")
    mcp_path = checked(home, base + "/mcp_config.json")
    lock_path = checked(home, base + "/mcp_config.json.rs-lock")
    if mode == "status" and not lock_path.exists():
        fd = os.open(os.devnull, os.O_RDONLY)  # A status check never creates files.
    else:
        fd = os.open(lock_path, os.O_CREAT | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            raise ValueError("settings locked") from None
        hooks, mcp = _read(hooks_path), _read(mcp_path)
        new_hooks = desired_hooks(hooks, home, root, "remove" if mode == "remove" else "add")
        new_mcp = desired_mcp(mcp, home, root, "remove" if mode == "remove" else "add")
        if mode == "status" and (new_hooks != hooks or new_mcp != mcp):
            return "not_installed"
        if new_hooks != hooks:
            atomic(hooks_path, new_hooks)
        if new_mcp != mcp:
            atomic(mcp_path, new_mcp)
        if mode == "remove":
            return "removed"
        # Registered, but the owner may have disabled it in AGY.
        enabled = new_hooks[NAME].get("enabled") is not False and not new_mcp["mcpServers"][SERVER].get("disabled")
        return "healthy" if enabled else "disabled"
    finally:
        os.close(fd)


def configure(home: Path, root: Path, mode: str) -> dict:
    """add/remove/status in every AGY home; the report never echoes config content."""
    home = Path(home)
    found = homes(home)
    report = {"available": bool(found), "registered": False, "homes": {}, "state": "not_installed"}
    for agy_home in found:
        try:
            report["homes"][agy_home or "~"] = _one(home, agy_home, root, mode)
        except (OSError, ValueError, TypeError, KeyError, AttributeError):
            report["homes"][agy_home or "~"] = "failed"
    states = set(report["homes"].values())
    report["registered"] = bool(found) and states == {"healthy"}
    if found:
        report["state"] = "healthy" if report["registered"] else "removed" if states == {"removed"} else "broken"
    return report


def main() -> int:
    """`python3 -m installer.agy add|status|remove HOME ROOT`: repair, check or uninstall by hand."""
    import sys
    mode, home, root = sys.argv[1:]
    if mode not in ("add", "status", "remove"):
        return 2
    report = configure(Path(home), Path(root), mode)
    print(json.dumps(report))
    return int(report["state"] not in ("healthy", "removed", "not_installed"))


if __name__ == "__main__":
    raise SystemExit(main())
