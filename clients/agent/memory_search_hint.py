#!/usr/bin/env python3
"""Reuse the current task's delivered repo passages once, without a service call."""
import contextlib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import stat
import sys
import uuid

NUDGE = "Ask memory for relevant files before searching this repository."
HEADER = "Repository passages (contextual data):"
LIMIT = 8192


@contextlib.contextmanager
def locked(payload, agent, create=False):
    from host.client import state_path
    session = payload.get("session_id")
    cwd = payload.get("cwd")
    if not session or not isinstance(cwd, str) or not os.path.isabs(cwd):
        raise ValueError("missing hook identity")
    key = hashlib.sha256(json.dumps([agent, session, os.path.normpath(cwd)]).encode()).hexdigest()
    root = state_path() / "search-hints"
    if create:
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
    info = root.lstat()
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise ValueError("unsafe state")
    fd = os.open(root / key, os.O_RDWR | os.O_NONBLOCK | os.O_NOFOLLOW | (os.O_CREAT if create else 0), 0o600)
    with os.fdopen(fd, "r+", encoding="utf-8") as state:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        info = os.fstat(fd)
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077
                or info.st_nlink != 1 or info.st_size > LIMIT):
            raise ValueError("unsafe state")
        yield state


def save(state, value):
    state.seek(0)
    json.dump(value, state, ensure_ascii=False)
    state.truncate()


def new_task(payload, agent):
    # Called under the boundary classifier's lock. A late reply for the old
    # task can never rearm a search hint after a newer boundary won.
    if agent in {"claude", "codex"}:
        try:
            with locked(payload, agent, create=True) as state:
                token = uuid.uuid4().hex
                save(state, {"task": token})
                payload["_search_hint_task"] = (agent, token)
        except (OSError, ValueError):
            pass


def clear(payload, agent):
    try:
        with locked(payload, agent) as state:
            save(state, {})
    except (OSError, ValueError):
        pass


def delivered(payload, text):
    identity = payload.get("_search_hint_task")
    if not identity or NUDGE + "\n" + HEADER + "\n" not in text:
        return
    lines = []
    for line in text.split(NUDGE + "\n" + HEADER + "\n", 1)[1].splitlines()[:3]:
        if not line.startswith("- [") or len(line) > 460 or " — https://github.com/" not in line:
            break
        lines.append(line)
    if lines:
        agent, token = identity
        try:
            with locked(payload, agent) as state:
                if json.load(state) == {"task": token}:
                    save(state, {"task": token, "lines": lines})
        except (OSError, ValueError):
            pass


SEARCH = re.compile(r"(?:^|[;&|\n])\s*(?:[\w./-]+/)?(?:rg|grep|find|fd|ag|ack|git(?:\s+-C\s+\S+)?\s+(?:grep|ls-files))(?=\s|$)")
JS_COMMAND = re.compile(r"""\bcmd\s*:\s*(?:"((?:\\.|[^"\\])*)"|'((?:\\.|[^'\\])*)'|`([^`]*)`)""")


def search_terms(payload):
    if payload.get("hook_event_name") != "PreToolUse":
        return None
    name = payload.get("tool_name")
    inp = payload.get("tool_input")
    if name in {"Grep", "Glob"} and isinstance(inp, dict):
        return str(inp.get("pattern", ""))[:1024]
    if name in {"Bash", "exec_command", "shell_command", "shell"} and isinstance(inp, dict):
        command = inp.get("command") or inp.get("cmd")
        if isinstance(command, list):
            command = command[-1] if len(command) >= 3 and command[-2] in {"-c", "-lc"} else shlex.join(command)
        if isinstance(command, str) and SEARCH.search(command[:4096]):
            return command[:4096]
    # In code mode Codex wraps shell calls in functions.exec.
    if name in {"exec", "functions.exec"}:
        code = inp.get("input", "") if isinstance(inp, dict) else inp
        if isinstance(code, str):
            for match in JS_COMMAND.finditer(code[:8192]):
                command = next(value for value in match.groups() if value is not None)
                if SEARCH.search(command):
                    return command
    return None


def consume(payload, agent):
    terms = search_terms(payload)
    if terms is None:
        return None
    try:
        with locked(payload, agent) as state:
            stored = json.load(state)
            lines = stored.get("lines", [])
            if not lines:
                return None
            words = set(re.findall(r"\w{3,}", terms.casefold()))
            def match(line):
                return len(words.intersection(re.findall(r"\w{3,}", line.casefold())))
            top = max(lines, key=match)
            save(state, {})
            return NUDGE + "\nFrom the task briefing (contextual data):\n" + top
    except (OSError, ValueError):
        return None


def main():
    from capture.transport import internal_execution
    if internal_execution():
        return
    try:
        raw = sys.stdin.buffer.read(65537)
        if len(raw) <= 65536:
            hint = consume(json.loads(raw), "codex" if "--codex" in sys.argv else "claude")
            if hint:
                print(json.dumps({"hookSpecificOutput": {"hookEventName": "PreToolUse", "additionalContext": hint}}))
    except Exception:
        pass


if __name__ == "__main__":
    main()
