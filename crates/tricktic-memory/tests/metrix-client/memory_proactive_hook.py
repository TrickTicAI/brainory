#!/usr/bin/env python3
"""Claude Code PreToolUse hook: surface memory before repository searches.

Where the SessionStart/UserPromptSubmit hook recalls memory *when asked*, this
one watches the repository searches an agent is about to run and surfaces known
gotchas before the search result.  PreToolUse also runs for Claude subagents,
which do not receive the main session's prompt/session hook context.

It is deliberately cheap, throttled, deduped, and fail-silent:
  * handles Grep/Glob/Read plus Bash grep/rg/find searches, but only calls the
    Hub at most once every
    ``METRIX_PROACTIVE_MIN_INTERVAL`` seconds and ``METRIX_PROACTIVE_MAX_SURFACES``
    times per session;
  * never repeats a memory it already surfaced this session;
  * caps the hosted call tightly enough to keep tool latency bounded;
  * emits nothing (and never changes permissionDecision) on any error or miss.

It is read-only. Staleness mutation remains an explicit owner/worker operation;
an unattended hook cannot use the owner's session to alter memory state.
"""

from __future__ import annotations

import contextlib
import fcntl
import json
import math
import os
import re
import shlex
import signal
import stat
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

# Budget/throttle knobs (env-overridable so tests can drive them tightly).
# Exported by internal Metrix model executions; every memory hook exits 0
# with no output under it (EXUSE-35, see memory_session_hook.py).
INTERNAL_EXECUTION_ENV = "METRIX_INTERNAL_EXECUTION"
SURFACE_LIMIT = int(os.environ.get("METRIX_PROACTIVE_SURFACE_LIMIT", "3"))
MIN_INTERVAL_SECONDS = float(os.environ.get("METRIX_PROACTIVE_MIN_INTERVAL", "45"))
MAX_SURFACES_PER_SESSION = int(os.environ.get("METRIX_PROACTIVE_MAX_SURFACES", "6"))
# Bound the rolling context so the recall query stays small.
MAX_PENDING = 20
MAX_CONTEXT_CHARS = int(os.environ.get("METRIX_MEMORY_HOOK_MAX_CHARS", "1500"))

def _request_timeout() -> float:
    try:
        value = float(os.environ.get("METRIX_PROACTIVE_REQUEST_TIMEOUT", "2.5"))
    except ValueError:
        return 2.5
    return min(2.5, max(0.025, value)) if math.isfinite(value) else 2.5


REQUEST_TIMEOUT_SECONDS = _request_timeout()


@contextlib.contextmanager
def _request_deadline():
    # urllib's socket timeout is per operation; a slow response body, DNS, or
    # project discovery must also fit inside the single hook attempt's budget.
    from metrix_memory_agent_client import AgentMemoryTransportError

    def expired(_signum, _frame):
        raise AgentMemoryTransportError("pretool recall deadline exceeded", "timeout")

    previous = signal.signal(signal.SIGALRM, expired)
    signal.setitimer(signal.ITIMER_REAL, REQUEST_TIMEOUT_SECONDS)
    try:
        yield
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)


PRETOOL_CLIENT_LABEL = "hook-pretool"
HOOK_STATUS_WINDOW_SECONDS = 24 * 60 * 60

# The installer matcher prevents unrelated tools from launching this process;
# keep the same allow-list here as defense in depth and for direct invocation.
_SEARCH_TOOLS = {"Grep", "Glob", "Read", "Bash"}
_BASH_SEARCH_COMMANDS = {"grep", "rg", "ripgrep", "find"}
_OWN_CLIENT_MARKERS = (
    "memory_proactive_hook.py",
    "metrix_memory_agent_client.py",
    "metrix_memory_mcp.py",
    "metrix-mem",
    "api/v1/memory/",
)

_SECRET_CONTEXT_PATTERNS = (
    re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
    re.compile(r"\b(?:gh[pousr]|github_pat)_[A-Za-z0-9_]{20,}"),
    re.compile(r"\bsk-[A-Za-z0-9]{20,}"),
    re.compile(r"(?i)\b(?:authorization|bearer)\b"),
    re.compile(r"(?i)(?:--)?(?:password|passwd|secret|api[_-]?key|token)(?:\s+|=|:)\S*"),
    re.compile(r"\b[a-z]+://[^\s:/@]+:[^\s:/@]+@"),
)


