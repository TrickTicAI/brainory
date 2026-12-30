"""Adapted from Metrix 2f02e08c memory_capture_hook.py; parser parity only."""
from __future__ import annotations
import hashlib
import json
import os
import re
import stat
import shlex
from pathlib import Path
from .excerpts import owner_request, remember_turn

MAX_TRANSCRIPT_BYTES=8*1024*1024
MAX_ITEMS=40
MAX_CMD_LEN=200
MAX_PATH_LEN=600
MAX_PROMPT_LEN=600
CAPTURE_CURSOR_GUARD_BYTES=4096
MAX_USAGE_COUNT=1_000_000_000
EDIT_TOOLS={"Edit","Write","MultiEdit","NotebookEdit"}
EXPLORATION_TOOLS={"grep","glob","read","readfile","websearch","webfetch"}
READ_TOOLS={"read","readfile"}
def _empty_capture_progress() -> dict:
    return {
        "byte_offset": 0,
        "file_id": "",
        "cursor_guard": "",
        "rolling_revision": "",
        "message_count": 0,
        "prompt_count": 0,
        "usage_components": _empty_usage(),
        "codex_usage_snapshot": _empty_usage(),
        "effort": _empty_effort(),
        "conversation": [],
        "answer": "",
        "conversation_parts": 0,
        "written": [],
        "written_sent": [],
        "owner_history": False,
        "first_prompt": "",
        "last_prompt": "",
        "assistant_tail": "",
        "files_touched": [],
        "commands_run": [],
        "file_count": 0,
        "command_count": 0,
        "source_schema": "",
        "source_version": "",
    }


def _text_of(content) -> str:
    """Flatten a message 'content' (str or list of blocks) to plain text."""
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts = []
        for block in content:
            if isinstance(block, dict) and block.get("type") == "text":
                parts.append(block.get("text") or "")
        return "\n".join(parts)
    return ""


def _is_user_prompt(text: str) -> bool:
    # Skip the harness's wrapper/command/tool-result envelopes.
    t = text.strip()
    return bool(t) and not t.startswith("<") and not t.startswith("[")


def _usage_key(key: str) -> str:
    return "".join(ch for ch in key.lower() if ch.isalnum())


def _usage_number(value) -> int | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, (int, float)):
        number = int(value)
    elif isinstance(value, str) and value.strip().isdigit():
        number = int(value.strip())
    else:
        return None
    if number < 0 or number > MAX_USAGE_COUNT:
        return None
    return number


def _empty_usage() -> dict[str, int]:
    return {
        "input": 0,
        "output": 0,
        "total": 0,
        "cache_read": 0,
        "cache_creation": 0,
        "reasoning_output": 0,
    }


def _merge_usage(target: dict[str, int], source: dict[str, int]) -> None:
    for key, value in source.items():
        target[key] = min(MAX_USAGE_COUNT, target.get(key, 0) + value)


def _usage_components(value) -> dict[str, int]:
    totals = _empty_usage()
    if isinstance(value, dict):
        for key, raw in value.items():
            number = _usage_number(raw)
            if number is None:
                continue
            normalized = _usage_key(key)
            if normalized in {"totaltokens", "tokenstotal", "totaltokencount", "tokencount"}:
                totals["total"] += number
            elif normalized in {"inputtokens", "prompttokens", "prompttokencount", "inputtokencount"}:
                totals["input"] += number
            elif normalized in {"cachecreationinputtokens", "cachecreationtokens"}:
                totals["cache_creation"] += number
                totals["input"] += number
            elif normalized in {"cachereadinputtokens", "cachedtokens", "cachetokens"}:
                totals["cache_read"] += number
                totals["input"] += number
            elif normalized in {
                "outputtokens",
                "completiontokens",
                "completiontokencount",
                "candidatestokens",
                "candidatestokencount",
                "outputtokencount",
            }:
                totals["output"] += number
            elif normalized in {"reasoningoutputtokens", "reasoningtokens"}:
                totals["reasoning_output"] += number
                totals["output"] += number
        for child in value.values():
            if isinstance(child, (dict, list)):
                _merge_usage(totals, _usage_components(child))
    elif isinstance(value, list):
        for child in value:
            _merge_usage(totals, _usage_components(child))
    return totals


