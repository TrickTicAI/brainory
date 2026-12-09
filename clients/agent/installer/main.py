"""Install/repair is restartable. Credential removal precedes native cleanup."""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pwd
import stat
import time
import urllib.parse
import uuid
from .files import checked, read, atomic
from .native import configure

CONFIG = ".config/remote-session/memory-client.json"
STATE = ".local/state/remote-session/memory-install.json"
ACTIVE = ".local/share/tricktic-memory/memory-client"
# Installs made before the TrickTic names linked the client here. Their agent
# registrations, and the Codex hook trust the owner gave them, name this path,
# so an upgrade keeps it in use (and keeps ACTIVE linked to the same version).
LEGACY_ACTIVE = ".local/share/metrix/memory-client"
CLI = "tricktic-mem"
# The earlier command name: kept on upgrade as an alias of CLI, never created.
LEGACY_CLI = "metrix-mem"
HOST_CONFIG = ".config/tricktic-memory/host-client.json"
# Every refusal this installer raises itself. Only these reach a report; any
# other error, whose text may carry paths or content, stays repair_required.
REASONS = frozenset({
    "binding_conflict", "bundle_corrupt", "invalid_credential", "invalid_path",
    "oversized_config", "owner_home_denied", "profile_limit", "stale_command",
    "unmanaged_cli", "unmanaged_install", "unsafe_credential", "unsafe_directory",
    "unsafe_file", "unsafe_owner", "unsafe_symlink", "unsupported_client",
    "unsupported_command"})


def refusal(error):
    """The reason code a runner may print for a failed apply(); never its text."""
    code = error.args[0] if type(error) is ValueError and len(error.args) == 1 else None
    return code if isinstance(code, str) and code in REASONS else "repair_required"


def identity(home, requested):
    info = home.lstat()
    account = pwd.getpwuid(os.getuid()).pw_name
    if (not stat.S_ISDIR(info.st_mode) or stat.S_ISLNK(info.st_mode)
            or info.st_uid != os.getuid() or info.st_mode & 0o022
            or requested != {"path": str(home), "account": account, "uid": os.getuid()}):
        raise ValueError("owner_home_denied")
    return account