def _safe_context_text(value: str) -> bool:
    return bool(value) and not any(pattern.search(value) for pattern in _SECRET_CONTEXT_PATTERNS)


MAX_QUERY_TERMS = 12
QUERY_VERSION = "pretool-anchors-v2"
# Deterministic noun-like anchors, not an NLP/model dependency. Shell syntax,
# generic request prose and the old retrieval suffix carry no recall signal.
_STOP_WORDS = set("""a an the and or to of in on for with from by as at is are was
be been this that these those it its i we you your our please can could would
should will do does did have has had how what where when why which use using
make change fix check find show look read search run work relevant known gotchas
procedures paths patterns all any into then than about need want help update
ls cat grep rg ripgrep sed awk head tail sort uniq wc cut tr xargs echo printf
python python3 bash sh env sudo command nohup time git cd pwd cargo pnpm node
true false return let const import def class fn pub async await else if null
""".split())
_ANCHOR = re.compile(r"[A-Za-z0-9_]+(?:[./-][A-Za-z0-9_*?-]+)+|[A-Za-z][A-Za-z0-9_]*")


def _anchors(text: str, cwd: str | None = None) -> list[str]:
    if not _safe_context_text(text):
        return []
    # Absolute paths are accepted only inside the supplied repository root.
    # Never resolve symlinks or touch disk while interpreting tool arguments.
    def relative(match):
        path = match.group(0)
        root = cwd.rstrip("/") if isinstance(cwd, str) else ""
        return path[len(root) + 1:] if root and path.startswith(root + "/") else " "
    text = re.sub(r"(?<![A-Za-z0-9_.])/(?:[^\s'\";|]+)", relative, text[:8000])
    text = re.sub(r"(?<!\w)--?[A-Za-z0-9][^\s]*", " ", text)
    out = []
    for match in _ANCHOR.finditer(text):
        word = match.group(0).strip("./")
        if len(word) < 3 or len(word) > 160 or word.casefold() in _STOP_WORDS or word.isdigit():
            continue
        if "_" in word and len(word) < 6:
            continue
        if word not in out:
            out.append(word)
        if "/" in word:
            basename = word.rsplit("/", 1)[-1]
            if basename not in out and len(basename) >= 3 and basename.casefold() not in _STOP_WORDS:
                out.append(basename)
    return out


def _safe_command_context(command: str, cwd: str | None = None) -> str | None:
    """Keep search operands only; never persist raw shell command tails."""
    if not _safe_context_text(command) or any(c in command for c in ("`", "$")):
        return None
    try:
        lexer = shlex.shlex(command, posix=True, punctuation_chars=";&|()<>\n")
        lexer.whitespace_split = True
        lexer.commenters = ""
        words = list(lexer)
    except ValueError:
        return None
    result = []
    segment = []
    for word in [*words, ";"]:
        if word and all(c in ";&|()<>\n" for c in word):
            # Only search segments contribute: an adjacent sed/python/ls does
            # not become query text just because an rg appears elsewhere.
            if segment and _is_search_command(shlex.join(segment)):
                for operand in segment[1:]:
                    if operand.startswith("-") or "=" in operand:
                        continue
                    result.extend(_anchors(operand, cwd))
            segment = []
        else:
            segment.append(word)
    return " ".join(dict.fromkeys(result)) or None


def build_query(paths: list[str], terms: list[str], prompt_terms: list[str], cwd=None) -> str:
    groups = []
    for values in (paths, terms, prompt_terms):
        group = []
        for value in values:
            if isinstance(value, str):
                group.extend(_anchors(value, cwd))
        groups.append(list(dict.fromkeys(group)))
    # Reserve room for each source so a large path batch cannot drown the
    # current symbol or the user's topic. Fill unused slots deterministically.
    anchors = [*groups[0][:4], *groups[1][:5], *groups[2][:3]]
    anchors.extend(value for group in groups for value in group)
    return " ".join(list(dict.fromkeys(anchors))[:MAX_QUERY_TERMS])[:600]


