# Extracted from Metrix 2f02e08c; config version and owner trust remain authoritative.
import copy
import json
import os
from pathlib import Path
import shlex
import shutil
import signal
import subprocess
import sys
try:
    from installer.builtin import codex_feature
except ImportError:  # Run as a script from the bundle's installer folder.
    from builtin import codex_feature


class CodexUnavailable(Exception):
    pass


# Earlier releases pointed Codex at the shared script, bare and then behind an
# `env` prefix. Recognise those so an upgrade replaces its own handler instead
# of adding a second one that recalls twice per prompt.
OWNED_SCRIPTS = {"codex_session_hook.py", "memory_session_hook.py", "memory_search_hint.py"}


def desired_hooks(root, specs):
    # ADR-128: each host's owner trusted this exact string. It must stay
    # byte-identical across releases; see scripts/memory/fixtures/codex-hook-contract.json.
    return {spec["event"]: {"hooks": [{"type": "command", "timeout": spec.get("timeout", 600), "command": shlex.join([
        "python3", str(root / spec["script"]), *spec.get("args", [])])}]}
        for spec in specs if "codex" in spec.get("clients", ["claude"])}


def owned_handler(handler):
    # Match the executable script argument, never a substring in arbitrary text.
    if handler.get("type") != "command":
        return False
    try:
        args = shlex.split(handler.get("command", ""))
    except ValueError:
        return False
    if args and args[0] == "env":
        args = args[1:]
        while args and "=" in args[0]:
            args = args[1:]
    return (len(args) >= 2 and Path(args[0]).name in {"python", "python3"}
            and Path(args[1]).name in OWNED_SCRIPTS)


def edits_for(config, expected, remove=False, pin_memories=False):
    edits = []
    # EX-79: Codex's own memories stay off, pinned in the owner's config so a
    # changed vendor default cannot turn them on. Removal leaves the pin.
    features = config.get("features", {})
    if pin_memories and not remove and (not isinstance(features, dict) or features.get("memories") is not False):
        edits.append({"keyPath": "features.memories", "value": False, "mergeStrategy": "replace"})
    hooks = config.get("hooks", {})
    for event, desired in expected.items():
        original = hooks.get(event, [])
        entries = []
        inserted = False
        for original_entry in original:
            entry = copy.deepcopy(original_entry)
            handlers = entry.get("hooks", [])
            if any(owned_handler(handler) for handler in handlers):
                # Reuse a dedicated memory slot so other hooks keep their order.
                if all(owned_handler(handler) for handler in handlers):
                    if not remove and not inserted:
                        entries.append(desired)
                        inserted = True
                    continue
                entry["hooks"] = [h for h in handlers if not owned_handler(h)]
            entries.append(entry)
        if not remove and not inserted:
            entries.append(desired)
        if entries != original:
            edits.append({"keyPath": "hooks." + event, "value": entries,
                          "mergeStrategy": "replace"})
    # The same version-checked native writer owns only this memory MCP entry.
    servers = copy.deepcopy(config.get("mcp_servers", {}))
    if not isinstance(servers, dict):
        raise ValueError("invalid MCP configuration")
    # Earlier installs named the entry metrix-memory: rename it, keeping the
    # owner's options, so Codex never lists the memory tools twice.
    legacy = servers.pop("metrix-memory", None)
    if remove:
        servers.pop("tricktic-memory", None)
    else:
        first = next(iter(expected.values()))["hooks"][0]["command"]
        root = Path(shlex.split(first)[1]).parent
        entry = servers.setdefault("tricktic-memory", legacy if isinstance(legacy, dict) else {})
        entry.setdefault("tool_timeout_sec", 90)  # Two deliberate lookup legs plus admission.
        entry.update({"command": "python3", "args": [str(root / "tricktic_memory_mcp.py")]})
    if servers != config.get("mcp_servers", {}):
        edits.append({"keyPath": "mcp_servers", "value": servers, "mergeStrategy": "replace"})
    return edits


def owned_listed_hooks(result, expected, config_path):
    events = {event[0].lower() + event[1:] for event in expected}
    return [hook for row in result.get("data", []) for hook in row.get("hooks", [])
            if hook.get("sourcePath") == str(config_path)
            and hook.get("eventName") in events
            and owned_handler({"type": hook.get("handlerType", "command"),
                               "command": hook.get("command", "")})]


def trust_reset(result, expected, config_path):
    # Codex keys trust by source, event, and handler position and checks the
    # definition hash, so editing a trusted memory slot needs the owner again.
    # Read Codex's own verdict; never compute or write its hash.
    return any(hook.get("trustStatus") == "trusted"
               for hook in owned_listed_hooks(result, expected, config_path))


def hook_health(result, expected, config_path):
    rows = result.get("data", [])
    if not rows or any(row.get("errors") for row in rows):
        return "broken", "codex hook inspection failed; repair or update Codex"
    hooks = [hook for row in rows for hook in row.get("hooks", [])]
    matching = []
    for event, entry in expected.items():
        matches = [hook for hook in hooks
                   if hook.get("sourcePath") == str(config_path)
                   and hook.get("eventName") == event[0].lower() + event[1:]
                   and hook.get("command") == entry["hooks"][0]["command"]
                   and hook.get("matcher") in (None, "", "*")]
        if len(matches) != 1:
            return "broken", "codex memory hook registration is missing or stale"
        matching.extend(matches)
    # A leftover older handler would run memory a second time on every prompt.
    if len(owned_listed_hooks(result, expected, config_path)) != len(matching):
        return "broken", "codex memory hook registration is missing or stale"
    if any(hook.get("trustStatus") not in {"trusted", "managed"} for hook in matching):
        return "broken", "codex hooks await owner trust; open /hooks in Codex"
    if any(not hook.get("enabled") for hook in matching):
        return "broken", "codex memory hooks are disabled; review /hooks and feature policy"
    return "healthy", None


