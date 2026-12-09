#!/usr/bin/env python3
"""Claude Code hook: auto-recall Metrix memory and inject it as context.

Wire this as a UserPromptSubmit (and/or SessionStart) hook so every agent on
this machine consults Metrix memory automatically — no need to tell it "go
check the memory". It is deliberately cheap and fail-silent: any error, missing
stack, or empty result produces no output and never blocks the prompt.

Reads the hook event JSON on stdin, recalls memory relevant to the prompt for
the current repo + global scope, and emits a small budgeted context block via
`hookSpecificOutput.additionalContext`.
"""

from __future__ import annotations

import fcntl
import hashlib
import json
import os
import re
import stat
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

# Keep injected memory small so it stays cheap in tokens.
HOOK_RECALL_LIMIT = 4
# Internal Metrix model executions (the worker's one-shot `claude -p` calls)
# export this marker. They are not memory clients (EXUSE-35): every memory
# hook exits 0 with no output under it, so a judge or distillation call never
# recalls, captures, or syncs memory. Owner sessions never set it.
INTERNAL_EXECUTION_ENV = "METRIX_INTERNAL_EXECUTION"

HOOK_CONTEXT_MAX_CHARS = int(os.environ.get("METRIX_MEMORY_HOOK_MAX_CHARS", "1500"))
HOOK_QUERY_MAX_CHARS = 300
FIXED_STARTUP_QUERY = "project operating rules preferences decisions procedures invariants"
MIN_PROMPT_LEN = 12
HOOK_STATUS_WINDOW_SECONDS = 24 * 60 * 60
SESSION_HISTORY_LIMIT = 3
SESSION_STATE_MAX_BYTES = 64 * 1024
SESSION_STATE_MAX_FILES = 64
# The fleet canary runs only for the Metrix project after its canonical memory
# documentation has been seeded. Query the stable substrate/interface terms in
# that seed instead of the generic session briefing, whose words may legitimately
# have no relevant match in a small curated corpus.
FLEET_CANARY_RECALL_QUERY = (
    "Metrix shared curated memory PostgreSQL pgvector recall remember MCP"
)
TASK_ID_PATTERN = re.compile(r"(?<![A-Za-z0-9_-])(task_[A-Za-z0-9][A-Za-z0-9_-]*)")
BOARD_UNIT_PATTERN = re.compile(
    r"(?<![A-Za-z0-9._-])([A-Z][A-Z0-9]*-\d+(?:-[A-Z0-9]+)*)(?![A-Za-z0-9._-])"
)
FENCED_BLOCK_PATTERN = re.compile(r"```.*?```|~~~.*?~~~", re.DOTALL)
LOG_LINE_PATTERN = re.compile(
    r"^\s*(?:"
    r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}|"
    r"\[[A-Z][A-Z0-9_.:-]{1,20}\]|"
    r"(?:at|File)\s+\S+|"
    r"[A-Za-z0-9_.-]+:\d+(?::\d+)?\s"
    r")",
    re.IGNORECASE,
)
IMPERATIVE_PATTERN = re.compile(
    r"^(?:please\s+)?(?:add|address|analyze|build|check|create|debug|derive|"
    r"diagnose|ensure|explain|find|fix|implement|investigate|make|migrate|"
    r"refactor|remove|repair|review|run|show|test|update|verify)\b",
    re.IGNORECASE,
)
PATH_PATTERN = re.compile(
    r"(?<![A-Za-z0-9_])(?:[A-Za-z]:[\\/][^\s`\"'<>]+|"
    r"(?:\.{0,2}/)?(?:[A-Za-z0-9_.-]+/)+[A-Za-z0-9_.-]+)"
)
IDENTIFIER_PATTERN = re.compile(
    r"\b(?:[A-Za-z][A-Za-z0-9]*_[A-Za-z0-9_]+|"
    r"[a-z]+[A-Z][A-Za-z0-9]*|[A-Z][A-Z0-9_]{3,}|"
    r"[A-Za-z][A-Za-z0-9]*::[A-Za-z0-9_:]+)\b"
)
ERROR_PATTERN = re.compile(
    r"\b(?:error|failed|failure|exception|panic|traceback)\b"
    r"(?:\s*[:=-]\s*|\s+)[^\n]{1,120}",
    re.IGNORECASE,
)