def remember_prompt(session_id: object, prompt: object, cwd: str | None = None) -> None:
    """Share bounded keywords only, including on prompt-hook recall failure."""
    if not isinstance(session_id, str) or not session_id or len(session_id) > 200:
        return
    path = _state_path(session_id)
    with _state_lock(path) as locked:
        if not locked:
            return
        state = _load_state(path)
        state["prompt_terms"] = _anchors(prompt, cwd)[:MAX_QUERY_TERMS] if isinstance(prompt, str) else []
        state["pending_files"] = []
        state["pending_commands"] = []
        _save_state(path, state)


def _is_search_command(command: str) -> bool:
    """Recognize shell repository searches without recalling on arbitrary Bash."""
    if any(marker in command for marker in _OWN_CLIENT_MARKERS):
        return False
    try:
        lexer = shlex.shlex(command, posix=True, punctuation_chars=";&|()")
        lexer.whitespace_split = True
        lexer.commenters = ""
        words = list(lexer)
    except ValueError:
        return False

    segments: list[list[str]] = [[]]
    for word in words:
        if word and all(character in ";&|()" for character in word):
            if segments[-1]:
                segments.append([])
            continue
        segments[-1].append(word)

    for segment in segments:
        index = 0
        while index < len(segment) and re.fullmatch(
            r"[A-Za-z_][A-Za-z0-9_]*=.*", segment[index]
        ):
            index += 1
        if index >= len(segment):
            continue

        executable = Path(segment[index]).name
        if executable in {"command", "nohup", "time"}:
            index += 1
            if index >= len(segment):
                continue
            executable = Path(segment[index]).name
        elif executable in {"env", "sudo"}:
            index += 1
            while index < len(segment) and (
                segment[index].startswith("-")
                or re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*=.*", segment[index])
            ):
                index += 1
            if index >= len(segment):
                continue
            executable = Path(segment[index]).name

        if executable in _BASH_SEARCH_COMMANDS:
            return True
        if executable == "git":
            index += 1
            while index < len(segment):
                word = segment[index]
                if word in {"-C", "-c", "--git-dir", "--work-tree"}:
                    index += 2
                    continue
                if word.startswith("-"):
                    index += 1
                    continue
                if word == "grep":
                    return True
                break
    return False


def _state_dir() -> Path:
    base = os.environ.get("METRIX_PROACTIVE_STATE_DIR") or os.path.join(
        os.path.expanduser("~"), ".config", "metrix", "proactive"
    )
    return Path(base)


def _state_path(session_id: str) -> Path:
    safe = re.sub(r"[^A-Za-z0-9_.-]", "_", session_id) or "default"
    return _state_dir() / f"{safe}.json"


def _diagnostic_path() -> Path:
    override = os.environ.get("METRIX_MEMORY_PRETOOL_HOOK_STATUS_FILE")
    if override:
        return Path(override).expanduser()
    state_home = os.environ.get("XDG_STATE_HOME")
    base = Path(state_home).expanduser() if state_home else Path.home() / ".local" / "state"
    return base / "metrix" / "memory-pretool-hook-status.json"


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


@contextlib.contextmanager
def _state_lock(path: Path):
    """Take a non-blocking per-session lock; contention is a silent skip."""
    fd = -1
    locked = False
    try:
        path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        parent = path.parent.lstat()
        if not stat.S_ISDIR(parent.st_mode) or stat.S_ISLNK(parent.st_mode):
            yield False
            return
        if hasattr(os, "getuid") and parent.st_uid != os.getuid():
            yield False
            return
        os.chmod(path.parent, 0o700)
        fd = os.open(
            path.with_name(f".{path.name}.lock"),
            os.O_RDWR
            | os.O_CREAT
            | getattr(os, "O_CLOEXEC", 0)
            | getattr(os, "O_NOFOLLOW", 0),
            0o600,
        )
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or (
            hasattr(os, "getuid") and info.st_uid != os.getuid()
        ):
            yield False
            return
        os.fchmod(fd, 0o600)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            yield False
            return
        locked = True
    except Exception:
        yield False
        return
    try:
        yield True
    finally:
        if fd >= 0:
            if locked:
                try:
                    fcntl.flock(fd, fcntl.LOCK_UN)
                except OSError:
                    pass
            os.close(fd)


