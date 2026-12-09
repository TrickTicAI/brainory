#!/usr/bin/env python3
"""Fail-silent Claude PostToolUse sync for local file memory.

Write/Edit events below ``~/.claude/projects/*/memory`` enqueue a path-only
operation in the existing bounded capture-outbox implementation. The immediate
drain writes or corrects the owner-trust Hub twin; a missing path archives it.
No local-memory body is persisted in the outbox, printed, or sent before the
shared client-side secret guard accepts it.
"""

from __future__ import annotations

import hashlib
import json
import os
import stat
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from memory_capture_hook import CaptureOutbox, _capture_state_dir  # noqa: E402
from metrix_memory_client import (  # noqa: E402
    MemoryClient,
    _claude_projects_root,
    scan_structure_for_secret,
    sync_local_memory_path,
)

# Exported by internal Metrix model executions; every memory hook exits 0
# with no output under it (EXUSE-35, see memory_session_hook.py).
INTERNAL_EXECUTION_ENV = "METRIX_INTERNAL_EXECUTION"
_EDIT_TOOLS = {"edit", "write", "multiedit", "notebookedit"}


def _event_paths(payload: dict) -> list[Path]:
    if str(payload.get("hook_event_name") or "").lower() != "posttooluse":
        return []
    if str(payload.get("tool_name") or "").lower() not in _EDIT_TOOLS:
        return []
    tool_input = payload.get("tool_input")
    if not isinstance(tool_input, dict):
        return []
    values: list[str] = []
    for key in ("file_path", "notebook_path", "path"):
        value = tool_input.get(key)
        if isinstance(value, str) and value.strip():
            values.append(value.strip())
    edits = tool_input.get("edits")
    if isinstance(edits, list):
        for edit in edits:
            value = edit.get("file_path") if isinstance(edit, dict) else None
            if isinstance(value, str) and value.strip():
                values.append(value.strip())
    cwd = Path(str(payload.get("cwd") or os.getcwd())).expanduser()
    paths = []
    for value in values:
        path = Path(value).expanduser()
        if not path.is_absolute():
            path = cwd / path
        paths.append(path.resolve(strict=False))
    return list(dict.fromkeys(paths))


def _is_local_memory_path(path: Path) -> bool:
    root = _claude_projects_root().resolve(strict=False)
    try:
        relative = path.relative_to(root)
    except ValueError:
        return False
    return (
        len(relative.parts) == 3
        and relative.parts[1] == "memory"
        and relative.parts[2] != "MEMORY.md"
        and path.suffix.lower() == ".md"
    )


def _source_revision(path: Path) -> str:
    try:
        if path.is_file():
            return hashlib.sha256(path.read_bytes()).hexdigest()
    except OSError:
        pass
    return "deleted"


def _operation(path: Path) -> dict:
    stable_path = str(path)
    path_digest = hashlib.sha256(stable_path.encode("utf-8")).hexdigest()[:24]
    revision = _source_revision(path)
    return {
        "idempotency_key": f"local-memory-sync:v1:{path_digest}:{revision[:24]}",
        "local_memory_path": stable_path,
    }


def _outbox() -> CaptureOutbox:
    configured = os.environ.get("METRIX_LOCAL_MEMORY_SYNC_STATE_DIR")
    root = Path(configured).expanduser() if configured else _capture_state_dir() / "local-memory"
    return CaptureOutbox(root, max_flush=1)


def _twin_receipt_path(outbox: CaptureOutbox, local_path: str) -> Path:
    digest = hashlib.sha256(local_path.encode("utf-8")).hexdigest()
    return outbox.root / "twins" / f"{digest}.json"


def _load_twin_item_id(outbox: CaptureOutbox, local_path: str) -> str | None:
    path = _twin_receipt_path(outbox, local_path)
    try:
        info = path.lstat()
        if not stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode):
            return None
        if hasattr(os, "getuid") and info.st_uid != os.getuid():
            return None
        os.chmod(path, 0o600)
        value = json.loads(path.read_text(encoding="utf-8"))
        item_id = (
            value.get("item_id")
            if isinstance(value, dict) and value.get("version") == 1
            else None
        )
        return item_id if isinstance(item_id, str) and item_id.startswith("mem_") else None
    except Exception:
        return None


def _save_twin_item_id(
    outbox: CaptureOutbox,
    local_path: str,
    item_id: str | None,
) -> None:
    path = _twin_receipt_path(outbox, local_path)
    directory = path.parent
    outbox._secure_dir(outbox.root)
    outbox._secure_dir(directory)
    if item_id is None:
        path.unlink(missing_ok=True)
        return
    if not item_id.startswith("mem_"):
        raise ValueError("local-memory twin receipt requires an item id")
    if path.exists() or path.is_symlink():
        existing = path.lstat()
        if not stat.S_ISREG(existing.st_mode) or stat.S_ISLNK(existing.st_mode):
            raise OSError("local-memory twin receipt is not a private file")
    temporary = path.with_name(f".{path.name}.{os.getpid()}.{time.time_ns()}.tmp")
    fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump({"version": 1, "item_id": item_id}, handle)
            handle.write("\n")
        temporary.replace(path)
        os.chmod(path, 0o600)
    finally:
        temporary.unlink(missing_ok=True)


def _deliver_operation(
    outbox: CaptureOutbox,
    client: MemoryClient,
    operation: dict,
) -> list[dict]:
    local_path = operation["local_memory_path"]
    results = sync_local_memory_path(
        client,
        local_path,
        known_item_id=_load_twin_item_id(outbox, local_path),
    )
    for result in results:
        if result.get("result") == "archived":
            _save_twin_item_id(outbox, local_path, None)
            continue
        item_id = result.get("item_id") or result.get("existing_item_id")
        if isinstance(item_id, str) and item_id.startswith("mem_"):
            _save_twin_item_id(outbox, local_path, item_id)
    return results


def record_twin_results(results: list[dict]) -> None:
    """Seed/update exact-item receipts after a one-shot CLI reconciliation."""
    outbox = _outbox()
    for result in results:
        local_path = result.get("path")
        if not isinstance(local_path, str) or not local_path:
            continue
        if result.get("result") == "archived":
            _save_twin_item_id(outbox, local_path, None)
            continue
        item_id = result.get("item_id") or result.get("existing_item_id")
        if isinstance(item_id, str) and item_id.startswith("mem_"):
            _save_twin_item_id(outbox, local_path, item_id)


def main() -> int:
    if os.environ.get(INTERNAL_EXECUTION_ENV) == "1":
        return 0
    try:
        payload = json.load(sys.stdin)
        paths = [path for path in _event_paths(payload) if _is_local_memory_path(path)]
        if not paths:
            return 0
        outbox = _outbox()
        for path in paths:
            outbox.enqueue(_operation(path), scan_structure_for_secret)
        client = MemoryClient(timeout=4.0, client_label="capture:local-memory")
        outbox.flush(
            lambda operation: _deliver_operation(outbox, client, operation),
            scan_structure_for_secret,
        )
    except Exception:
        pass
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
