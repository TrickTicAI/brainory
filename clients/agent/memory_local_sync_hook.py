#!/usr/bin/env python3
"""Fail-silent PostToolUse sync; retries retain paths and guards, never bodies."""
import json
import sys
from pathlib import Path
from capture.transport import ClientError, internal_execution
from local_sync.transport import LocalClient
from local_sync.client import prepare, apply
from local_sync.state import State


def event_paths(payload):
    if str(payload.get("hook_event_name", "")).lower() != "posttooluse" or str(payload.get("tool_name", "")).lower() not in {"edit", "write", "multiedit", "notebookedit"}:
        return []
    tool = payload.get("tool_input")
    if not isinstance(tool, dict):
        return []
    inputs = [tool, *(tool.get("edits") or [])[:32]]
    paths = set()
    for entry in inputs:
        if isinstance(entry, dict):
            for name in ("file_path", "notebook_path", "path"):
                value = entry.get(name)
                if isinstance(value, str) and value:
                    path = Path(value).expanduser()
                    if not path.is_absolute():
                        path = Path(payload.get("cwd", "/"))/path
                    paths.add(str(path))
    return sorted(paths)[:32]


def process(payload, client, state):
    paths = event_paths(payload)
    if not paths:
        return
    roots = client.request("/local-sync/roots")["roots"]
    for path in paths:
        root = next((r for r in roots if Path(path).parent == Path(r["directory"])), None)
        if root is None:
            continue
        try:
            body, receipt = prepare(client, root, path)
            try:
                apply(client, body)
            except ClientError as error:
                if error.retryable:
                    state.enqueue(client, root, path, receipt[0], receipt[1])
        except (ClientError, OSError):
            pass
    state.drain(client, roots)


def process_host(payload):
    """EX-15: no ADE local-memory credential; the host credential syncs."""
    from local_sync import host
    paths = [p for p in event_paths(payload) if host.memory_directory(p) is not None]
    if not paths:
        return
    state = host.state()
    try:
        with state.locked():
            # EX-79: a folder whose notes were imported is no longer a live source.
            paths = [p for p in paths if not state.imported(host.memory_directory(p))]
            if paths:
                host.sync_paths(paths, state)
    finally:
        state.close()


def main():
    if internal_execution():
        return 0
    try:
        raw = sys.stdin.buffer.read(65537)
        if len(raw) > 65536:
            return 0
        payload = json.loads(raw)
        if not event_paths(payload):
            return 0
        from local_sync import host
        if host.available():
            process_host(payload)
            return 0
        state = State()
        try:
            with state.locked():
                process(payload, LocalClient(), state)
        finally:
            state.close()
    except Exception:
        pass
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