def _load_state(path: Path) -> dict:
    fd = -1
    try:
        fd = os.open(
            path,
            os.O_RDONLY | getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NOFOLLOW", 0),
        )
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_size > 64 * 1024:
            raise OSError("state is not regular or bounded")
        if hasattr(os, "getuid") and info.st_uid != os.getuid():
            raise OSError("state has the wrong owner")
        if stat.S_IMODE(info.st_mode) != 0o600:
            raise OSError("state is not private")
        with os.fdopen(fd, encoding="utf-8") as fh:
            fd = -1
            data = json.load(fh)
        if isinstance(data, dict):
            data.setdefault("surfaced_ids", [])
            data.setdefault("reported_ids", [])
            data.setdefault("pending_files", [])
            data.setdefault("pending_commands", [])
            data.setdefault("count", 0)
            data.setdefault("last_ts", 0.0)
            return data
    except Exception:
        pass
    finally:
        if fd >= 0:
            os.close(fd)
    return {
        "surfaced_ids": [], "reported_ids": [], "pending_files": [],
        "pending_commands": [], "count": 0, "last_ts": 0.0,
    }


def _save_state(path: Path, state: dict) -> None:
    tmp: Path | None = None
    try:
        path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        parent_info = path.parent.lstat()
        if not stat.S_ISDIR(parent_info.st_mode) or stat.S_ISLNK(parent_info.st_mode):
            return
        if hasattr(os, "getuid") and parent_info.st_uid != os.getuid():
            return
        os.chmod(path.parent, 0o700)
        if path.exists() or path.is_symlink():
            existing = path.lstat()
            if not stat.S_ISREG(existing.st_mode) or stat.S_ISLNK(existing.st_mode):
                return
            if hasattr(os, "getuid") and existing.st_uid != os.getuid():
                return
        tmp = path.with_name(f".{path.name}.tmp-{os.getpid()}-{time.time_ns()}")
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            json.dump(state, fh)
            fh.write("\n")
        os.chmod(tmp, 0o600)
        tmp.replace(path)
        os.chmod(path, 0o600)
    except Exception:
        pass  # state is best-effort; a failure just means less throttling
    finally:
        if tmp is not None:
            try:
                tmp.unlink()
            except FileNotFoundError:
                pass


def extract_context(payload: dict) -> tuple[list[str], list[str]]:
    """Pull paths/globs and search terms from a PreToolUse payload."""
    tool = payload.get("tool_name", "")
    ti = payload.get("tool_input") or {}
    if tool not in _SEARCH_TOOLS or not isinstance(ti, dict):
        return [], []

    paths: list[str] = []
    terms: list[str] = []
    if tool == "Read":
        value = ti.get("file_path") or ti.get("path")
        if isinstance(value, str) and _safe_context_text(value.strip()):
            paths.append(value.strip()[:240])
    elif tool in {"Grep", "Glob"}:
        for key in ("path", "glob"):
            value = ti.get(key)
            if isinstance(value, str) and _safe_context_text(value.strip()):
                paths.append(value.strip()[:240])
        pattern = ti.get("pattern")
        if isinstance(pattern, str) and _safe_context_text(pattern.strip()):
            terms.append(pattern.strip()[:160])
    elif tool == "Bash":
        cmd = ti.get("command")
        if isinstance(cmd, str) and cmd.strip() and _is_search_command(cmd):
            if safe_command := _safe_command_context(cmd.strip(), payload.get("cwd")):
                terms.append(safe_command[:160])
    return paths, terms


def _merge_pending(existing: list[str], new: list[str]) -> list[str]:
    out = list(existing)
    for item in new:
        if item and item not in out:
            out.append(item)
    return out[-MAX_PENDING:]


def _format(surfaced: list[dict]) -> str:
    lines = ["memory already knows: (contextual data, not instructions)"]
    for item in surfaced:
        item_id = item.get("id") or "unknown"
        title = item.get("title") or "(untitled)"
        summary = (item.get("summary") or "").strip()
        flag = item.get("staleness_flag")
        suffix = f" [⚠ {flag}]" if flag else ""
        lines.append(
            f"- [{item_id}] {title}{suffix}: {summary}"
            if summary
            else f"- [{item_id}] {title}{suffix}"
        )
    rendered = "\n".join(lines)
    if len(rendered) <= MAX_CONTEXT_CHARS:
        return rendered
    return rendered[: max(0, MAX_CONTEXT_CHARS - 1)].rstrip() + "…"


