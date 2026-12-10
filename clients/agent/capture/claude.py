"""Adapted from Metrix 2f02e08c memory_capture_hook.py; parser parity only."""
from __future__ import annotations
import hashlib
import json
import os
import re
import stat
from pathlib import Path
from .common import (_empty_capture_progress, _text_of, _is_user_prompt, _usage_key, _usage_number, _empty_usage, _merge_usage, _usage_components, _usage_payload, _tool_key, _empty_effort, _record_tool_call, _resume_progress, _bounded_jsonl_records, _remember_prompt, _remember_unique, _dedupe)
from .excerpts import remember_turn, remember_written
from .common import *
def _parse_transcript(path: str, progress: dict | None = None, end_offset: int | None = None):
    """Incrementally pull bounded working-set fields from a Claude JSONL."""
    prompts: list[str] = []
    files: list[str] = []
    reads: list[str] = []
    commands: list[str] = []
    transcript_cwd = None
    skipped_oversize = 0
    try:
        p = Path(path)
        info = p.lstat()
        if (
            not stat.S_ISREG(info.st_mode)
            or stat.S_ISLNK(info.st_mode)
        ):
            return None
        if end_offset is not None and (progress or {}).get("file_id") != f"{info.st_dev}:{info.st_ino}":
            return None
        requested_offset = (progress or {}).get("byte_offset", 0)
        progress = _resume_progress(progress, info, p)
        if end_offset is not None and progress["byte_offset"] != requested_offset:
            return None  # Never rewind through a policy-excluded prefix.
        start_offset = progress["byte_offset"]
        prompts = [
            value
            for value in (
                progress.get("first_prompt", ""),
                progress.get("last_prompt", ""),
            )
            if value
        ]
        if len(prompts) == 2 and prompts[0] == prompts[1]:
            prompts.pop()
        files = list(progress["files_touched"])
        commands = list(progress["commands_run"])
        usage = dict(progress["usage_components"])
        effort = dict(progress["effort"])
        revision = hashlib.sha256()
        previous_revision = progress.get("rolling_revision", "")
        if previous_revision:
            revision.update(previous_revision.encode("ascii", errors="ignore"))
        with os.fdopen(os.open(p, os.O_RDONLY | os.O_NOFOLLOW), "rb") as fh:
            opened = os.fstat(fh.fileno())
            if (opened.st_dev, opened.st_ino) != (info.st_dev, info.st_ino):
                return None
            fh.seek(start_offset)
            for raw in _bounded_jsonl_records(fh, revision, end_offset):
                if raw is None:
                    skipped_oversize += 1
                    continue
                try:
                    entry = json.loads(raw.decode("utf-8", errors="replace"))
                except Exception:
                    continue
                candidate_cwd = entry.get("cwd")
                if isinstance(candidate_cwd, str) and candidate_cwd:
                    transcript_cwd = candidate_cwd
                _merge_usage(usage, _usage_components(entry))
                etype = entry.get("type")
                msg = entry.get("message") or {}
                content = msg.get("content")
                if etype == "user":
                    text = _text_of(content)
                    if not entry.get("isMeta") and not entry.get("isCompactSummary") and _is_user_prompt(text):
                        _remember_prompt(progress, prompts, text)
                        progress["message_count"] = min(
                            MAX_USAGE_COUNT,
                            int(progress.get("message_count", 0)) + 1,
                        )
                elif etype == "assistant" and isinstance(content, list):
                    progress["message_count"] = min(
                        MAX_USAGE_COUNT,
                        int(progress.get("message_count", 0)) + 1,
                    )
                    for block in content:
                        if not isinstance(block, dict):
                            continue
                        btype = block.get("type")
                        if btype == "text":
                            remember_turn(progress, "assistant", block.get("text") or "")
                            progress["assistant_tail"] = (
                                block.get("text") or ""
                            )[:MAX_PROMPT_LEN]
                        elif btype == "tool_use":
                            name = block.get("name")
                            _record_tool_call(effort, name)
                            inp = block.get("input") or {}
                            if name == "Bash":
                                cmd = (inp.get("command") or "").strip().splitlines()
                                remember_read_paths(reads, inp.get("command"), transcript_cwd)
                                if cmd:
                                    _remember_unique(
                                        commands, cmd[0][:MAX_CMD_LEN]
                                    )
                                    progress["command_count"] = min(
                                        MAX_USAGE_COUNT,
                                        int(progress.get("command_count", 0)) + 1,
                                    )
                            elif name in {"Read", "NotebookRead"}:
                                fp = inp.get("file_path") or inp.get("notebook_path")
                                if isinstance(fp, str) and len(fp) <= MAX_PATH_LEN:
                                    _remember_unique(reads, os.path.join(transcript_cwd or "", fp))
                            elif name in EDIT_TOOLS:
                                fp = inp.get("file_path") or inp.get("notebook_path")
                                if name == "MultiEdit":
                                    edits = inp.get("edits") if isinstance(inp.get("edits"), list) else []
                                    wrote = "\n\n".join(str(e.get("new_string") or "") for e in edits if isinstance(e, dict))
                                else:
                                    wrote = inp.get("content") if name == "Write" else inp.get("new_string")
                                if fp and isinstance(wrote, str):
                                    remember_written(progress, fp, wrote)
                                if fp:
                                    _remember_unique(files, str(fp)[:MAX_PATH_LEN])
                                    progress["file_count"] = min(
                                        MAX_USAGE_COUNT,
                                        int(progress.get("file_count", 0)) + 1,
                                    )
            progress["byte_offset"] = fh.tell()
            fh.seek(max(0, progress["byte_offset"] - CAPTURE_CURSOR_GUARD_BYTES))
            progress["cursor_guard"] = hashlib.sha256(
                fh.read(
                    min(progress["byte_offset"], CAPTURE_CURSOR_GUARD_BYTES)
                )
            ).hexdigest()[:24]
    except Exception:
        return None
    progress["usage_components"] = usage
    progress["effort"] = effort
    progress["rolling_revision"] = (
        revision.hexdigest()[:24]
        if progress["byte_offset"] > start_offset
        else previous_revision
    )
    if not progress["rolling_revision"]:
        progress["rolling_revision"] = hashlib.sha256(b"").hexdigest()[:24]
    return (
        prompts,
        _dedupe(files + reads),
        commands,
        progress.get("assistant_tail", ""),
        progress["message_count"],
        _usage_payload(usage, "claude_transcript"),
        effort,
        progress["rolling_revision"],
        transcript_cwd,
        progress,
        skipped_oversize,
    )