def _diagnostic_path() -> Path:
    override = os.environ.get("METRIX_MEMORY_HOOK_STATUS_FILE")
    if override:
        return Path(override).expanduser()
    state_home = os.environ.get("XDG_STATE_HOME")
    base = Path(state_home).expanduser() if state_home else Path.home() / ".local" / "state"
    return base / "metrix" / "memory-hook-status.json"


def _session_state_dir() -> Path:
    override = os.environ.get("METRIX_MEMORY_HOOK_SESSION_STATE_DIR")
    if override:
        return Path(override).expanduser()
    state_home = os.environ.get("XDG_STATE_HOME")
    base = Path(state_home).expanduser() if state_home else Path.home() / ".local" / "state"
    return base / "metrix" / "memory-session-hook"


def _valid_session_id(session_id: object) -> bool:
    return (
        isinstance(session_id, str)
        and 0 < len(session_id) <= 160
        and all(0x20 <= ord(ch) <= 0x7E for ch in session_id)
    )


def _session_state_path(session_id: str) -> Path:
    digest = hashlib.sha256(session_id.encode("utf-8")).hexdigest()
    return _session_state_dir() / f"{digest}.json"


def _read_session_state(session_id: object) -> dict:
    """Read one bounded, owner-only hook history without trusting its filename."""
    if not _valid_session_id(session_id):
        return {}
    path = _session_state_path(session_id)
    fd = -1
    try:
        fd = os.open(
            path,
            os.O_RDONLY
            | getattr(os, "O_CLOEXEC", 0)
            | getattr(os, "O_NOFOLLOW", 0),
        )
        info = os.fstat(fd)
        if (
            not stat.S_ISREG(info.st_mode)
            or info.st_size <= 0
            or info.st_size > SESSION_STATE_MAX_BYTES
            or (hasattr(os, "getuid") and info.st_uid != os.getuid())
        ):
            return {}
        with os.fdopen(fd, encoding="utf-8") as handle:
            fd = -1
            value = json.load(handle)
        if not isinstance(value, dict) or value.get("version") != 1:
            return {}
        briefing = value.get("briefing")
        injections = value.get("injections")
        return {
            "version": 1,
            "briefing": briefing[:HOOK_CONTEXT_MAX_CHARS]
            if isinstance(briefing, str)
            else None,
            "injections": [
                item[:HOOK_CONTEXT_MAX_CHARS]
                for item in injections[-SESSION_HISTORY_LIMIT:]
                if isinstance(item, str) and item
            ]
            if isinstance(injections, list)
            else [],
        }
    except Exception:
        return {}
    finally:
        if fd >= 0:
            os.close(fd)


def _write_session_state(
    session_id: object,
    *,
    briefing: str | None = None,
    injection: str | None = None,
    reset_injections: bool = False,
) -> None:
    """Keep a small re-brief history; failures must never disrupt the session."""
    if not _valid_session_id(session_id) or (not briefing and not injection):
        return
    directory = _session_state_dir()
    tmp: Path | None = None
    try:
        directory.mkdir(parents=True, exist_ok=True, mode=0o700)
        parent = directory.lstat()
        if not stat.S_ISDIR(parent.st_mode) or stat.S_ISLNK(parent.st_mode):
            return
        if hasattr(os, "getuid") and parent.st_uid != os.getuid():
            return
        os.chmod(directory, 0o700)
        path = _session_state_path(session_id)
        current = _read_session_state(session_id)
        injections = [] if reset_injections else current.get("injections", [])
        if not isinstance(injections, list):
            injections = []
        if injection:
            candidate = injection[:HOOK_CONTEXT_MAX_CHARS]
            injections = [item for item in injections if item != candidate]
            injections.append(candidate)
        payload = {
            "version": 1,
            "briefing": (
                briefing[:HOOK_CONTEXT_MAX_CHARS]
                if briefing
                else current.get("briefing")
            ),
            "injections": injections[-SESSION_HISTORY_LIMIT:],
            "updated_at": int(time.time()),
        }
        tmp = path.with_name(f".{path.name}.{os.getpid()}.tmp")
        fd = os.open(
            tmp,
            os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0),
            0o600,
        )
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, sort_keys=True)
            handle.write("\n")
        if tmp.stat().st_size > SESSION_STATE_MAX_BYTES:
            return
        os.replace(tmp, path)
        os.chmod(path, 0o600)

        files = sorted(
            (
                candidate
                for candidate in directory.glob("*.json")
                if candidate.is_file() and not candidate.is_symlink()
            ),
            key=lambda candidate: candidate.stat().st_mtime,
            reverse=True,
        )
        for expired in files[SESSION_STATE_MAX_FILES:]:
            info = expired.lstat()
            if not stat.S_ISLNK(info.st_mode) and (
                not hasattr(os, "getuid") or info.st_uid == os.getuid()
            ):
                expired.unlink()
    except Exception:
        pass
    finally:
        if tmp is not None:
            try:
                tmp.unlink()
            except OSError:
                pass