def _usage_payload(components: dict[str, int], source: str) -> dict | None:
    total = components.get("total", 0) or (
        components.get("input", 0) + components.get("output", 0)
    )
    if total <= 0:
        return None
    usage = {
        "usage_source": source,
        "usage_confidence": "reported",
        "usage_total": total,
    }
    for source_key, payload_key in (
        ("input", "usage_input"),
        ("output", "usage_output"),
        ("cache_read", "usage_cache_read"),
        ("cache_creation", "usage_cache_creation"),
        ("reasoning_output", "usage_reasoning_output"),
    ):
        if components.get(source_key, 0) > 0:
            usage[payload_key] = components[source_key]
    return usage


def _tool_key(name) -> str:
    if not isinstance(name, str):
        return ""
    return "".join(ch for ch in name.lower() if ch.isalnum())


def _empty_effort() -> dict[str, int]:
    return {"explore_calls": 0, "read_calls": 0, "total_calls": 0}


def _record_tool_call(effort: dict[str, int], name) -> None:
    """Count one transcript tool call without inspecting arguments or results."""
    effort["total_calls"] = min(MAX_USAGE_COUNT, effort["total_calls"] + 1)
    tool = _tool_key(name)
    if tool in EXPLORATION_TOOLS:
        effort["explore_calls"] = min(
            MAX_USAGE_COUNT, effort["explore_calls"] + 1
        )
    if tool in READ_TOOLS:
        effort["read_calls"] = min(MAX_USAGE_COUNT, effort["read_calls"] + 1)


def upgrade_prompt_history(progress):
    """Repair pre-filter cursors from their unsent turns, never by rewinding.

    The old first/last fields may be only a 600-character prefix. Prefer
    complete turns when available, and omit ambiguous clipped envelopes.
    """
    if progress.get("owner_history"):
        return
    turns = []
    for role, text in progress.get("conversation") or []:
        if role == "user":
            text = owner_request(text)
            if not text:
                continue
        turns.append([role, text])
    progress["conversation"] = turns
    users = [text for role, text in turns if role == "user"]
    for field, index in (("first_prompt", 0), ("last_prompt", -1)):
        value = progress.get(field)
        if not isinstance(value, str) or not value:
            continue
        prompt = owner_request(value, clipped=len(value) == MAX_PROMPT_LEN)
        if not prompt and users:
            prompt = users[index]
        progress[field] = prompt[:MAX_PROMPT_LEN]
    progress["owner_history"] = True


def _resume_progress(
    progress: dict | None,
    info: os.stat_result,
    source_path: str | Path,
) -> dict:
    current = _empty_capture_progress()
    if isinstance(progress, dict):
        for field in current:
            candidate = progress.get(field, current[field])
            current[field] = (
                dict(candidate)
                if isinstance(candidate, dict)
                else list(candidate)
                if isinstance(candidate, list)
                else candidate
            )
    file_id = f"{info.st_dev}:{info.st_ino}"
    offset = current.get("byte_offset", 0)
    stored_file_id = current.get("file_id", "")
    if (
        not isinstance(offset, int)
        or offset < 0
        or offset > info.st_size
        or (stored_file_id and stored_file_id != file_id)
    ):
        current = _empty_capture_progress()
        offset = 0
    if offset > 0:
        guard = current.get("cursor_guard", "")
        try:
            with open(source_path, "rb") as source:
                source.seek(max(0, offset - CAPTURE_CURSOR_GUARD_BYTES))
                expected = hashlib.sha256(
                    source.read(min(offset, CAPTURE_CURSOR_GUARD_BYTES))
                ).hexdigest()[:24]
            if not guard or guard != expected:
                current = _empty_capture_progress()
                offset = 0
        except OSError:
            current = _empty_capture_progress()
            offset = 0
    if offset == 0:
        # V1 migration and truncation both intentionally re-hash from byte zero.
        current["rolling_revision"] = ""
    upgrade_prompt_history(current)
    current["byte_offset"] = offset
    current["file_id"] = file_id
    return current