def run(mode, home, root, specs):
    if mode not in {"add", "remove", "check", "status"}:
        raise ValueError("unknown Codex hook action")
    config_path = home / ".codex/config.toml"
    binary = shutil.which("codex")
    # A removal with no owned handlers is a no-op even on an older CLI that
    # lacks app-server. On Python <3.11 defer parsing to Codex as usual.
    if config_path.exists():
        try:
            import tomllib
        except ImportError:
            pass
        else:
            config = tomllib.loads(config_path.read_text(encoding="utf-8"))
            if mode == "remove" and not edits_for(config, desired_hooks(root, specs), remove=True):
                return {"available": binary is not None, "registered": False, "changed": False,
                        "state": "not_installed", "reason": "codex memory hooks are not installed"}
    if binary is None:
        if config_path.exists():
            raise ValueError("Codex CLI unavailable for existing configuration")
        return {"available": False, "registered": False, "changed": False,
                "state": "not_installed", "reason": "Codex CLI is not installed"}
    if mode in {"check", "status", "remove"} and not config_path.exists():
        return {"available": True, "registered": False, "changed": False,
                "state": "not_installed", "reason": "codex memory hooks are not installed"}
    if mode == "add":
        config_path.parent.mkdir(parents=True, exist_ok=True)
    expected = desired_hooks(root, specs)
    if set(expected) not in ({"SessionStart", "UserPromptSubmit"}, {"SessionStart", "UserPromptSubmit", "PreToolUse"}):
        raise ValueError("invalid manifest")
    # Only a Codex that has the feature gets the pin; an older one would not
    # know the key.
    pin = mode != "remove" and codex_feature(binary, home) is not None
    # Ignore an ambient session-specific CODEX_HOME. No model session is started.
    process = subprocess.Popen([binary, "app-server", "--stdio"],
        cwd=home, env={**os.environ, "HOME": str(home), "CODEX_HOME": str(config_path.parent)},
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        text=True, encoding="utf-8")
    request_id = 0
    def rpc(method, params):
        nonlocal request_id
        request_id += 1
        process.stdin.write(json.dumps({"id": request_id, "method": method, "params": params}) + "\n")
        process.stdin.flush()
        while True:
            line = process.stdout.readline(2 * 1024 * 1024)
            if not line:
                raise CodexUnavailable()
            if not line.endswith("\n"):
                raise ValueError("invalid Codex response")
            response = json.loads(line)
            if response.get("id") == request_id:
                if "error" in response:
                    raise ValueError("Codex request failed")
                return response["result"]
    try:
        rpc("initialize", {"clientInfo": {"name": "tricktic-memory-installer", "version": "1"},
                           "capabilities": {"experimentalApi": True}})
        data = rpc("config/read", {"includeLayers": True})
        layer = next(layer for layer in data["layers"]
                     if layer["name"].get("type") == "user"
                     and layer["name"].get("file") == str(config_path)
                     and not layer["name"].get("profile"))
        edits = edits_for(layer["config"], expected, remove=mode == "remove", pin_memories=pin)
        changed = bool(edits) and mode in {"add", "remove"}
        reset = changed and mode == "add" and trust_reset(
            rpc("hooks/list", {"cwds": [str(home)]}), expected, config_path)
        if changed:
            rpc("config/batchWrite", {"filePath": str(config_path), "edits": edits,
                                     "expectedVersion": layer["version"]})
        registered = mode != "remove" and (not edits or changed)
        if mode == "status" and data.get("config", {}).get("features", {}).get("hooks") is False:
            state, reason = "broken", "codex memory hooks are disabled; review /hooks and feature policy"
        elif mode == "status":
            state, reason = hook_health(rpc("hooks/list", {"cwds": [str(home)]}), expected, config_path)
        else:
            state, reason = ("healthy", None) if registered else ("not_installed", "codex memory hooks are not installed")
        return {"available": True, "registered": registered, "changed": changed,
                "trust_reset": reset, "state": state, "reason": reason}
    finally:
        process.terminate()
        try:
            process.wait(timeout=1)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        process.stdin.close()
        process.stdout.close()


def main():
    # Linux/WSL is the supported memory-client platform. Bound slow/broken CLIs
    # and suppress all raw exception/config/RPC text (it can contain secrets).
    def timeout(*_):
        raise TimeoutError()
    signal.signal(signal.SIGALRM, timeout)
    signal.alarm(8)
    try:
        mode, home, root, specs = sys.argv[1:]
        print(json.dumps(run(mode, Path(home), Path(root), json.loads(specs))))
    except CodexUnavailable:
        # Installing the shared client may still serve Claude on an older Codex.
        # Surface the unsupported component; never claim hooks were installed.
        print(json.dumps({"available": True, "registered": False, "changed": False,
                          "state": "broken", "reason": "codex hook API unavailable; update Codex"}))
        return 1 if sys.argv[1] == "remove" else 0
    except Exception:
        print(json.dumps({"available": True, "registered": False, "changed": False,
                          "state": "broken", "reason": "codex hook configuration unavailable; repair or update Codex"}))
        return 1
    finally:
        signal.alarm(0)
    return 0


if __name__ == "__main__":
    sys.exit(main())
