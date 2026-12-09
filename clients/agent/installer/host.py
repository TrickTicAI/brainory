"""Install a verified bundle in a host home with its host credential.

Runs only after host_install.py verified the bundle's digest, allowlist and
size. Writes the private host credential, the immutable version and the native
registrations (Claude Code, Codex, Muse, AGY, agents without an adapter and the
instructions section), with Claude Code's and Codex's own memories switched off. Replacing the Metrix client is an explicit choice that
keeps the old copy beside it for rollback.
"""
import fcntl
import os
from pathlib import Path
import stat
import time
from .files import checked, atomic
from .main import HOST_CONFIG, LEGACY_ACTIVE, bundle
from .native import configure


def set_aside_metrix(home):
    """Move an unmanaged (Metrix) client directory aside; returns its new name."""
    active = home / LEGACY_ACTIVE
    if active.is_symlink() or not active.exists():
        return None
    # Only the parent must be private: the copy is renamed, never read or run.
    checked(home, str(Path(LEGACY_ACTIVE).parent), True)
    info = active.lstat()
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid():
        raise ValueError("unmanaged_install")
    backup = active.with_name(f"memory-client.metrix-{int(time.time())}")
    os.rename(active, backup)
    return backup.name


def install(home, files, credential, url, replace_metrix=False):
    home = Path(home)
    lock = checked(home, ".local/state/tricktic-memory/install.lock")
    fd = os.open(lock, os.O_CREAT | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        moved = set_aside_metrix(home) if replace_metrix else None
        config = {"version": 1, "url": url, "token": credential["token"],
                  "credential_id": credential["credential_id"], "expires_at": int(credential["expires_at"])}
        atomic(checked(home, HOST_CONFIG), config)
        # The replaced client's path stays the registered one, as Metrix had it.
        root, digest = bundle(home, files, keep_legacy=moved is not None)
        components = configure(home, root, "add", replace_metrix)
        good = all(c["state"] in {"healthy", "unsupported"} for c in components.values())
        from . import agents, builtin
        return {"bundle_revision": digest, "metrix_set_aside": moved, "components": components,
                "instructions": agents.instructions(home, "status"), "agent_mcp": agents.mcp(home, root, "status"),
                "builtin_memory": builtin.states(home),
                "overall_state": "healthy" if good else "misconfigured"}
    finally:
        os.close(fd)