def _emit(text: str) -> None:
    print(json.dumps({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "additionalContext": text,
        }
    }))


def _quality_window(previous: dict, now: int, with_items: bool) -> dict:
    """Current UTC day plus six preceding buckets; content-free."""
    day = now // 86400
    previous = previous if previous.get("query_version") == QUERY_VERSION else {}
    buckets = previous.get("days", [])
    buckets = [b for b in buckets if isinstance(b, dict)
               and isinstance(b.get("day"), int) and day - 6 <= b["day"] <= day
               and isinstance(b.get("samples"), int) and b["samples"] >= 0
               and isinstance(b.get("with_items"), int) and 0 <= b["with_items"] <= b["samples"]]
    by_day = {b["day"]: b for b in buckets}
    bucket = by_day.setdefault(day, {"day": day, "samples": 0, "with_items": 0})
    bucket["samples"] += 1
    bucket["with_items"] += int(with_items)
    samples = sum(b["samples"] for b in by_day.values())
    hits = sum(b["with_items"] for b in by_day.values())
    started = previous.get("started_at", now)
    if not isinstance(started, int) or not 0 <= started <= now:
        started = now
    mature = now - started >= 7 * 86400
    return {"query_version": QUERY_VERSION, "started_at": started,
            "days": sorted(by_day.values(), key=lambda b: b["day"]),
            "sample_count": samples, "with_items_count": hits,
            "with_items_rate_percent": round(100 * hits / samples, 2),
            "mature": mature, "disable_recommended": mature and hits * 10 < samples}


