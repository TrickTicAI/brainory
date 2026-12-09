"""AGY (Antigravity CLI) transcript parser: the same bounded working set as Claude.

AGY writes `brain/<conversation>/.system_generated/logs/transcript_full.jsonl`.
Each record has `step_index`, `source`, `type`, `status`, `created_at` and
`content` or `tool_calls`. A user turn is `USER_EXPLICIT`/`USER_INPUT` with the
request wrapped in `<USER_REQUEST>`; replies are `MODEL`/`PLANNER_RESPONSE`.
Step indices are not contiguous and tool results may be absent.
"""
from __future__ import annotations
import hashlib
import json
import os
import re
import stat
from pathlib import Path
from .excerpts import remember_turn
from .common import (CAPTURE_CURSOR_GUARD_BYTES, MAX_CMD_LEN, MAX_ITEMS, MAX_PATH_LEN, MAX_PROMPT_LEN,
                     MAX_USAGE_COUNT, _bounded_jsonl_records, _empty_usage, _record_tool_call,
                     _remember_prompt, _remember_unique, _resume_progress, _usage_payload)

REQUEST = re.compile(r"<USER_REQUEST>\s*(.*?)\s*</USER_REQUEST>", re.S)
EDIT_TOOLS = {"write_to_file", "replace_file_content", "multi_replace_file_content", "edit_file"}
COMMAND_TOOLS = {"run_command"}


def user_request(entry) -> str | None:
    """The user's own words in a user record, without AGY's metadata wrappers."""
    if not isinstance(entry, dict) or entry.get("type") != "USER_INPUT" or entry.get("source") != "USER_EXPLICIT":
        return None
    content = entry.get("content")
    if not isinstance(content, str):
        return None
    match = REQUEST.search(content)
    text = match.group(1) if match else content
    return text.strip() or None


def _parse_agy_transcript(path: str, progress: dict | None = None):
    """Incrementally pull bounded working-set fields from an AGY transcript."""
    try:
        p = Path(path)
        info = p.lstat()
        if not stat.S_ISREG(info.st_mode):
            return None
        progress = _resume_progress(progress, info, p)
        start_offset = progress["byte_offset"]
        prompts = [v for v in (progress.get("first_prompt", ""), progress.get("last_prompt", "")) if v]
        if len(prompts) == 2 and prompts[0] == prompts[1]:
            prompts.pop()
        files = list(progress["files_touched"])
        commands = list(progress["commands_run"])
        effort = dict(progress["effort"])
        revision = hashlib.sha256()
        previous_revision = progress.get("rolling_revision", "")
        if previous_revision:
            revision.update(previous_revision.encode("ascii", errors="ignore"))
        skipped = 0
        with os.fdopen(os.open(p, os.O_RDONLY | os.O_NOFOLLOW), "rb") as fh:
            opened = os.fstat(fh.fileno())
            if (opened.st_dev, opened.st_ino) != (info.st_dev, info.st_ino):
                return None
            fh.seek(start_offset)
            for raw in _bounded_jsonl_records(fh, revision):
                if raw is None:
                    skipped += 1
                    continue
                try:
                    entry = json.loads(raw.decode("utf-8", errors="replace"))
                except ValueError:
                    continue
                if not isinstance(entry, dict):
                    continue
                request = user_request(entry)
                if request is not None:
                    _remember_prompt(progress, prompts, request)
                    progress["message_count"] = min(MAX_USAGE_COUNT, int(progress.get("message_count", 0)) + 1)
                    continue
                if entry.get("source") != "MODEL":
                    continue
                progress["message_count"] = min(MAX_USAGE_COUNT, int(progress.get("message_count", 0)) + 1)
                if isinstance(entry.get("content"), str) and entry["content"].strip():
                    remember_turn(progress, "assistant", entry["content"])
                    progress["assistant_tail"] = entry["content"][:MAX_PROMPT_LEN]
                for call in entry.get("tool_calls") or []:
                    if not isinstance(call, dict):
                        continue
                    name = call.get("name")
                    _record_tool_call(effort, name)
                    args = call.get("args") if isinstance(call.get("args"), dict) else {}
                    if name in COMMAND_TOOLS:
                        line = str(args.get("CommandLine") or "").strip().splitlines()
                        if line:
                            _remember_unique(commands, line[0][:MAX_CMD_LEN])
                            progress["command_count"] = min(MAX_USAGE_COUNT, int(progress.get("command_count", 0)) + 1)
                    elif name in EDIT_TOOLS and args.get("TargetFile"):
                        _remember_unique(files, str(args["TargetFile"])[:MAX_PATH_LEN])
                        progress["file_count"] = min(MAX_USAGE_COUNT, int(progress.get("file_count", 0)) + 1)
            progress["byte_offset"] = fh.tell()
            fh.seek(max(0, progress["byte_offset"] - CAPTURE_CURSOR_GUARD_BYTES))
            progress["cursor_guard"] = hashlib.sha256(
                fh.read(min(progress["byte_offset"], CAPTURE_CURSOR_GUARD_BYTES))).hexdigest()[:24]
    except (OSError, ValueError, TypeError):
        return None
    # AGY transcripts carry no token usage; the closing handoff names the whole session.
    progress["usage_components"] = _empty_usage()
    progress["effort"] = effort
    progress["files_touched"] = files[:MAX_ITEMS]
    progress["commands_run"] = commands[:MAX_ITEMS]
    progress["rolling_revision"] = (revision.hexdigest()[:24] if progress["byte_offset"] > start_offset
                                    else previous_revision) or hashlib.sha256(b"").hexdigest()[:24]
    return (prompts, files, commands, progress.get("assistant_tail", ""), progress["message_count"],
            _usage_payload(progress["usage_components"], "agy_transcript"), effort,
            progress["rolling_revision"], None, progress, skipped)


def latest_request(path, before_step, limit=256 * 1024):
    """The newest user request recorded before step `before_step`: (step, text)."""
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW), "rb") as fh:
        size = os.fstat(fh.fileno()).st_size
        fh.seek(max(0, size - limit))
        tail = fh.read(limit)
    lines = tail.split(b"\n")
    if size > limit:
        lines = lines[1:]  # The first line may be cut.
    for raw in reversed(lines):
        try:
            entry = json.loads(raw.decode("utf-8", errors="replace"))
        except ValueError:
            continue
        step = entry.get("step_index") if isinstance(entry, dict) else None
        if type(step) is not int or (before_step is not None and step >= before_step):
            continue
        text = user_request(entry)
        if text is not None:
            return step, text
    return None
