#!/usr/bin/env python3
"""AGY lifecycle hooks: memory before each prompt, capture when a turn stops.

AGY's global `hooks.json` runs `python3 agy_hook.py --home <owner home> <Event>`
from its config directory with AGY's own HOME (the Snap app-data home on
memory-host), so the owner's home is named explicitly. The payload carries
`conversationId`, `workspacePaths` and `transcriptPath`, not the prompt.

- PreInvocation (before every model call): the newest user request is read
  from the transcript. A new request gets this project's and global memory
  (or a context pack for a task id or board unit); later model calls of the
  same turn get the same text again, because AGY's injected message is
  ephemeral. A conversation's first call also closes idle sessions.
- Stop (the turn ended): the new transcript span is captured as a checkpoint.
  AGY has no session-end event; a session idle for 15 minutes is closed by the
  next session's sweep.

Hooks always answer AGY's neutral result and never print errors, credentials,
private paths or upstream text.
"""
import json
import os
from pathlib import Path
import stat
import sys
import time
import uuid

NEUTRAL = {"PreInvocation": {}, "Stop": {"decision": ""}}
MAX_TEXT = 2000
TURN_STATE_DAYS = 7


def owner_home(argv):
    """The owner's home named by the installer; it must be this user's directory."""
    if "--home" not in argv:
        return None
    home = Path(argv[argv.index("--home") + 1])
    info = home.lstat()
    if not home.is_absolute() or not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid():
        raise ValueError("home_denied")
    return home


def session(payload):
    """The client's session payload for an AGY hook payload."""
    conversation = str(uuid.UUID(str(payload.get("conversationId"))))
    paths = payload.get("workspacePaths")
    cwd = paths[0] if isinstance(paths, list) and paths and isinstance(paths[0], str) and os.path.isabs(paths[0]) else None
    return {"session_id": conversation, "transcript_path": payload.get("transcriptPath"),
            "cwd": cwd or str(Path.home())}


def _turns(source):
    from host.client import state_path
    root = state_path() / "agy-turns"
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    info = root.lstat()
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise ValueError("unsafe_state")
    return root, root / (source + ".json")


def _save(path, value):
    temp = path.with_name(f".{path.name}.{os.getpid()}")
    fd = os.open(temp, os.O_CREAT | os.O_EXCL | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "w") as out:
        json.dump(value, out)
    os.replace(temp, path)


def _prune(root, now):
    for old in root.glob("*.json"):
        try:
            if now - old.stat().st_mtime > TURN_STATE_DAYS * 86400:
                old.unlink()
        except OSError:
            pass


def pre_invocation(payload):
    from capture.agy import latest_request
    from capture.redaction import redact_secret_spans
    from capture.transport import ClientError
    from host import capture
    from host.hook import session as prompt_context
    s = session(payload)
    path, _ = capture.transcript(s, "agy")
    root, turn_path = _turns(capture.source_id("agy", s["session_id"]))
    try:
        turn = json.loads(turn_path.read_text())
    except (OSError, ValueError):
        turn = None
    if turn is None:
        # A new conversation: remember it and close sessions that went idle.
        capture.note_session({**s, "hook_event_name": "SessionStart"}, "agy")
        try:
            capture.sweep(skip=capture.source_id("agy", s["session_id"]))
        except (ClientError, OSError, ValueError):
            pass
        _prune(root, time.time())
        turn = {}
    before = payload.get("initialNumSteps")
    found = latest_request(path, before if type(before) is int else None)
    if found is None:
        _save(turn_path, turn)
        return None
    step, prompt = found
    if turn.get("step") == step:
        text = turn.get("text")
    else:
        # Before the lookup: the other model calls of this prompt never ask again.
        _save(turn_path, {"step": step, "text": None})
        asked = payload["_asked"] = {**s, "hook_event_name": "UserPromptSubmit", "prompt": prompt}
        text = prompt_context(asked, "agy", confirms=True)
        text = redact_secret_spans(text[:MAX_TEXT])[0] if text else None
        _save(turn_path, {"step": step, "text": text})
        payload["_answered"] = True
    return {"injectSteps": [{"ephemeralMessage": text}]} if text else None


def settle(payload, printed):
    """Records whether the answer to this prompt's lookup reached the agent."""
    asked = payload.get("_asked") if isinstance(payload, dict) else None
    if asked is None:
        return
    from automatic_context import settle_task
    from host import instructions
    answered = printed and payload.get("_answered") is True
    settle_task(asked, answered)
    if answered:
        instructions.shown(asked)


def stop(payload):
    from host import capture
    capture.capture({**session(payload), "hook_event_name": "Stop"}, "agy")


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    event = argv[-1] if argv else ""
    result, payload = NEUTRAL.get(event, {}), None
    try:
        home = owner_home(argv)
        if home is not None:
            os.environ["HOME"] = str(home)  # Before anything resolves the home.
        from capture.transport import internal_execution
        if event in NEUTRAL and not internal_execution():
            raw = sys.stdin.buffer.read(65537)
            payload = json.loads(raw) if len(raw) <= 65536 else None
            from host.client import available
            if isinstance(payload, dict):
                payload.pop("_asked", None)  # Only `pre_invocation` sets it.
            if isinstance(payload, dict) and available():
                if event == "PreInvocation":
                    result = pre_invocation(payload) or result
                else:
                    stop(payload)
    except Exception:
        pass  # A failure leaves the prompt without memory context.
    printed = False
    try:
        print(json.dumps(result), flush=True)
        printed = True
    except BrokenPipeError:
        pass
    finally:
        try:
            settle(payload, printed)
        except Exception:
            pass  # Not recorded as shown: the next prompt asks again.
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