def revision(files):
    return hashlib.sha256(json.dumps(files, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def bundle(home, files, keep_legacy=False):
    """Link the verified version; returns the path agent registrations name."""
    digest = revision(files)
    relative = ".local/share/remote-session/memory-versions/" + digest
    root = checked(home, relative, True)
    # Immutable version: never rewrite a retained version or follow its links.
    for name, content in files.items():
        path = checked(home, relative + "/" + name)
        raw = content.encode()
        if path.exists():
            if path.read_bytes() != raw:
                raise ValueError("bundle_corrupt")
        else:
            atomic(path, raw)
            if name == CLI:
                path.chmod(0o700)
    versions = home / ".local/share/remote-session/memory-versions"
    legacy = home / LEGACY_ACTIVE
    keep_legacy = keep_legacy or legacy.is_symlink()
    if legacy.exists() and not legacy.is_symlink():
        raise ValueError("unmanaged_install")  # Another client's copy: --replace-metrix decides.
    links = []
    for relative in (ACTIVE, LEGACY_ACTIVE) if keep_legacy else (ACTIVE,):
        parent = checked(home, str(Path(relative).parent), True)
        active = parent / Path(relative).name
        if active.is_symlink() and active.resolve().parent != versions:
            raise ValueError("unmanaged_install")
        if active.exists() and not active.is_symlink():
            raise ValueError("unmanaged_install")
        links.append((parent, active))
    for parent, active in links:
        # An orphaned old managed link can be replaced without changing its target.
        link = parent / (".memory-client-" + str(os.getpid()))
        try:
            link.symlink_to(root)
            os.replace(link, active)
        finally:
            link.unlink(missing_ok=True)
    bin_dir = checked(home, ".local/bin", True)
    target = home / ACTIVE / CLI
    cli = bin_dir / CLI
    if cli.is_symlink() and Path(os.readlink(cli)) != target:
        raise ValueError("unmanaged_cli")
    if cli.exists() and not cli.is_symlink():
        raise ValueError("unmanaged_cli")
    # The old name keeps working where an earlier install linked it: it now
    # names the same command. Anything else under that name is left alone.
    alias = bin_dir / LEGACY_CLI
    owned = {home / LEGACY_ACTIVE / LEGACY_CLI, home / LEGACY_ACTIVE / CLI, target}
    commands = [cli] + ([alias] if alias.is_symlink() and Path(os.readlink(alias)) in owned else [])
    for path in commands:
        temp_cli = bin_dir / (".memory-cli-" + str(os.getpid()))
        try:
            temp_cli.symlink_to(target)
            os.replace(temp_cli, path)
        finally:
            temp_cli.unlink(missing_ok=True)
    return home / (LEGACY_ACTIVE if keep_legacy else ACTIVE), digest


def active_root(home):
    """The client path registrations name: the earlier one where it is in use."""
    legacy = home / LEGACY_ACTIVE
    return legacy if legacy.is_symlink() else home / ACTIVE


def apply(home, request, files):
    account = identity(home, request["home"])
    if request["version"] != 1 or request["action"] not in {
            "install", "repair", "refresh", "rotate", "revoke"}:
        raise ValueError("unsupported_command")
    lock = checked(home, ".local/state/remote-session/memory-install.lock")
    fd = os.open(lock, os.O_CREAT | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return locked(home, account, request, files)
    finally:
        os.close(fd)


def locked(home, account, r, files):
    state_path = checked(home, STATE)
    state = read(state_path, {})
    config_path = checked(home, CONFIG)
    config = read(config_path, {})
    if config and config_path.stat().st_mode & 0o077:
        raise ValueError("unsafe_credential")
    binding = str(uuid.UUID(r["binding_id"]))
    # Upgrade only on a second binding. The original spool is retained in place,
    # never opened/pruned/copied during this metadata-only atomic upgrade.
    multi = config.get("version") == 2 or bool(config and config.get("binding_id") != binding)
    if config.get("version") not in (None, 1, 2):
        raise ValueError("unsupported_client")
    envelope = config if config.get("version") == 2 else {
        "version": 2, "legacy_binding": config.get("binding_id"),
        "profiles": {config["binding_id"]: config} if config else {}}
    profiles = envelope["profiles"]
    if len(profiles) >= 32 and binding not in profiles:
        raise ValueError("profile_limit")
    config = profiles.get(binding, {}) if multi else config
    states = state if state.get("version") == 2 else {
        "version": 2, "profiles": {state["binding_id"]: state} if state else {}}
    state = states["profiles"].get(binding, {})
    def save_config(value):
        def write(value):
            if len((json.dumps(value, sort_keys=True) + "\n").encode()) > 65536:
                raise ValueError("oversized_config")
            atomic(config_path, value)
        if multi:
            if value:
                profiles[binding] = value
            else:
                profiles.pop(binding, None)
            if profiles:
                write(envelope)
            else:
                config_path.unlink(missing_ok=True)
        elif value:
            write(value)
        else:
            config_path.unlink(missing_ok=True)
    def save_state(value):
        states["profiles"][binding] = value
        atomic(state_path, states if multi or len(states["profiles"]) > 1 else value)
    if (state.get("client_id", r["client_id"]) != r["client_id"] or
            state.get("generation", 0) > r["generation"]):
        raise ValueError("stale_command")
    action = r["action"]
    root = active_root(home)
    digest = None
    cleanup = False
    if action != "refresh":
        # A crash now leaves a durable pending generation for an identical repair.
        save_state({"client_id": r["client_id"], "binding_id": r["binding_id"],
               "generation": r["generation"], "request_id": r["request_id"], "complete": False})
    if action in {"install", "repair", "rotate"}:
        c = r["credential"]
        url = urllib.parse.urlsplit(c["origin"])
        if (url.username or url.password or url.query or url.fragment or url.path not in ("", "/")
                or not (url.scheme == "https" or url.scheme == "http" and
                        url.hostname in {"localhost", "127.0.0.1", "::1"})
                or c["expires_at"] <= int(time.time()) or not c["token"].startswith("rsm_")):
            raise ValueError("invalid_credential")
        if config.get("binding_id", r["binding_id"]) != r["binding_id"]:
            raise ValueError("binding_conflict")
        root, digest = bundle(home, files)
        config.update({"version": 1, "url": c["origin"], "token": c["token"],
                       "credential_id": c["id"], "binding_id": r["binding_id"],
                       "client_id": r["client_id"], "expires_at": c["expires_at"],
                       "policy": r["fence"]})
        config.setdefault("workspaces", {})
        config.setdefault("transcript_roots", [])
        if "workspaces" in r:
            config["workspaces"] = r["workspaces"]
        if "transcript_roots" in r:
            config["transcript_roots"] = r["transcript_roots"]
        save_config(config)
        components = configure(home, root, "add")
    elif action == "revoke":
        save_config({})
        local_config = checked(home, ".config/remote-session/local-memory-client.json")
        local_credential = read(local_config, {})
        if local_credential.get("binding_id") == r["binding_id"]:
            local_config.unlink(missing_ok=True)
        config = {}
        # The shared capture lock prevents teardown racing a native hook.
        from capture.state import State
        capture_relative = ".local/state/remote-session/memory-capture"
        if multi and envelope.get("legacy_binding") != binding:
            capture_relative += "-profiles/" + binding
        capture_root = checked(home, capture_relative, True)
        state = State(capture_root)
        try:
            with state.locked():
                state.db.execute("DELETE FROM outbox")
                state.db.execute("DELETE FROM boundaries")
                if state.db.execute("SELECT name FROM sqlite_master WHERE type='table' AND name='recall_routes'").fetchone():
                    state.db.execute("DELETE FROM recall_routes")
        finally:
            state.close()
        from local_sync.state import State as LocalState
        local_root = checked(home, ".local/state/remote-session/local-memory", True)
        local_state = LocalState(local_root)
        try:
            with local_state.locked():
                local_state.db.execute("DELETE FROM local_retries WHERE json_extract(metadata,'$.binding_id')=?", (r["binding_id"],))
                if local_credential.get("binding_id") == r["binding_id"]:
                    local_state.db.execute("DELETE FROM local_dispositions")
        finally:
            local_state.close()
        # Cleanup is reported separately; unsupported layouts are not success.
        # A host credential (EX-11 host switch) still serves every session in
        # this home through the same registrations: only its own undo removes them.
        host = (home / HOST_CONFIG).exists()
        components = configure(home, root, "remove") if root.exists() and not (multi and profiles) and not host else {}
        cleanup = not any(c["state"] == "failed" for c in components.values())
    else:
        if root.is_symlink():
            target = root.resolve(strict=True)
            expected = home / ".local/share/remote-session/memory-versions"
            if target.parent != expected or target.name != revision(files):
                components = {"bundle": component("unsupported")}
            else:
                digest = target.name
                good = all(checked(home, str((target / name).relative_to(home))).read_text() == text
                           for name, text in files.items())
                components = configure(home, root, "status") if good else {"bundle": component("misconfigured")}
        else:
            components = {"bundle": component("not_installed")}
    installed = config.get("version") == 1 and config.get("token")
    credential_state = "healthy" if installed and config.get("expires_at", 0) > time.time() else "not_installed"
    components["credential"] = component(credential_state)
    # The expiry lets the ADE repair before a credential lapses between reports.
    components["credential"]["expires_at"] = config.get("expires_at") if installed else None
    if action == "refresh" and digest and credential_state == "healthy":
        from capture.transport import Client, ClientError
        try:
            caps = Client(config).request("/controls/capabilities")
            if caps.get("scope", {}).get("binding_id") != r["binding_id"] or not isinstance(caps.get("fence"), dict):
                raise ClientError("scope_denied")
            config["policy"] = caps["fence"]
            save_config(config)
            components["credential"]["working"] = True
        except ClientError:
            components["credential"]["working"] = False
            components["credential"]["state"] = "failed"
    overall = "revoked" if action == "revoke" else "unsupported" if digest is None and config else "healthy" if all(
        c["state"] in {"healthy", "unsupported"} for c in components.values()) else "misconfigured"
    if not config and action == "refresh":
        overall = "not_installed"
    report = {"version": 1, "client_id": r["client_id"], "binding_id": r["binding_id"],
              "generation": r["generation"], "client_home": str(home), "client_account": account,
              "checked_at": int(time.time()), "overall_state": overall, "bundle_revision": digest,
              "policy": config.get("policy"), "credential_id": config.get("credential_id"),
              "components": components, "cleanup_complete": cleanup,
              "workspaces": list(config.get("workspaces", {}).values()),
              # Sibling profiles that selection skips; their own legs are lost.
              "degraded_profiles": sorted(b for b, p in profiles.items() if b != binding
                                          and p.get("expires_at", 0) <= time.time()) if multi else []}
    if action != "refresh":
        save_state({"client_id": r["client_id"], "binding_id": r["binding_id"],
               "generation": r["generation"], "request_id": r["request_id"],
               "complete": overall in {"healthy", "revoked"}})
    return report


def component(state):
    return {"state": state, "installed": state == "healthy", "current": state == "healthy", "working": None}
