"""Adapted from Metrix 2f02e08c memory_capture_hook.py; parser parity only."""
from __future__ import annotations
import hashlib
import json
import os
import re
import stat
from pathlib import Path
from .common import (_empty_capture_progress, _text_of, _is_user_prompt, _usage_key, _usage_number, _empty_usage, _merge_usage, _usage_components, _usage_payload, _tool_key, _empty_effort, _record_tool_call, _resume_progress, _bounded_jsonl_records, _remember_prompt, _remember_unique, _dedupe)
from .excerpts import remember_turn, remember_patch
from .common import *
def _codex_cmd_from_args(name: str, args_raw) -> str | None:
    """Extract a shell command or edited file from a Codex function_call."""
    try:
        args = json.loads(args_raw) if isinstance(args_raw, str) else (args_raw or {})
    except Exception:
        return None
    if not isinstance(args, dict):
        return None
    if name in ("exec_command", "shell", "local_shell"):
        cmd = args.get("cmd") or args.get("command")
        if isinstance(cmd, list):
            cmd = " ".join(str(c) for c in cmd)
        return (cmd or "").strip().splitlines()[0][:MAX_CMD_LEN] if cmd else None
    return None


def _codex_file_from_args(name: str, args_raw) -> str | None:
    try:
        args = json.loads(args_raw) if isinstance(args_raw, str) else (args_raw or {})
    except Exception:
        return None
    if not isinstance(args, dict):
        return None
    if name in ("apply_patch", "edit_file", "write_file"):
        return args.get("path") or args.get("file_path")
    return None


def _codex_patch(args_raw):
    """The patch body of an apply_patch function call, if any."""
    try:
        args = json.loads(args_raw) if isinstance(args_raw, str) else (args_raw or {})
    except Exception:
        args = args_raw
    if not isinstance(args, dict):
        return args if isinstance(args, str) and "*** Begin Patch" in args else None
    for key in ("input", "patch", "cmd", "command"):
        value = args.get(key)
        if isinstance(value, list):
            value = "\n".join(str(v) for v in value)
        if isinstance(value, str) and "*** Begin Patch" in value:
            return value
    return None


def _codex_message_text(content) -> str:
    """Flatten legacy and current Codex message blocks without tool output."""
    if isinstance(content, str):
        return content
    if not isinstance(content, list):
        return ""
    parts = []
    for block in content:
        if not isinstance(block, dict):
            continue
        if block.get("type") in {"text", "input_text", "output_text"}:
            text = block.get("text")
            if isinstance(text, str):
                parts.append(text)
    return "\n".join(parts)


def _codex_completed_command(item: dict) -> str | None:
    command = item.get("command")
    if isinstance(command, str):
        candidate = command
    elif isinstance(command, list) and all(isinstance(part, str) for part in command):
        if len(command) >= 3 and command[-2] in {"-c", "-lc"}:
            candidate = command[-1]
        else:
            candidate = " ".join(command)
    else:
        return None
    lines = candidate.strip().splitlines()
    return lines[0][:MAX_CMD_LEN] if lines else None


def _exploration_command(effort, command):
    """Classify locally; only the counters leave this parser, never arguments.

    A shell tool can perform several operations. Count the call once when a
    leading command or a pipeline/sequence contains an ordinary read/search.
    This deliberately abstains on scripts and arbitrary interpreter code.
    """
    if not isinstance(command, str):
        return
    if re.search(r"(?:^|[;|&\n])\s*(?:rg|grep|find|fd|ls|cat|head|tail|sed)\b", command):
        effort["explore_calls"] = min(MAX_USAGE_COUNT, effort["explore_calls"] + 1)
    if re.search(r"(?:^|[;|&\n])\s*(?:cat|head|tail|sed)\b", command):
        effort["read_calls"] = min(MAX_USAGE_COUNT, effort["read_calls"] + 1)


# Admit literal code-mode exec calls only. A dynamic workdir cannot safely
# identify the repository containing a relative path.
_EXEC_BODY = re.compile(r"\btools\.exec_command\(\s*\{([^{}]*)\}\s*\)", re.S)
_LITERAL_FIELD = re.compile(r"""(?:^|,)\s*(cmd|workdir)\s*:\s*(["'`])([^\\`"'\n]*)\2\s*(?=,|$)""")


def _code_mode_reads(reads, code, cwd):
    if not isinstance(code, str):
        return
    for call in _EXEC_BODY.finditer(code[:8192]):
        body = call.group(1)
        fields = {name: value for name, _, value in _LITERAL_FIELD.findall(body)}
        if "cmd" in fields and ("workdir" in fields or not re.search(r"\bworkdir\b", body)):
            remember_read_paths(reads, fields["cmd"], fields.get("workdir", cwd))