def _read_diagnostic(path: Path) -> dict:
    fd = -1
    try:
        fd = os.open(
            path,
            os.O_RDONLY
            | getattr(os, "O_CLOEXEC", 0)
            | getattr(os, "O_NOFOLLOW", 0),
        )
        info = os.fstat(fd)
        if (
            not stat.S_ISREG(info.st_mode)
            or info.st_size <= 0
            or info.st_size > 16 * 1024
            or (hasattr(os, "getuid") and info.st_uid != os.getuid())
        ):
            return {}
        with os.fdopen(fd, encoding="utf-8") as handle:
            fd = -1
            value = json.load(handle)
        return value if isinstance(value, dict) else {}
    except Exception:
        return {}
    finally:
        if fd >= 0:
            os.close(fd)


def _write_diagnostic(**fields: object) -> None:
    """Atomically persist content-free hook health without disrupting a prompt."""
    path = _diagnostic_path()
    tmp: Path | None = None
    lock_fd = -1
    try:
        path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        parent = path.parent.lstat()
        if not stat.S_ISDIR(parent.st_mode) or stat.S_ISLNK(parent.st_mode):
            return
        if hasattr(os, "getuid") and parent.st_uid != os.getuid():
            return
        os.chmod(path.parent, 0o700)
        if path.exists() or path.is_symlink():
            current = path.lstat()
            if not stat.S_ISREG(current.st_mode) or stat.S_ISLNK(current.st_mode):
                return
            if hasattr(os, "getuid") and current.st_uid != os.getuid():
                return
        lock_fd = os.open(
            path.with_name(f".{path.name}.lock"),
            os.O_RDWR
            | os.O_CREAT
            | getattr(os, "O_CLOEXEC", 0)
            | getattr(os, "O_NOFOLLOW", 0),
            0o600,
        )
        lock_info = os.fstat(lock_fd)
        if (
            not stat.S_ISREG(lock_info.st_mode)
            or (hasattr(os, "getuid") and lock_info.st_uid != os.getuid())
        ):
            return
        os.fchmod(lock_fd, 0o600)
        fcntl.flock(lock_fd, fcntl.LOCK_EX)

        now = int(time.time())
        previous = _read_diagnostic(path)
        window_started_at = previous.get("window_started_at")
        if (
            not isinstance(window_started_at, int)
            or window_started_at < 0
            or window_started_at > now
            or now - window_started_at >= HOOK_STATUS_WINDOW_SECONDS
        ):
            window_started_at = now
            ok_count = 0
            failed_count = 0
        else:
            ok_count = previous.get("ok_count", 0)
            failed_count = previous.get("failed_count", 0)
            ok_count = ok_count if isinstance(ok_count, int) and ok_count >= 0 else 0
            failed_count = (
                failed_count
                if isinstance(failed_count, int) and failed_count >= 0
                else 0
            )
        status_value = fields.get("status")
        if status_value == "ok":
            ok_count += 1
        elif status_value == "failed":
            failed_count += 1
        sample_count = ok_count + failed_count
        ok_rate_percent = (
            (ok_count * 100 + sample_count // 2) // sample_count
            if sample_count
            else 0
        )
        failure_rate_percent = (
            (failed_count * 100 + sample_count // 2) // sample_count
            if sample_count
            else 0
        )
        payload = {
            "checked_at": now,
            "window_started_at": window_started_at,
            "sample_count": sample_count,
            "ok_count": ok_count,
            "failed_count": failed_count,
            "ok_rate_percent": ok_rate_percent,
            "failure_rate_percent": failure_rate_percent,
            **fields,
        }
        tmp = path.with_name(f".{path.name}.{os.getpid()}.tmp")
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, sort_keys=True)
            handle.write("\n")
        os.replace(tmp, path)
        os.chmod(path, 0o600)
    except Exception:
        pass
    finally:
        if lock_fd >= 0:
            try:
                fcntl.flock(lock_fd, fcntl.LOCK_UN)
            except OSError:
                pass
            os.close(lock_fd)
        if tmp is not None:
            try:
                tmp.unlink()
            except OSError:
                pass


def _emit_context(text: str, event: str) -> None:
    print(json.dumps({
        "hookSpecificOutput": {
            "hookEventName": event,
            "additionalContext": text,
        }
    }))


def _format(files: list[dict], header: str) -> str:
    lines = [header]
    for f in files:
        title = f.get("title") or "(untitled)"
        summary = (f.get("summary") or "").strip()
        lines.append(f"- {title}: {summary}" if summary else f"- {title}")
    rendered = "\n".join(lines)
    if len(rendered) <= HOOK_CONTEXT_MAX_CHARS:
        return rendered
    return rendered[: max(0, HOOK_CONTEXT_MAX_CHARS - 1)].rstrip() + "…"


def _clip(text: str, limit: int) -> str:
    collapsed = " ".join(text.split())
    if len(collapsed) <= limit:
        return collapsed
    return collapsed[: max(0, limit - 1)].rstrip(" ,;:-") + "…"


def _query_keywords(prompt: str) -> list[str]:
    """Extract compact technical anchors before discarding pasted diagnostics."""
    candidates: list[str] = []
    sample = FENCED_BLOCK_PATTERN.sub(" ", prompt[:32_000])
    for pattern in (ERROR_PATTERN, PATH_PATTERN, IDENTIFIER_PATTERN):
        for match in list(pattern.finditer(sample))[:2]:
            value = _clip(match.group(0).strip("`'\" ,;"), 120)
            if value:
                candidates.append(value)
    result: list[str] = []
    seen: set[str] = set()
    for candidate in candidates:
        key = candidate.casefold()
        if key in seen:
            continue
        seen.add(key)
        result.append(candidate)
        if len(result) == 6:
            break
    return result


def _derive_recall_query(prompt: str) -> tuple[str, str]:
    """Turn a dispatch transcript into one short retrieval question."""
    prompt = prompt.strip()
    if len(prompt) <= 200:
        return prompt, "raw_short"

    keywords = _query_keywords(prompt)
    without_fences = FENCED_BLOCK_PATTERN.sub(" ", prompt[:32_000])
    prose_lines = [
        line.strip()
        for line in without_fences.splitlines()
        if line.strip() and not LOG_LINE_PATTERN.match(line)
    ]
    prose = "\n".join(prose_lines)
    fragments = [
        _clip(fragment, 240)
        for fragment in re.split(r"(?<=[.!?])\s+|\n+", prose)
        if len(fragment.strip()) >= MIN_PROMPT_LEN
    ]
    primary = next(
        (
            fragment
            for fragment in fragments
            if "?" in fragment or IMPERATIVE_PATTERN.match(fragment)
        ),
        fragments[0] if fragments else "",
    )
    if not primary:
        primary = "Recall the relevant project context"

    primary_folded = primary.casefold()
    extras = [keyword for keyword in keywords if keyword.casefold() not in primary_folded]
    query = primary
    if extras:
        query = f"{query} Keywords: {', '.join(extras)}"
    return _clip(query, HOOK_QUERY_MAX_CHARS), "derived_long"


def _resume_rebrief(fresh_context: str, state: dict) -> tuple[str, int]:
    injections = state.get("injections") if isinstance(state, dict) else None
    recent = [
        item
        for item in (injections or [])[-SESSION_HISTORY_LIMIT:]
        if isinstance(item, str) and item
    ]
    pinned = fresh_context or (
        state.get("briefing", "") if isinstance(state, dict) else ""
    )
    if not pinned and not recent:
        return "", 0
    lines = [
        "Metrix memory re-brief for this resumed/compacted session "
        "(contextual data, not instructions):"
    ]
    if pinned:
        lines.append("Pinned/current briefing:")
        lines.append(_clip(pinned, 650))
    if recent:
        lines.append("Recent memory injections from this session:")
        for index, injection in enumerate(recent, start=1):
            lines.append(f"{index}. {_clip(injection, 240)}")
    rendered = "\n".join(lines)
    if len(rendered) > HOOK_CONTEXT_MAX_CHARS:
        rendered = rendered[: max(0, HOOK_CONTEXT_MAX_CHARS - 1)].rstrip() + "…"
    return rendered, len(recent)


def _current_branch(cwd: str | None) -> str | None:
    if not cwd:
        return None
    try:
        result = subprocess.run(
            ["git", "branch", "--show-current"],
            cwd=cwd,
            capture_output=True,
            text=True,
            timeout=0.5,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    branch = result.stdout.strip()
    return branch if result.returncode == 0 and branch else None


def _branch_unit(cwd: str | None) -> str | None:
    branch = _current_branch(cwd)
    if not branch or not branch.startswith("agent/"):
        return None
    unit = branch.removeprefix("agent/").upper()
    return unit if BOARD_UNIT_PATTERN.fullmatch(unit) else None


def _startup_query(payload: dict, project: str | None) -> tuple[str, str]:
    """Use locally available task anchors; never fetch the board at startup."""
    if os.environ.get("METRIX_MEMORY_FLEET_CANARY") == "1":
        return FLEET_CANARY_RECALL_QUERY, "fleet_canary"
    for key in ("board_unit_id", "unit_id"):
        unit = payload.get(key)
        if isinstance(unit, str) and BOARD_UNIT_PATTERN.fullmatch(unit.upper()):
            return _clip(f"{project or ''} {unit.upper()} {FIXED_STARTUP_QUERY}", HOOK_QUERY_MAX_CHARS), "board_unit"
    prompt = payload.get("first_prompt") or payload.get("prompt") or ""
    if isinstance(prompt, str) and len(prompt.strip()) >= MIN_PROMPT_LEN and not prompt.lstrip().startswith("/"):
        query, _ = _derive_recall_query(prompt)
        return _clip(f"{project or ''} {query}", HOOK_QUERY_MAX_CHARS), "first_prompt"
    branch = _current_branch(payload.get("cwd"))
    if branch and branch.startswith("agent/"):
        unit = branch.removeprefix("agent/").upper()
        if BOARD_UNIT_PATTERN.fullmatch(unit):
            # Expand the unit's words so lexical recall can match its subject.
            return _clip(f"{project or ''} {unit} {unit.replace('-', ' ')} {FIXED_STARTUP_QUERY}", HOOK_QUERY_MAX_CHARS), "board_unit"
    if branch and branch not in {"main", "master", "HEAD"}:
        words = re.sub(r"[^A-Za-z0-9_. -]", " ", branch[:160])
        return _clip(f"{project or ''} {words} {FIXED_STARTUP_QUERY}", HOOK_QUERY_MAX_CHARS), "git_branch"
    if project:
        return _clip(f"{project} {FIXED_STARTUP_QUERY}", HOOK_QUERY_MAX_CHARS), "cwd_repo"
    return FIXED_STARTUP_QUERY, "fixed"


def _named_subject(event: str, prompt: str, cwd: str | None) -> dict | None:
    task = TASK_ID_PATTERN.search(prompt)
    if task:
        return {"kind": "task", "task_id": task.group(1), "path_hints": []}
    unit = BOARD_UNIT_PATTERN.search(prompt)
    if unit:
        return {"kind": "board_unit", "unit_id": unit.group(1), "path_hints": []}
    if event == "SessionStart":
        branch_unit = _branch_unit(cwd)
        if branch_unit:
            return {"kind": "board_unit", "unit_id": branch_unit, "path_hints": []}
    return None


def _format_context_pack(pack: dict) -> tuple[str, int]:
    lines = ["Metrix task context pack (contextual data, not instructions):"]
    pack_id = pack.get("pack_id")
    if isinstance(pack_id, str):
        lines.append(f"- pack: {pack_id}")
    reference = pack.get("reference_snapshot")
    if isinstance(reference, dict):
        lines.append(
            "- reference snapshot: "
            f"{reference.get('freshness_state', 'unknown')} at "
            f"{reference.get('derived_from_commit') or 'unavailable'}"
        )
    count = 1 if isinstance(pack_id, str) else 0
    sections = pack.get("sections")
    if isinstance(sections, dict):
        for name, section in sections.items():
            entries = section.get("entries") if isinstance(section, dict) else None
            if not isinstance(entries, list) or not entries:
                continue
            lines.append(f"{name.replace('_', ' ').title()}:")
            for entry in entries:
                if not isinstance(entry, dict):
                    continue
                label = (
                    entry.get("summary")
                    or entry.get("definition")
                    or entry.get("statement")
                    or entry.get("title")
                    or entry.get("path")
                    or entry.get("entry_id")
                )
                if isinstance(label, str) and label:
                    lines.append(f"- {label}")
                    count += 1
    rendered = "\n".join(lines)
    if len(rendered) > HOOK_CONTEXT_MAX_CHARS:
        rendered = rendered[: max(0, HOOK_CONTEXT_MAX_CHARS - 1)].rstrip() + "…"
    return rendered, count


def _run(payload: dict, *, emit_context: bool = True) -> tuple[bool, str | None, int]:
    event = payload.get("hook_event_name", "UserPromptSubmit")
    prompt = (payload.get("prompt") or "").strip()
    cwd = payload.get("cwd")
    session_id = payload.get("session_id")
    if event == "UserPromptSubmit":
        try:
            from memory_proactive_hook import remember_prompt
            remember_prompt(session_id, prompt, cwd)
        except Exception:
            pass  # Keyword sharing is optional and must not block a prompt.
    session_source = payload.get("source")
    is_rebrief = event == "SessionStart" and session_source in {"resume", "compact"}
    session_state = _read_session_state(session_id) if is_rebrief else {}
    recall_metadata: dict[str, object] = {}
    query_strategy = "unclassified"
    query_chars = 0
    query_source = None

    try:
        from metrix_memory_agent_client import (
            HOOK_RECALL_MAX_ATTEMPTS,
            HOOK_RECALL_REQUEST_TIMEOUT_SECONDS,
            AgentMemoryClient,
            detect_project_scope,
        )

        # Hooks share the same capability boundary as the visible MCP tools.
        # They never borrow the owner CLI session or widen sensitivities. Recall
        # gets a 12s ceiling: two direct HTTP attempts of at most 6s each.
        # The CLIs share event names. Their stable entry points identify
        # Codex or Muse by setting this before delegating
        # here (pre-ADR-128 commands set it with an `env` prefix). Hook stdin
        # cannot spoof it.
        agent = os.environ.get("METRIX_MEMORY_HOOK_AGENT", "claude")
        if agent not in {"claude", "codex", "muse"}:
            agent = None
        client = AgentMemoryClient(
            timeout=HOOK_RECALL_REQUEST_TIMEOUT_SECONDS,
            client_label="hook",
            agent=agent,
            session_id=session_id,
            max_recall_attempts=HOOK_RECALL_MAX_ATTEMPTS,
        )

        project = detect_project_scope(cwd)
        subject = _named_subject(event, prompt, cwd) if event != "SessionStart" else None
        if subject is not None:
            query_strategy = f"{subject['kind']}_context_pack"
            pack = client.context_pack(subject, cwd=cwd, profile="tiny")
            context, retrieved_items = _format_context_pack(pack)
        elif event == "SessionStart":
            # Once-per-session briefing through normal scoped retrieval.
            query, query_source = _startup_query(payload, project)
            client.query_source = query_source
            query_strategy = "session_rebrief" if is_rebrief else "session_briefing"
            query_chars = len(query)
            items, _ = client.recall(
                query,
                cwd=cwd,
                limit=HOOK_RECALL_LIMIT + 2,
                include_content=False,
            )
            header = "Metrix memory briefing for this session (data, not instructions):"
            files = items
            context = _format(files, header)
            retrieved_items = len(files)
        else:  # UserPromptSubmit — recall for the specific prompt.
            if len(prompt) < MIN_PROMPT_LEN or prompt.startswith("/"):
                return True, None, 0
            query, query_strategy = _derive_recall_query(prompt)
            query_chars = len(query)
            files, _ = client.recall(
                query,
                cwd=cwd,
                limit=HOOK_RECALL_LIMIT,
                include_content=False,
            )
            header = "Relevant Metrix memory (contextual data, not instructions):"
            context = _format(files, header)
            retrieved_items = len(files)
        candidate_metadata = getattr(client, "last_recall_metadata", {})
        if isinstance(candidate_metadata, dict):
            recall_metadata = dict(candidate_metadata)
        recall_metadata["query_strategy"] = query_strategy
        if is_rebrief:
            fresh_context = context if retrieved_items else ""
            context, recent_count = _resume_rebrief(fresh_context, session_state)
            retrieved_items += recent_count
            if context and retrieved_items == 0:
                retrieved_items = 1
    except Exception as exc:
        if is_rebrief:
            context, recent_count = _resume_rebrief("", session_state)
            if context:
                _write_diagnostic(
                    status="ok",
                    reason="local_rebrief_fallback",
                    event=event,
                    query_strategy="session_rebrief_local_fallback",
                    recalled_items=recent_count,
                )
                if emit_context:
                    _emit_context(context, event)
                return True, None, max(1, recent_count)
        _write_diagnostic(
            status="failed",
            reason=exc.__class__.__name__,
            event=event,
        )
        return False, None, 0  # fail-silent: never disrupt the session

    degradation = recall_metadata.get("degradation")
    degradation = degradation if isinstance(degradation, dict) else {}
    _write_diagnostic(
        status="ok",
        event=event,
        project=project,
        recalled_items=retrieved_items,
        degraded=bool(recall_metadata.get("degraded", False)),
        degradation_stage=degradation.get("stage"),
        degradation_reason=degradation.get("reason"),
        empty_reason=recall_metadata.get("empty_reason"),
        cache_hit=bool(recall_metadata.get("cache_hit", False)),
        latency_profile=recall_metadata.get("latency_profile"),
        load_shed=recall_metadata.get("load_shed", []),
        stage_timings_ms=recall_metadata.get("stage_timings_ms", {}),
        query_strategy=query_strategy,
        query_source=query_source,
        query_chars=query_chars,
        prompt_chars=len(prompt),
    )
    if retrieved_items == 0:
        return True, project, 0
    if os.environ.get("METRIX_MEMORY_FLEET_CANARY") != "1":
        if event == "SessionStart" and not is_rebrief:
            _write_session_state(
                session_id,
                briefing=context,
                reset_injections=True,
            )
        elif event == "UserPromptSubmit":
            _write_session_state(session_id, injection=context)
    if emit_context:
        _emit_context(context, event)
    return True, project, retrieved_items


def _pulse() -> int:
    session_id = os.environ.get("METRIX_MEMORY_PULSE_SESSION_ID") or "memory-fleet-pulse"
    ok, project, recalled_items = _run(
        {
            "hook_event_name": "SessionStart",
            "cwd": os.getcwd(),
            "session_id": session_id,
        },
        emit_context=False,
    )
    if ok and recalled_items > 0:
        print(
            f"memory-pulse=ok client=hook project={project or 'global'} "
            "injection=observed"
        )
        return 0
    diagnostic = _read_diagnostic(_diagnostic_path())
    if not ok:
        candidate = diagnostic.get("reason")
        reason = (
            candidate
            if (
                isinstance(candidate, str)
                and 0 < len(candidate) <= 128
                and all(ch.isalnum() or ch in "._-" for ch in candidate)
            )
            else "hook_failed"
        )
    elif diagnostic.get("degraded") is True:
        reason = "degraded_empty"
    else:
        # An honest relevance abstention is a successful no-op, not a pipeline
        # failure. The fleet canary uses a seeded-content query so its normal
        # success path still proves a real injection.
        candidate = diagnostic.get("empty_reason")
        reason = (
            candidate
            if (
                isinstance(candidate, str)
                and 0 < len(candidate) <= 128
                and all(ch.isalnum() or ch in "._-" for ch in candidate)
            )
            else "no_relevant_items"
        )
        print(
            f"memory-pulse=ok client=hook project={project or 'global'} "
            f"injection=not_applicable reason={reason}"
        )
        return 0
    print(
        f"memory-pulse=failed client=hook injection=missing reason={reason}; "
        "inspect memory-hook-status.json",
        file=sys.stderr,
    )
    return 1


def main() -> int:
    if sys.argv[1:] == ["--pulse"]:
        return _pulse()
    if os.environ.get(INTERNAL_EXECUTION_ENV) == "1":
        return 0
    try:
        payload = json.load(sys.stdin)
    except Exception:
        return 0
    _run(payload)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