def _bounded_jsonl_records(handle, revision, end_offset=None):
    """Yield bounded records while hashing and consuming every source byte."""
    while True:
        remaining = MAX_TRANSCRIPT_BYTES + 1 if end_offset is None else min(MAX_TRANSCRIPT_BYTES + 1, end_offset - handle.tell())
        if remaining <= 0:
            return
        first = handle.readline(remaining)
        if not first:
            return
        revision.update(first)
        oversized = len(first) > MAX_TRANSCRIPT_BYTES
        raw = b"" if oversized else first
        complete = first.endswith(b"\n")
        while not complete:
            remaining = MAX_TRANSCRIPT_BYTES + 1 if end_offset is None else min(MAX_TRANSCRIPT_BYTES + 1, end_offset - handle.tell())
            if remaining <= 0:
                return  # incomplete record: never read beyond the admitted span
            chunk = handle.readline(remaining)
            if not chunk:
                break
            revision.update(chunk)
            complete = chunk.endswith(b"\n")
            if oversized or len(raw) + len(chunk) > MAX_TRANSCRIPT_BYTES:
                oversized = True
                raw = b""
            else:
                raw += chunk
        if oversized:
            yield None
        else:
            yield raw


def _remember_prompt(progress: dict, prompts: list[str], text: str) -> None:
    clean = remember_turn(progress, "user", text)
    if not clean:
        return
    bounded = clean[:MAX_PROMPT_LEN]
    progress["prompt_count"] = min(
        MAX_USAGE_COUNT, int(progress.get("prompt_count", 0)) + 1
    )
    if not progress.get("first_prompt"):
        progress["first_prompt"] = bounded
    progress["last_prompt"] = bounded
    prompts[:] = [
        value
        for value in (
            progress.get("first_prompt", ""),
            progress.get("last_prompt", ""),
        )
        if value
    ]
    if len(prompts) == 2 and prompts[0] == prompts[1]:
        prompts.pop()


def _remember_unique(items: list[str], value) -> None:
    if value is None:
        return
    bounded = str(value)
    if bounded not in items and len(items) < MAX_ITEMS:
        items.append(bounded)


def remember_read_paths(files, command, cwd):
    """Literal file operands only. Never evaluate commands or capture read content."""
    if isinstance(command, list) and all(isinstance(arg, str) for arg in command):
        if len(command) == 3 and Path(command[0]).name in {"bash", "sh", "zsh"} and command[1] in {"-c", "-lc"}:
            command = command[2]
        else:
            command = shlex.join(command)
    if not isinstance(command, str) or len(command) > 4096 or not isinstance(cwd, str):
        return
    try:
        words = shlex.split(command)
    except ValueError:
        return
    if not words or words[0] not in {"cat", "head", "tail", "sed", "nl"}:
        return
    # Abstain on compound commands, shell expansion and redirection.
    if any(c in command for c in "|;&<>$`*?\n"):
        return
    operands = words[1:]
    if words[0] == "sed":
        # Only a line-range print. A sed program may itself look like a path.
        if operands[:1] == ["-n"]:
            operands = operands[1:]
        if not operands or not re.fullmatch(r"\d+(?:,\d+)?p", operands[0]):
            return
        operands = operands[1:]
    elif words[0] in {"head", "tail"} and operands[:1] in (["-n"], ["-c"]):
        if len(operands) < 2 or not operands[1].lstrip("+-").isdigit():
            return
        operands = operands[2:]
    if operands[:1] == ["--"]:
        operands = operands[1:]
    if any(arg.startswith("-") for arg in operands):
        return
    for arg in operands:
        if (not arg.startswith("-") and re.fullmatch(r"[\w./@ +~-]+", arg)
                and ("." in Path(arg).name or "/" in arg) and not arg.startswith("~")):
            path = os.path.normpath(os.path.join(cwd, arg))
            if len(path) <= MAX_PATH_LEN:
                _remember_unique(files, path)


def _dedupe(items: list[str]) -> list[str]:
    seen: dict[str, None] = {}
    for it in items:
        seen.setdefault(it, None)
        if len(seen) >= MAX_ITEMS:
            break
    return list(seen.keys())