def _parse_codex_rollout(path: str, progress: dict | None = None, end_offset: int | None = None):
    """Incrementally pull bounded working-set fields from a Codex rollout."""
    prompts: list[str] = []
    files: list[str] = []
    reads: list[str] = []
    commands: list[str] = []
    cwd = None
    skipped_oversize = 0
    try:
        info = os.lstat(path)
        if (
            not stat.S_ISREG(info.st_mode)
            or stat.S_ISLNK(info.st_mode)
        ):
            return None
        if end_offset is not None and (progress or {}).get("file_id") != f"{info.st_dev}:{info.st_ino}":
            return None
        requested_offset = (progress or {}).get("byte_offset", 0)
        progress = _resume_progress(progress, info, path)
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
        with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW), "rb") as fh:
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
                etype = entry.get("type")
                payload = entry.get("payload") or {}
                # Current Codex token_count contains a cumulative total and a
                # last-turn subtotal. Subtract the previous snapshot once; do
                # not recursively add both or repeat the cumulative history.
                if etype == "event_msg" and payload.get("type") == "token_count":
                    info_usage = payload.get("info") or {}
                    snapshot = info_usage.get("total_token_usage") if isinstance(info_usage, dict) else None
                    if isinstance(snapshot, dict):
                        counters = _usage_components(snapshot)
                        previous = progress.get("codex_usage_snapshot") or _empty_usage()
                        _merge_usage(usage, {k: max(0, v - previous.get(k, 0)) for k, v in counters.items()})
                        progress["codex_usage_snapshot"] = counters
                else:
                    _merge_usage(usage, _usage_components(entry))
                if etype == "session_meta":
                    cwd = payload.get("cwd") or cwd
                    cli_version = payload.get("cli_version")
                    if isinstance(cli_version, str):
                        progress["source_version"] = cli_version[:80]
                elif etype == "event_msg" and payload.get("type") == "user_message":
                    progress["source_schema"] = "codex_rollout_legacy_v1"
                    text = (payload.get("message") or payload.get("text") or "").strip()
                    if _is_user_prompt(text):
                        _remember_prompt(progress, prompts, text)
                        progress["message_count"] = min(
                            MAX_USAGE_COUNT,
                            int(progress.get("message_count", 0)) + 1,
                        )
                elif etype == "event_msg" and payload.get("type") == "agent_message" and payload.get("channel") != "analysis":
                    progress["source_schema"] = "codex_rollout_legacy_v1"
                    remember_turn(progress, "assistant", payload.get("message") or "")
                    progress["assistant_tail"] = (
                        payload.get("message") or ""
                    )[:MAX_PROMPT_LEN]
                    progress["message_count"] = min(
                        MAX_USAGE_COUNT,
                        int(progress.get("message_count", 0)) + 1,
                    )
                elif etype == "response_item" and payload.get("type") == "function_call":
                    if not progress.get("source_schema"):
                        progress["source_schema"] = "codex_rollout_legacy_v1"
                    name = payload.get("name") or ""
                    _record_tool_call(effort, name)
                    args = payload.get("arguments")
                    cmd = _codex_cmd_from_args(name, args)
                    if cmd:
                        _exploration_command(effort, cmd)
                        details = json.loads(args) if isinstance(args, str) else args or {}
                        remember_read_paths(reads, details.get("cmd") or details.get("command"), details.get("workdir") or cwd)
                        _remember_unique(commands, cmd)
                        progress["command_count"] = min(
                            MAX_USAGE_COUNT,
                            int(progress.get("command_count", 0)) + 1,
                        )
                    remember_patch(progress, _codex_patch(args))
                    fp = _codex_file_from_args(name, args)
                    if fp:
                        _remember_unique(files, str(fp)[:MAX_PATH_LEN])
                        progress["file_count"] = min(
                            MAX_USAGE_COUNT,
                            int(progress.get("file_count", 0)) + 1,
                        )
                elif etype == "response_item" and payload.get("type") == "custom_tool_call":
                    # apply_patch, directly or from a code-mode cell.
                    if payload.get("name") in {"exec", "functions.exec"}:
                        _code_mode_reads(reads, payload.get("input"), cwd)
                    remember_patch(progress, payload.get("input"))
                elif etype == "response_item" and payload.get("type") == "message":
                    progress["source_schema"] = "codex_rollout_envelope_v2"
                    role = payload.get("role")
                    text = _codex_message_text(payload.get("content")).strip()
                    if role == "user" and _is_user_prompt(text):
                        _remember_prompt(progress, prompts, text)
                        progress["message_count"] = min(
                            MAX_USAGE_COUNT,
                            int(progress.get("message_count", 0)) + 1,
                        )
                    elif role == "assistant" and text and payload.get("channel") != "analysis":
                        remember_turn(progress, "assistant", text)
                        progress["assistant_tail"] = text[:MAX_PROMPT_LEN]
                        progress["message_count"] = min(
                            MAX_USAGE_COUNT,
                            int(progress.get("message_count", 0)) + 1,
                        )
                elif etype == "event_msg" and payload.get("type") == "item_completed":
                    progress["source_schema"] = "codex_rollout_envelope_v2"
                    item = payload.get("item") or {}
                    item_type = item.get("type") if isinstance(item, dict) else None
                    if item_type == "CommandExecution":
                        _record_tool_call(effort, "exec_command")
                        cmd = _codex_completed_command(item)
                        if cmd:
                            remember_read_paths(reads, item.get("command"), item.get("cwd") or cwd)
                            _exploration_command(effort, cmd)
                            _remember_unique(commands, cmd)
                            progress["command_count"] = min(
                                MAX_USAGE_COUNT,
                                int(progress.get("command_count", 0)) + 1,
                            )
                    elif item_type == "FileChange":
                        _record_tool_call(effort, "apply_patch")
                        changes = item.get("changes")
                        if isinstance(changes, dict):
                            for file_path in changes:
                                if not isinstance(file_path, str):
                                    continue
                                _remember_unique(files, file_path[:MAX_PATH_LEN])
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
    if not progress.get("source_schema"):
        progress["source_schema"] = "codex_rollout_unknown"
    return (
        prompts,
        _dedupe(files + reads),
        commands,
        progress.get("assistant_tail", ""),
        progress["message_count"],
        cwd,
        _usage_payload(usage, "codex_rollout"),
        effort,
        progress["rolling_revision"],
        progress,
        skipped_oversize,
    )