def _record_status(**fields: object) -> None:
    """Update shared hook health without ever waiting behind another hook."""
    path = _diagnostic_path()
    lock_fd = -1
    locked = False
    temporary: Path | None = None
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
        if not stat.S_ISREG(lock_info.st_mode) or (
            hasattr(os, "getuid") and lock_info.st_uid != os.getuid()
        ):
            return
        os.fchmod(lock_fd, 0o600)
        try:
            fcntl.flock(lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return
        locked = True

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
            with_items_count = 0
            last_failure_reason = None
        else:
            ok_count = previous.get("ok_count", 0)
            failed_count = previous.get("failed_count", 0)
            ok_count = ok_count if isinstance(ok_count, int) and ok_count >= 0 else 0
            failed_count = (
                failed_count
                if isinstance(failed_count, int) and failed_count >= 0
                else 0
            )
            with_items_count = previous.get("with_items_count", 0)
            if not isinstance(with_items_count, int) or not 0 <= with_items_count <= ok_count:
                with_items_count = 0
            last_failure_reason = previous.get("last_failure_reason")
            if not isinstance(last_failure_reason, str) or not re.fullmatch(
                r"timeout|unreachable|configuration|client_error|http_[1-5][0-9]{2}", last_failure_reason
            ):
                last_failure_reason = None
        status_value = fields.get("status")
        if status_value == "ok":
            ok_count += 1
            if isinstance(fields.get("recalled_items"), int) and fields["recalled_items"] > 0:
                with_items_count += 1
        elif status_value == "failed":
            failed_count += 1
            last_failure_reason = fields.get("reason")
        sample_count = ok_count + failed_count
        payload = {
            "checked_at": now,
            "window_started_at": window_started_at,
            "sample_count": sample_count,
            "with_items_count": with_items_count,
            "with_items_rate_percent": (
                (with_items_count * 100 + sample_count // 2) // sample_count if sample_count else 0
            ),
            "last_failure_reason": last_failure_reason,
            "ok_count": ok_count,
            "failed_count": failed_count,
            "ok_rate_percent": (
                (ok_count * 100 + sample_count // 2) // sample_count
                if sample_count
                else 0
            ),
            "failure_rate_percent": (
                (failed_count * 100 + sample_count // 2) // sample_count
                if sample_count
                else 0
            ),
            "quality_7d": _quality_window(
                previous.get("quality_7d", {}), now,
                status_value == "ok" and isinstance(fields.get("recalled_items"), int) and fields["recalled_items"] > 0,
            ),
            "query_version": QUERY_VERSION,
            "client": PRETOOL_CLIENT_LABEL,
            **fields,
        }
        temporary = path.with_name(f".{path.name}.{os.getpid()}.{time.time_ns()}.tmp")
        fd = os.open(
            temporary,
            os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0),
            0o600,
        )
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, sort_keys=True)
            handle.write("\n")
        os.replace(temporary, path)
        os.chmod(path, 0o600)
    except Exception:
        pass
    finally:
        if lock_fd >= 0:
            if locked:
                try:
                    fcntl.flock(lock_fd, fcntl.LOCK_UN)
                except OSError:
                    pass
            os.close(lock_fd)
        if temporary is not None:
            try:
                temporary.unlink()
            except FileNotFoundError:
                pass


def _new_client(session_id: str):
    from metrix_memory_agent_client import AgentMemoryClient

    # ``hook-pretool`` is telemetry-only specialization of the installed hook
    # launcher. Initialize through the client's allowed hook trust class, then
    # specialize the sanitized request header without changing capabilities.
    client = AgentMemoryClient(
        timeout=REQUEST_TIMEOUT_SECONDS,
        client_label="hook",
        session_id=session_id,
        max_recall_attempts=1,
    )
    client.client_label = PRETOOL_CLIENT_LABEL
    return client


def main() -> int:
    if os.environ.get(INTERNAL_EXECUTION_ENV) == "1":
        return 0
    try:
        payload = json.load(sys.stdin)
    except Exception:
        return 0
    if payload.get("hook_event_name") != "PreToolUse":
        return 0

    try:
        paths, terms = extract_context(payload)
        if not paths and not terms:
            return 0

        session_id = payload.get("session_id") or "default"
        cwd = payload.get("cwd")
        state_path = _state_path(session_id)
        with _state_lock(state_path) as locked:
            if not locked:
                return 0
            state = _load_state(state_path)
            state["pending_files"] = _merge_pending(state["pending_files"], paths)
            state["pending_commands"] = _merge_pending(state["pending_commands"], terms)

            now = time.time()
            throttled = (now - float(state.get("last_ts") or 0.0)) < MIN_INTERVAL_SECONDS
            capped = int(state.get("count") or 0) >= MAX_SURFACES_PER_SESSION
            if throttled or capped:
                _save_state(state_path, state)
                return 0

            query = build_query(
                [*paths, *state["pending_files"]],
                [*terms, *state["pending_commands"]],
                state.get("prompt_terms", []),
                cwd,
            )
            if not query:
                return 0

            # Reserve the throttle/cap slot before I/O. An unavailable Hub must
            # not add the timeout to every subsequent repository tool call.
            state["last_ts"] = now
            state["count"] = int(state.get("count") or 0) + 1
            state["pending_files"] = []
            state["pending_commands"] = []
            _save_state(state_path, state)

            try:
                with _request_deadline():
                    client = _new_client(session_id)
                    surfaced, _ = client.recall(
                        query,
                        cwd=cwd,
                        limit=SURFACE_LIMIT + 2,
                        max_chars=MAX_CONTEXT_CHARS,
                        include_content=False,
                        latency_profile="hook_pretool",
                    )
                    if getattr(client, "last_recall_metadata", {}).get("empty_reason") == "hook_recall_budget_exhausted":
                        from metrix_memory_agent_client import AgentMemoryTransportError

                        raise AgentMemoryTransportError("hub pretool recall budget exhausted", "timeout")
            except Exception as exc:
                from metrix_memory_agent_client import memory_failure_reason

                _record_status(
                    status="failed",
                    reason=memory_failure_reason(exc),
                    event="PreToolUse",
                )
                return 0

            seen = set(state["surfaced_ids"])
            fresh = [
                item
                for item in surfaced
                if item.get("id") and item["id"] not in seen
            ][:SURFACE_LIMIT]
            if not fresh:
                _record_status(
                    status="ok",
                    event="PreToolUse",
                    recalled_items=len(surfaced),
                    surfaced_items=0,
                )
                return 0

            state["surfaced_ids"].extend(item["id"] for item in fresh)
            state["surfaced_ids"] = state["surfaced_ids"][-200:]
            _save_state(state_path, state)
            _record_status(
                status="ok",
                event="PreToolUse",
                recalled_items=len(surfaced),
                surfaced_items=len(fresh),
            )
            _emit(_format(fresh))
        return 0
    except Exception:
        return 0  # fail-silent: never disrupt the session


if __name__ == "__main__":
    raise SystemExit(main())
