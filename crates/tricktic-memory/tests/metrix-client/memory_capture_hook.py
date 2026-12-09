#!/usr/bin/env python3
"""Claude Code hook: checkpoint and finalize sessions as episodic memory.

Wire this as a Stop, SessionEnd, and PreCompact hook so every completed turn is
checkpointed and every clean session leaves durable memory behind automatically
— no need to tell it "go remember what you did". A periodic idle sweep finalizes
transcripts whose process never reached SessionEnd. It is the cheap CAPTURE end
of auto-memory: it ships raw session material (what was asked, files touched,
commands run) as a working-set handoff, and the hub's consolidation worker
distills final handoffs into durable memory candidates asynchronously. Nothing
is promoted here.

Design constraints, in order of importance:
- Fail-silent and non-blocking: any error, missing stack, or trivial session
  produces no output and never disrupts the session. Always exits 0.
- No secrets: every captured string is run through the same secret scanner the
  write path uses; matched spans are replaced with labeled redaction markers.
- Scoped to the repo: the handoff lands in the current project's memory (falling
  back to global only when there is no repo), mirroring recall/remember.
- Idempotent: checkpoints use a content revision and final captures use the
  session/message revision, so re-fires and sweep/SessionEnd races converge.

Reads the hook event JSON on stdin (hook_event_name, session_id,
transcript_path, cwd, reason) and posts one handoff.
"""

from __future__ import annotations

import glob
import hashlib
import json
import os
import re
import secrets
import stat
import sys
import time
from contextlib import contextmanager
from pathlib import Path

import fcntl

sys.path.insert(0, str(Path(__file__).resolve().parent))

# Bounds so the hook stays cheap even on very long sessions. Transcript size is
# intentionally not bounded: parsing resumes from the last durable byte offset.
# The bound applies to one JSONL record so an attacker-controlled line cannot
# force an unbounded allocation.
# Exported by internal Metrix model executions; every memory hook exits 0
# with no output under it (EXUSE-35, see memory_session_hook.py).
INTERNAL_EXECUTION_ENV = "METRIX_INTERNAL_EXECUTION"
MAX_TRANSCRIPT_BYTES = 8 * 1024 * 1024
MAX_ITEMS = 40  # cap files_touched / commands_run
MAX_CMD_LEN = 200
MAX_PATH_LEN = 600
MAX_PROMPT_LEN = 600
# The Hub retains the structured snapshot as episodic evidence, but the
# recallable memory item must stay compact. Leave room for the server-authored
# heading and the highest-value structured fields inside its 1,500-char cap.
MAX_HANDOFF_SUMMARY_CHARS = 1_200
CAPTURE_CURSOR_GUARD_BYTES = 4 * 1024
EDIT_TOOLS = {"Edit", "Write", "MultiEdit", "NotebookEdit"}
EXPLORATION_TOOLS = {"grep", "glob", "read", "readfile", "websearch", "webfetch"}
READ_TOOLS = {"read", "readfile"}
# SessionEnd reasons that are not a real end of work — skip them.
SKIP_END_REASONS = {"resume"}
MAX_USAGE_COUNT = 1_000_000_000
MAX_CAPTURE_OFFSET = (1 << 63) - 1

# The outbox is deliberately small. A capture is a compact handoff, not a raw
# transcript, and a machine that cannot reach the Hub for a week needs operator
# attention instead of unbounded local retention.
OUTBOX_VERSION = 1
MAX_OUTBOX_ENTRIES = 128
MAX_OUTBOX_BYTES = 4 * 1024 * 1024
MAX_OUTBOX_RECORD_BYTES = 128 * 1024
MAX_OUTBOX_AGE_SECONDS = 7 * 24 * 60 * 60
MAX_QUARANTINE_ENTRIES = 32
MAX_QUARANTINE_AGE_SECONDS = 30 * 24 * 60 * 60
MAX_DELIVERY_ATTEMPTS = 8
MAX_FLUSH_PER_INVOCATION = 3
MAX_QUARANTINE_REDRAIN_ATTEMPTS = 3
MAX_QUARANTINE_REDRAIN_PER_CONTACT = 3
RETRY_BASE_SECONDS = 30
RETRY_CAP_SECONDS = 6 * 60 * 60

# Idle capture is deliberately conservative and bounded. Stop covers normal
# completed turns; this sweep is the backstop for abandoned/backgrounded
# sessions whose process never emitted SessionEnd.
DEFAULT_IDLE_SECONDS = 2 * 60 * 60
MAX_SWEEP_SCAN_FILES = 256
MAX_SWEEP_CAPTURES = 8
MAX_CAPTURE_RECEIPTS = 1024
MAX_CAPTURE_RECEIPT_AGE_SECONDS = 30 * 24 * 60 * 60
CAPTURE_RECEIPT_VERSION = 2
DELIVERY_RECEIPT_VERSION = 1
MAX_DELIVERY_RECEIPTS = 1_024
MAX_DELIVERY_RECEIPT_AGE_SECONDS = 30 * 24 * 60 * 60
CAPTURE_DIAGNOSTIC_VERSION = 1
HOOK_STATUS_WINDOW_SECONDS = 24 * 60 * 60
CODEX_SESSION_ID_RE = re.compile(
    r"([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-"
    r"[0-9a-fA-F]{4}-[0-9a-fA-F]{12})$"
)


def _capture_state_dir() -> Path:
    override = os.environ.get("METRIX_MEMORY_CAPTURE_STATE_DIR")
    if override:
        return Path(override).expanduser()
    state_home = os.environ.get("XDG_STATE_HOME")
    base = Path(state_home).expanduser() if state_home else Path.home() / ".local" / "state"
    return base / "metrix" / "memory-capture"


def _hook_diagnostic_path() -> Path:
    override = os.environ.get("METRIX_MEMORY_HOOK_STATUS_FILE")
    if override:
        return Path(override).expanduser()
    state_home = os.environ.get("XDG_STATE_HOME")
    base = Path(state_home).expanduser() if state_home else Path.home() / ".local" / "state"
    return base / "metrix" / "memory-hook-status.json"


def _empty_capture_progress() -> dict:
    return {
        "byte_offset": 0,
        "file_id": "",
        "cursor_guard": "",
        "rolling_revision": "",
        "message_count": 0,
        "prompt_count": 0,
        "usage_components": _empty_usage(),
        "effort": _empty_effort(),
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


def _record_hook_capture_diagnostic(
    counter: str,
    count: int,
    *,
    failed: bool = False,
) -> None:
    """Mirror a content-free capture signal into shared host hook health."""
    if counter not in {"skipped_oversize", "parsed_empty"}:
        return
    if not isinstance(count, int) or count <= 0:
        return
    path = _hook_diagnostic_path()
    lock_fd = -1
    tmp: Path | None = None
    try:
        path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        parent = path.parent.lstat()
        if (
            not stat.S_ISDIR(parent.st_mode)
            or stat.S_ISLNK(parent.st_mode)
            or (hasattr(os, "getuid") and parent.st_uid != os.getuid())
        ):
            return
        os.chmod(path.parent, 0o700)
        lock_path = path.with_name(f".{path.name}.lock")
        lock_fd = os.open(
            lock_path,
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

        previous = {}
        if path.exists() or path.is_symlink():
            current = path.lstat()
            if (
                not stat.S_ISREG(current.st_mode)
                or stat.S_ISLNK(current.st_mode)
                or current.st_size <= 0
                or current.st_size > 16 * 1024
                or (hasattr(os, "getuid") and current.st_uid != os.getuid())
            ):
                return
            try:
                value = json.loads(path.read_text(encoding="utf-8"))
                if isinstance(value, dict):
                    previous = value
            except Exception:
                previous = {}

        now = int(time.time())
        window_started_at = previous.get("window_started_at")
        if (
            not isinstance(window_started_at, int)
            or window_started_at < 0
            or window_started_at > now
            or now - window_started_at >= HOOK_STATUS_WINDOW_SECONDS
        ):
            window_started_at = now
            counter_values = {"skipped_oversize": 0, "parsed_empty": 0}
            ok_count = 0
            failed_count = 0
        else:
            counter_values = {}
            for field in ("skipped_oversize", "parsed_empty"):
                value = previous.get(field, 0)
                counter_values[field] = (
                    value if isinstance(value, int) and value >= 0 else 0
                )
            ok_count = previous.get("ok_count", 0)
            failed_count = previous.get("failed_count", 0)
            ok_count = ok_count if isinstance(ok_count, int) and ok_count >= 0 else 0
            failed_count = (
                failed_count
                if isinstance(failed_count, int) and failed_count >= 0
                else 0
            )

        if failed:
            failed_count = min(MAX_USAGE_COUNT, failed_count + count)
        counter_values[counter] = min(
            MAX_USAGE_COUNT,
            counter_values[counter] + count,
        )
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

        allowed = {
            "sample_count",
            "ok_count",
            "failed_count",
            "ok_rate_percent",
            "failure_rate_percent",
            "status",
            "reason",
            "event",
            "project",
            "recalled_items",
            "skipped_oversize",
            "parsed_empty",
        }
        payload = {key: previous[key] for key in allowed if key in previous}
        payload.update(
            {
                "checked_at": now,
                "window_started_at": window_started_at,
                "sample_count": sample_count,
                "ok_count": ok_count,
                "failed_count": failed_count,
                "ok_rate_percent": ok_rate_percent,
                "failure_rate_percent": failure_rate_percent,
                "skipped_oversize": counter_values["skipped_oversize"],
                "parsed_empty": counter_values["parsed_empty"],
            }
        )
        if failed:
            payload.update(status="failed", reason="capture_parsed_empty")
        tmp = path.with_name(f".{path.name}.{os.getpid()}.{secrets.token_hex(4)}.tmp")
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, sort_keys=True)
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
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


def _record_hook_oversize_skips(count: int) -> None:
    _record_hook_capture_diagnostic("skipped_oversize", count)


def _record_hook_parsed_empty(count: int) -> None:
    _record_hook_capture_diagnostic("parsed_empty", count, failed=True)


def _safe_failure_reason(exc: Exception) -> tuple[str, bool]:
    """Return a content-free reason and whether retrying could help."""
    name = exc.__class__.__name__
    if name == "MemorySecretError":
        return "secret_rejected", False
    message = str(exc).lower()
    for code in (400, 403, 404, 405, 409, 413, 415, 422):
        if f"http {code}" in message:
            # The client includes the Hub envelope code immediately after HTTP
            # status. Persist only that bounded machine code, never its message
            # (which can echo submitted content or credentials).
            match = re.search(rf"HTTP {code} ([A-Z][A-Z0-9_]{{1,63}}):", str(exc))
            reason = f"http_{code}"
            if match:
                reason += ":" + match.group(1)
            return reason, False
    if "owner credentials not found" in message:
        return "credentials_unavailable", True
    if "cannot reach hub api" in message:
        return "hub_unreachable", True
    if "http 401" in message:
        return "authentication_unavailable", True
    if "http 429" in message:
        return "rate_limited", True
    if "http 5" in message:
        return "hub_server_error", True
    return "delivery_error", True


class CaptureOutbox:
    """Atomic, bounded, secret-screened local handoff retry queue.

    Payloads are keyed by their server idempotency key, so hook re-fires cannot
    create duplicate queue entries. A separate bounded receipt set remembers
    which transcript revision has already been finalized; receipt filenames and
    contents contain only hashes and counters, never transcript paths or session
    IDs. Directory and file modes are repaired on every access. Malformed
    records become content-free quarantine markers; older secret-bearing records
    are atomically scrubbed before replay.
    """

    def __init__(
        self,
        root: Path | str | None = None,
        *,
        now=None,
        max_entries: int = MAX_OUTBOX_ENTRIES,
        max_bytes: int = MAX_OUTBOX_BYTES,
        max_age_seconds: int = MAX_OUTBOX_AGE_SECONDS,
        max_attempts: int = MAX_DELIVERY_ATTEMPTS,
        max_flush: int = MAX_FLUSH_PER_INVOCATION,
    ):
        self.root = Path(root) if root is not None else _capture_state_dir()
        self.queue_dir = self.root / "queue"
        self.quarantine_dir = self.root / "quarantine"
        self.receipts_dir = self.root / "receipts"
        self.delivery_receipts_dir = self.root / "delivery-receipts"
        self.diagnostics_path = self.root / "diagnostics.json"
        self.lock_path = self.root / ".lock"
        self._now = now or time.time
        self.max_entries = max(1, max_entries)
        self.max_bytes = max(1, max_bytes)
        self.max_age_seconds = max(1, max_age_seconds)
        self.max_attempts = max(1, max_attempts)
        self.max_flush = max(1, max_flush)

    @staticmethod
    def _digest(value: str) -> str:
        return hashlib.sha256(value.encode("utf-8", errors="replace")).hexdigest()

    def _secure_dir(self, path: Path) -> None:
        path.mkdir(mode=0o700, parents=True, exist_ok=True)
        info = path.lstat()
        if not stat.S_ISDIR(info.st_mode) or stat.S_ISLNK(info.st_mode):
            raise OSError("capture state path is not a private directory")
        os.chmod(path, 0o700)

    def _ensure_dirs(self) -> None:
        self._secure_dir(self.root)
        self._secure_dir(self.queue_dir)
        self._secure_dir(self.quarantine_dir)
        self._secure_dir(self.receipts_dir)
        self._secure_dir(self.delivery_receipts_dir)

    @contextmanager
    def _locked(self):
        self._ensure_dirs()
        fd = os.open(self.lock_path, os.O_RDWR | os.O_CREAT, 0o600)
        try:
            os.fchmod(fd, 0o600)
            fcntl.flock(fd, fcntl.LOCK_EX)
            yield
        finally:
            fcntl.flock(fd, fcntl.LOCK_UN)
            os.close(fd)

    def _atomic_write(self, path: Path, value: dict) -> None:
        raw = json.dumps(value, sort_keys=True, separators=(",", ":")).encode("utf-8")
        if len(raw) > MAX_OUTBOX_RECORD_BYTES:
            raise ValueError("capture outbox record exceeds local size limit")
        tmp = path.parent / f".{path.name}.{os.getpid()}.{secrets.token_hex(4)}.tmp"
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        try:
            with os.fdopen(fd, "wb") as fh:
                fh.write(raw)
                fh.flush()
                os.fsync(fh.fileno())
            os.replace(tmp, path)
            os.chmod(path, 0o600)
            dir_fd = os.open(path.parent, os.O_RDONLY)
            try:
                os.fsync(dir_fd)
            finally:
                os.close(dir_fd)
        finally:
            try:
                tmp.unlink()
            except FileNotFoundError:
                pass

    def _record_path(self, handoff: dict) -> Path:
        key = handoff.get("idempotency_key")
        if not isinstance(key, str) or not key or len(key) > 512:
            raise ValueError("capture handoff requires a bounded idempotency key")
        return self.queue_dir / f"{self._digest(key)}.json"

    def _quarantine_marker(self, reason: str, source: str) -> None:
        marker = {
            "version": OUTBOX_VERSION,
            "quarantined_at": self._now(),
            "reason": reason,
            "source_digest": self._digest(source),
        }
        name = f"{int(self._now())}-{self._digest(source + reason)[:24]}.json"
        self._atomic_write(self.quarantine_dir / name, marker)
        self._prune_quarantine_locked()

    def _quarantine_valid(self, path: Path, record: dict, reason: str) -> None:
        safe = dict(record)
        safe["quarantined_at"] = self._now()
        safe["quarantine_reason"] = reason
        name = f"{int(self._now())}-{path.stem[:24]}.json"
        self._atomic_write(self.quarantine_dir / name, safe)
        try:
            path.unlink()
        except FileNotFoundError:
            pass
        self._prune_quarantine_locked()

    def _quarantine_invalid(self, path: Path, reason: str) -> None:
        self._quarantine_marker(reason, path.name)
        try:
            path.unlink()
        except FileNotFoundError:
            pass

    def _load_record_locked(self, path: Path, scan, redact=None) -> dict | None:
        try:
            info = path.lstat()
            if not stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode):
                self._quarantine_invalid(path, "unsafe_record_type")
                return None
            if info.st_size <= 0 or info.st_size > MAX_OUTBOX_RECORD_BYTES:
                self._quarantine_invalid(path, "invalid_record_size")
                return None
            os.chmod(path, 0o600)
            record = json.loads(path.read_text(encoding="utf-8"))
        except Exception:
            self._quarantine_invalid(path, "malformed_record")
            return None
        handoff = record.get("handoff") if isinstance(record, dict) else None
        valid = (
            record.get("version") == OUTBOX_VERSION
            and isinstance(record.get("created_at"), (int, float))
            and isinstance(record.get("attempts"), int)
            and isinstance(record.get("next_attempt_at"), (int, float))
            and isinstance(handoff, dict)
            and isinstance(handoff.get("idempotency_key"), str)
        )
        if not valid:
            self._quarantine_invalid(path, "invalid_record_schema")
            return None
        if scan(record):
            if redact is None:
                self._quarantine_invalid(path, "secret_detected")
                return None
            record, _ = redact(record)
            if scan(record):
                self._quarantine_invalid(path, "secret_redaction_failed")
                return None
            # Repair records written by an older scanner before they are read
            # again or sent. The atomic rewrite removes raw credentials at rest.
            self._atomic_write(path, record)
        return record

    def _prune_quarantine_locked(self) -> None:
        now = self._now()
        records = []
        for path in self.quarantine_dir.glob("*.json"):
            try:
                info = path.lstat()
                if not stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode):
                    path.unlink()
                    continue
                os.chmod(path, 0o600)
                age = now - info.st_mtime
                if age > MAX_QUARANTINE_AGE_SECONDS:
                    path.unlink()
                    continue
                records.append((info.st_mtime, path))
            except OSError:
                continue
        for _, path in sorted(records)[:-MAX_QUARANTINE_ENTRIES]:
            try:
                path.unlink()
            except FileNotFoundError:
                pass

    def _record_dropped_locked(self, path: Path, record: dict, reason: str) -> None:
        """Replace an exhausted payload with a bounded, content-free receipt."""
        handoff = record.get("handoff") if isinstance(record, dict) else None
        key = handoff.get("idempotency_key") if isinstance(handoff, dict) else path.name
        key = key if isinstance(key, str) and key else path.name
        dropped_at = self._now()
        receipt = {
            "version": DELIVERY_RECEIPT_VERSION,
            "idempotency_key_digest": self._digest(key),
            "status": "dropped",
            "reason": reason,
            "attempts": max(0, int(record.get("attempts", 0)))
            + max(0, int(record.get("redrain_attempts", 0))),
            "dropped_at": dropped_at,
        }
        name = f"{int(dropped_at)}-{self._digest(key)[:24]}.json"
        self._atomic_write(self.delivery_receipts_dir / name, receipt)
        path.unlink(missing_ok=True)
        self._prune_delivery_receipts_locked()

    def _prune_delivery_receipts_locked(self) -> None:
        now = self._now()
        receipts = []
        for path in self.delivery_receipts_dir.glob("*.json"):
            try:
                info = path.lstat()
                if not stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode):
                    path.unlink(missing_ok=True)
                    continue
                os.chmod(path, 0o600)
                value = json.loads(path.read_text(encoding="utf-8"))
                valid = (
                    isinstance(value, dict)
                    and value.get("version") == DELIVERY_RECEIPT_VERSION
                    and value.get("status") == "dropped"
                    and isinstance(value.get("idempotency_key_digest"), str)
                    and isinstance(value.get("reason"), str)
                    and isinstance(value.get("attempts"), int)
                    and isinstance(value.get("dropped_at"), (int, float))
                )
                if not valid or now - float(value["dropped_at"]) > MAX_DELIVERY_RECEIPT_AGE_SECONDS:
                    path.unlink(missing_ok=True)
                    continue
                receipts.append((float(value["dropped_at"]), path))
            except Exception:
                path.unlink(missing_ok=True)
        for _, path in sorted(receipts)[:-MAX_DELIVERY_RECEIPTS]:
            path.unlink(missing_ok=True)

    def _records_locked(self, scan, redact=None) -> list[tuple[Path, dict, int]]:
        now = self._now()
        records: list[tuple[Path, dict, int]] = []
        for path in self.queue_dir.glob("*.json"):
            record = self._load_record_locked(path, scan, redact)
            if record is None:
                continue
            try:
                size = path.lstat().st_size
            except OSError:
                continue
            if now - float(record["created_at"]) > self.max_age_seconds:
                self._quarantine_valid(path, record, "expired")
                continue
            records.append((path, record, size))
        records.sort(key=lambda item: (float(item[1]["created_at"]), item[0].name))
        total = sum(item[2] for item in records)
        while records and (len(records) > self.max_entries or total > self.max_bytes):
            path, record, size = records.pop(0)
            total -= size
            self._quarantine_valid(path, record, "queue_capacity")
        self._prune_quarantine_locked()
        return records

    def enqueue(self, handoff: dict, scan, redact=None) -> str:
        """Queue once. Return queued, duplicate, rejected_secret, or rejected."""
        try:
            with self._locked():
                if scan(handoff):
                    self._quarantine_marker("secret_rejected", "new-handoff")
                    return "rejected_secret"
                path = self._record_path(handoff)
                existing = self._records_locked(scan, redact)
                if any(candidate == path for candidate, _, _ in existing):
                    return "duplicate"
                now = self._now()
                self._atomic_write(path, {
                    "version": OUTBOX_VERSION,
                    "created_at": now,
                    "attempts": 0,
                    "next_attempt_at": now,
                    "last_failure": "initial_delivery_failed",
                    "handoff": handoff,
                })
                self._records_locked(scan, redact)
                return "queued" if path.exists() else "quarantined"
        except Exception:
            return "rejected"

    def contains(self, handoff: dict, scan, redact=None) -> bool:
        try:
            with self._locked():
                path = self._record_path(handoff)
                return any(
                    candidate == path
                    for candidate, _, _ in self._records_locked(scan, redact)
                )
        except Exception:
            return False

    def discard(self, handoff: dict) -> None:
        try:
            with self._locked():
                path = self._record_path(handoff)
                path.unlink(missing_ok=True)
        except Exception:
            pass

    def _receipt_path(self, source_identity: str) -> Path:
        if not isinstance(source_identity, str) or not source_identity:
            raise ValueError("capture receipt requires a source identity")
        return self.receipts_dir / f"{self._digest(source_identity)}.json"

    def _load_receipt_locked(self, path: Path) -> dict | None:
        try:
            info = path.lstat()
            if (
                not stat.S_ISREG(info.st_mode)
                or stat.S_ISLNK(info.st_mode)
                or info.st_size <= 0
                or info.st_size > MAX_OUTBOX_RECORD_BYTES
            ):
                path.unlink(missing_ok=True)
                return None
            os.chmod(path, 0o600)
            value = json.loads(path.read_text(encoding="utf-8"))
            if not isinstance(value, dict):
                path.unlink(missing_ok=True)
                return None
            version = value.get("version")
            if (
                version not in (1, CAPTURE_RECEIPT_VERSION)
                or not isinstance(value.get("source_digest"), str)
                or not isinstance(value.get("revision"), str)
                or not isinstance(value.get("updated_at"), (int, float))
                or not isinstance(value.get("checkpointed"), bool)
                or not isinstance(value.get("finalized"), bool)
                or not isinstance(value.get("source_stamp", ""), str)
            ):
                path.unlink(missing_ok=True)
                return None
            if version == 1:
                # V1 had no safe resume cursor. Normalize in memory and re-read
                # once from byte zero; the next durable capture writes V2.
                value = {
                    **value,
                    **_empty_capture_progress(),
                    "version": CAPTURE_RECEIPT_VERSION,
                    "deferred_reason": "",
                }
                return value
            byte_offset = value.get("byte_offset")
            if (
                not isinstance(byte_offset, int)
                or byte_offset < 0
                or byte_offset > MAX_CAPTURE_OFFSET
            ):
                path.unlink(missing_ok=True)
                return None
            progress = {
                "message_count": value.get("message_count"),
                "prompt_count": value.get("prompt_count"),
                "file_count": value.get("file_count"),
                "command_count": value.get("command_count"),
            }
            if any(
                not isinstance(item, int) or item < 0 or item > MAX_USAGE_COUNT
                for item in progress.values()
            ):
                path.unlink(missing_ok=True)
                return None
            if (
                not isinstance(value.get("file_id"), str)
                or len(value["file_id"]) > 128
                or not isinstance(value.get("rolling_revision"), str)
                or len(value["rolling_revision"]) > 80
                or value["rolling_revision"] != value["revision"]
                or not isinstance(value.get("cursor_guard"), str)
                or len(value["cursor_guard"]) > 80
                or not isinstance(value.get("first_prompt"), str)
                or len(value["first_prompt"]) > MAX_PROMPT_LEN
                or not isinstance(value.get("last_prompt"), str)
                or len(value["last_prompt"]) > MAX_PROMPT_LEN
                or not isinstance(value.get("assistant_tail"), str)
                or len(value["assistant_tail"]) > MAX_PROMPT_LEN
                or not isinstance(value.get("source_schema", ""), str)
                or len(value.get("source_schema", "")) > 80
                or not isinstance(value.get("source_version", ""), str)
                or len(value.get("source_version", "")) > 80
                or not isinstance(value.get("deferred_reason", ""), str)
                or value.get("deferred_reason", "") not in {"", "parsed_empty"}
            ):
                path.unlink(missing_ok=True)
                return None
            for field, limit in (
                ("files_touched", MAX_PATH_LEN),
                ("commands_run", MAX_CMD_LEN),
            ):
                items = value.get(field)
                if (
                    not isinstance(items, list)
                    or len(items) > MAX_ITEMS
                    or any(
                        not isinstance(item, str) or len(item) > limit
                        for item in items
                    )
                ):
                    path.unlink(missing_ok=True)
                    return None
            usage = value.get("usage_components")
            effort = value.get("effort")
            if (
                not isinstance(usage, dict)
                or set(usage) != set(_empty_usage())
                or any(
                    not isinstance(item, int)
                    or item < 0
                    or item > MAX_USAGE_COUNT
                    for item in usage.values()
                )
                or not isinstance(effort, dict)
                or set(effort) != set(_empty_effort())
                or any(
                    not isinstance(item, int)
                    or item < 0
                    or item > MAX_USAGE_COUNT
                    for item in effort.values()
                )
            ):
                path.unlink(missing_ok=True)
                return None
            return value
        except Exception:
            try:
                path.unlink(missing_ok=True)
            except Exception:
                pass
            return None

    def _prune_receipts_locked(self) -> None:
        now = self._now()
        receipts = []
        for path in self.receipts_dir.glob("*.json"):
            value = self._load_receipt_locked(path)
            if value is None:
                continue
            age = now - float(value["updated_at"])
            if age > MAX_CAPTURE_RECEIPT_AGE_SECONDS:
                path.unlink(missing_ok=True)
                continue
            receipts.append((float(value["updated_at"]), path))
        for _, path in sorted(receipts)[:-MAX_CAPTURE_RECEIPTS]:
            path.unlink(missing_ok=True)

    def mark_capture(
        self,
        source_identity: str,
        revision: str,
        *,
        finalized: bool,
        source_stamp: str = "",
        progress: dict | None = None,
        deferred_reason: str = "",
    ) -> None:
        """Record a durably queued/delivered revision without storing its identity."""
        try:
            if not isinstance(revision, str) or not revision or len(revision) > 80:
                return
            if deferred_reason not in {"", "parsed_empty"}:
                return
            with self._locked():
                path = self._receipt_path(source_identity)
                current = self._load_receipt_locked(path)
                if current is None or current.get("revision") != revision:
                    current = {
                        "version": CAPTURE_RECEIPT_VERSION,
                        "source_digest": self._digest(source_identity),
                        "revision": revision,
                        "checkpointed": False,
                        "finalized": False,
                        "source_stamp": "",
                        "deferred_reason": "",
                        **_empty_capture_progress(),
                    }
                if progress is not None:
                    byte_offset = progress.get("byte_offset", 0)
                    current["byte_offset"] = (
                        min(byte_offset, MAX_CAPTURE_OFFSET)
                        if isinstance(byte_offset, int) and byte_offset >= 0
                        else 0
                    )
                    for field in (
                        "message_count",
                        "prompt_count",
                        "file_count",
                        "command_count",
                    ):
                        candidate = progress.get(field, 0)
                        current[field] = (
                            min(candidate, MAX_USAGE_COUNT)
                            if isinstance(candidate, int) and candidate >= 0
                            else 0
                        )
                    for field, limit in (
                        ("file_id", 128),
                        ("cursor_guard", 80),
                        ("rolling_revision", 80),
                        ("first_prompt", MAX_PROMPT_LEN),
                        ("last_prompt", MAX_PROMPT_LEN),
                        ("assistant_tail", MAX_PROMPT_LEN),
                        ("source_schema", 80),
                        ("source_version", 80),
                    ):
                        candidate = progress.get(field, "")
                        current[field] = (
                            candidate[:limit] if isinstance(candidate, str) else ""
                        )
                    for field, limit in (
                        ("files_touched", MAX_PATH_LEN),
                        ("commands_run", MAX_CMD_LEN),
                    ):
                        candidate = progress.get(field, [])
                        current[field] = (
                            [
                                item[:limit]
                                for item in candidate[:MAX_ITEMS]
                                if isinstance(item, str)
                            ]
                            if isinstance(candidate, list)
                            else []
                        )
                    current["usage_components"] = {
                        key: min(
                            value,
                            MAX_USAGE_COUNT,
                        )
                        if isinstance(value, int) and value >= 0
                        else 0
                        for key, value in (
                            progress.get("usage_components")
                            if isinstance(progress.get("usage_components"), dict)
                            else {}
                        ).items()
                        if key in _empty_usage()
                    }
                    for key in _empty_usage():
                        current["usage_components"].setdefault(key, 0)
                    current["effort"] = {
                        key: min(value, MAX_USAGE_COUNT)
                        if isinstance(value, int) and value >= 0
                        else 0
                        for key, value in (
                            progress.get("effort")
                            if isinstance(progress.get("effort"), dict)
                            else {}
                        ).items()
                        if key in _empty_effort()
                    }
                    for key in _empty_effort():
                        current["effort"].setdefault(key, 0)
                    current["rolling_revision"] = revision
                current["checkpointed"] = not deferred_reason
                current["finalized"] = bool(
                    not deferred_reason and (current["finalized"] or finalized)
                )
                current["deferred_reason"] = deferred_reason
                current["source_stamp"] = source_stamp[:80]
                current["updated_at"] = self._now()
                self._atomic_write(path, current)
                self._prune_receipts_locked()
        except Exception:
            pass

    def capture_progress(self, source_identity: str) -> dict:
        """Return a validated, content-bounded resume cursor for one transcript."""
        try:
            with self._locked():
                current = self._load_receipt_locked(
                    self._receipt_path(source_identity)
                )
                if current is None:
                    return _empty_capture_progress()
                return {
                    field: (
                        dict(current.get(field, default))
                        if field in ("usage_components", "effort")
                        else list(current.get(field, default))
                        if field in ("files_touched", "commands_run")
                        else current.get(field, default)
                    )
                    for field, default in _empty_capture_progress().items()
                }
        except Exception:
            return _empty_capture_progress()

    def _load_diagnostic_locked(self) -> dict:
        try:
            info = self.diagnostics_path.lstat()
            if (
                not stat.S_ISREG(info.st_mode)
                or stat.S_ISLNK(info.st_mode)
                or info.st_size <= 0
                or info.st_size > 16 * 1024
            ):
                return {}
            os.chmod(self.diagnostics_path, 0o600)
            value = json.loads(self.diagnostics_path.read_text(encoding="utf-8"))
            if (
                not isinstance(value, dict)
                or value.get("version") != CAPTURE_DIAGNOSTIC_VERSION
                or not isinstance(value.get("skipped_oversize"), int)
                or value["skipped_oversize"] < 0
                or not isinstance(value.get("parsed_empty", 0), int)
                or value.get("parsed_empty", 0) < 0
                or not isinstance(value.get("updated_at"), (int, float))
            ):
                return {}
            return value
        except Exception:
            return {}

    def record_oversize_skips(self, count: int) -> None:
        """Persist a monotonic content-free count, then mirror it to hook health."""
        if not isinstance(count, int) or count <= 0:
            return
        try:
            with self._locked():
                current = self._load_diagnostic_locked()
                skipped_oversize = current.get("skipped_oversize", 0)
                if not isinstance(skipped_oversize, int) or skipped_oversize < 0:
                    skipped_oversize = 0
                parsed_empty = current.get("parsed_empty", 0)
                if not isinstance(parsed_empty, int) or parsed_empty < 0:
                    parsed_empty = 0
                self._atomic_write(
                    self.diagnostics_path,
                    {
                        "version": CAPTURE_DIAGNOSTIC_VERSION,
                        "skipped_oversize": min(
                            MAX_USAGE_COUNT,
                            skipped_oversize + count,
                        ),
                        "parsed_empty": parsed_empty,
                        "updated_at": int(self._now()),
                    },
                )
        except Exception:
            pass
        _record_hook_oversize_skips(count)

    def record_parsed_empty(self, count: int) -> None:
        """Persist parse-empty visibility and fold it into host hook failures."""
        if not isinstance(count, int) or count <= 0:
            return
        try:
            with self._locked():
                current = self._load_diagnostic_locked()
                skipped_oversize = current.get("skipped_oversize", 0)
                if not isinstance(skipped_oversize, int) or skipped_oversize < 0:
                    skipped_oversize = 0
                parsed_empty = current.get("parsed_empty", 0)
                if not isinstance(parsed_empty, int) or parsed_empty < 0:
                    parsed_empty = 0
                self._atomic_write(
                    self.diagnostics_path,
                    {
                        "version": CAPTURE_DIAGNOSTIC_VERSION,
                        "skipped_oversize": skipped_oversize,
                        "parsed_empty": min(MAX_USAGE_COUNT, parsed_empty + count),
                        "updated_at": int(self._now()),
                    },
                )
        except Exception:
            pass
        _record_hook_parsed_empty(count)

    def mark_parsed_empty(
        self,
        source_identity: str,
        revision: str,
        *,
        source_stamp: str,
        progress: dict,
    ) -> None:
        """Defer an unchanged empty parse without falsely finalizing capture."""
        self.mark_capture(
            source_identity,
            revision,
            finalized=False,
            source_stamp=source_stamp,
            progress=progress,
            deferred_reason="parsed_empty",
        )

    def is_parsed_empty_stamp(
        self,
        source_identity: str,
        source_stamp: str,
    ) -> bool:
        """Return whether this unchanged source already produced no content."""
        if not source_stamp:
            return False
        try:
            with self._locked():
                current = self._load_receipt_locked(
                    self._receipt_path(source_identity)
                )
                return bool(
                    current
                    and current.get("source_stamp") == source_stamp
                    and not current.get("finalized")
                    and current.get("deferred_reason") == "parsed_empty"
                )
        except Exception:
            return False

    def is_finalized(self, source_identity: str, revision: str) -> bool:
        """Return whether this exact transcript revision already has a final handoff."""
        try:
            with self._locked():
                current = self._load_receipt_locked(
                    self._receipt_path(source_identity)
                )
                return bool(
                    current
                    and current.get("revision") == revision
                    and current.get("finalized")
                )
        except Exception:
            return False

    def is_checkpointed(self, source_identity: str, revision: str) -> bool:
        """Return whether this exact revision already has any durable capture."""
        try:
            with self._locked():
                current = self._load_receipt_locked(
                    self._receipt_path(source_identity)
                )
                return bool(
                    current
                    and current.get("revision") == revision
                    and current.get("checkpointed")
                )
        except Exception:
            return False

    def is_finalized_stamp(self, source_identity: str, source_stamp: str) -> bool:
        """Cheap sweep preflight that avoids reparsing unchanged final transcripts."""
        if not source_stamp:
            return False
        try:
            with self._locked():
                current = self._load_receipt_locked(
                    self._receipt_path(source_identity)
                )
                return bool(
                    current
                    and current.get("source_stamp") == source_stamp
                    and current.get("finalized")
                )
        except Exception:
            return False

    def flush(self, send, scan, redact=None) -> dict:
        """Deliver due records; network calls occur outside the filesystem lock."""
        result = {"delivered": [], "failed": 0, "quarantined": 0}
        try:
            with self._locked():
                now = self._now()
                due = [item for item in self._records_locked(scan, redact)
                       if float(item[1]["next_attempt_at"]) <= now][: self.max_flush]
        except Exception:
            return result

        for path, record, _ in due:
            handoff = record["handoff"]
            key = handoff["idempotency_key"]
            try:
                send(handoff)
            except Exception as exc:
                reason, retryable = _safe_failure_reason(exc)
                result["failed"] += 1
                try:
                    with self._locked():
                        if not path.exists():
                            continue
                        current = self._load_record_locked(path, scan, redact)
                        if current is None:
                            result["quarantined"] += 1
                            continue
                        attempts = int(current["attempts"]) + 1
                        current["attempts"] = attempts
                        current["last_failure"] = reason
                        if not retryable or attempts >= self.max_attempts:
                            self._quarantine_valid(path, current, reason)
                            result["quarantined"] += 1
                        else:
                            delay = min(
                                RETRY_CAP_SECONDS,
                                RETRY_BASE_SECONDS * (2 ** (attempts - 1)),
                            )
                            jitter = int(self._digest(key)[:4], 16) % max(1, delay // 4 + 1)
                            current["next_attempt_at"] = self._now() + delay + jitter
                            self._atomic_write(path, current)
                except Exception:
                    pass
            else:
                try:
                    with self._locked():
                        path.unlink(missing_ok=True)
                except Exception:
                    pass
                result["delivered"].append(key)
        return result

    def replay_quarantine(self, send, scan, redact) -> dict:
        """Sanitize and replay valid quarantined handoffs with their stable key."""
        result = {
            "delivered": 0,
            "failed": 0,
            "unreplayable": 0,
            "remaining": 0,
        }
        candidates = []
        try:
            with self._locked():
                for path in sorted(self.quarantine_dir.glob("*.json")):
                    try:
                        info = path.lstat()
                        if (
                            not stat.S_ISREG(info.st_mode)
                            or stat.S_ISLNK(info.st_mode)
                            or info.st_size <= 0
                            or info.st_size > MAX_OUTBOX_RECORD_BYTES
                        ):
                            result["unreplayable"] += 1
                            continue
                        os.chmod(path, 0o600)
                        record = json.loads(path.read_text(encoding="utf-8"))
                        handoff = record.get("handoff") if isinstance(record, dict) else None
                        if (
                            not isinstance(handoff, dict)
                            or not isinstance(handoff.get("idempotency_key"), str)
                        ):
                            result["unreplayable"] += 1
                            continue
                        handoff, labels = redact(handoff)
                        if scan(handoff):
                            self._quarantine_invalid(path, "replay_redaction_failed")
                            result["unreplayable"] += 1
                            continue
                        record["handoff"] = handoff
                        record["replay_redactions"] = len(labels)
                        record["last_failure"] = "awaiting_explicit_replay"
                        self._atomic_write(path, record)
                        candidates.append((path, handoff))
                    except Exception:
                        result["unreplayable"] += 1
        except Exception:
            result["remaining"] = result["unreplayable"]
            return result

        for path, handoff in candidates:
            try:
                send(handoff)
            except Exception as exc:
                reason, _ = _safe_failure_reason(exc)
                result["failed"] += 1
                try:
                    with self._locked():
                        if not path.exists():
                            continue
                        record = json.loads(path.read_text(encoding="utf-8"))
                        record["last_failure"] = reason
                        self._atomic_write(path, record)
                except Exception:
                    pass
            else:
                try:
                    with self._locked():
                        path.unlink(missing_ok=True)
                except Exception:
                    pass
                result["delivered"] += 1

        try:
            with self._locked():
                result["remaining"] = len(list(self.quarantine_dir.glob("*.json")))
        except Exception:
            result["remaining"] = result["failed"] + result["unreplayable"]
        return result

    def redrain_quarantine(self, send, scan, redact) -> dict:
        """Retry transient quarantine after another Hub call proves reachability."""
        result = {"delivered": 0, "failed": 0, "dropped": 0, "remaining": 0}
        candidates = []
        try:
            with self._locked():
                for path in sorted(self.quarantine_dir.glob("*.json")):
                    if len(candidates) >= MAX_QUARANTINE_REDRAIN_PER_CONTACT:
                        break
                    try:
                        info = path.lstat()
                        if (
                            not stat.S_ISREG(info.st_mode)
                            or stat.S_ISLNK(info.st_mode)
                            or info.st_size <= 0
                            or info.st_size > MAX_OUTBOX_RECORD_BYTES
                        ):
                            continue
                        os.chmod(path, 0o600)
                        record = json.loads(path.read_text(encoding="utf-8"))
                        handoff = record.get("handoff") if isinstance(record, dict) else None
                        reason = record.get("last_failure") if isinstance(record, dict) else None
                        quarantine_reason = (
                            record.get("quarantine_reason")
                            if isinstance(record, dict)
                            else None
                        )
                        if (
                            not isinstance(handoff, dict)
                            or not isinstance(handoff.get("idempotency_key"), str)
                            or reason not in {
                                "credentials_unavailable",
                                "hub_unreachable",
                                "authentication_unavailable",
                                "rate_limited",
                                "hub_server_error",
                                "delivery_error",
                            }
                            and quarantine_reason not in {
                                "credentials_unavailable",
                                "hub_unreachable",
                                "authentication_unavailable",
                                "rate_limited",
                                "hub_server_error",
                                "delivery_error",
                            }
                        ):
                            continue
                        handoff, labels = redact(handoff)
                        if scan(handoff):
                            self._record_dropped_locked(
                                path, record, "redrain_redaction_failed"
                            )
                            result["dropped"] += 1
                            continue
                        record["handoff"] = handoff
                        record["redrain_redactions"] = len(labels)
                        self._atomic_write(path, record)
                        candidates.append((path, handoff))
                    except Exception:
                        continue
        except Exception:
            return result

        for path, handoff in candidates:
            try:
                send(handoff)
            except Exception as exc:
                reason, retryable = _safe_failure_reason(exc)
                result["failed"] += 1
                try:
                    with self._locked():
                        if not path.exists():
                            continue
                        record = json.loads(path.read_text(encoding="utf-8"))
                        attempts = max(0, int(record.get("redrain_attempts", 0))) + 1
                        record["redrain_attempts"] = attempts
                        record["last_failure"] = reason
                        if not retryable or attempts >= MAX_QUARANTINE_REDRAIN_ATTEMPTS:
                            self._record_dropped_locked(path, record, reason)
                            result["dropped"] += 1
                        else:
                            self._atomic_write(path, record)
                except Exception:
                    pass
            else:
                try:
                    with self._locked():
                        path.unlink(missing_ok=True)
                except Exception:
                    pass
                result["delivered"] += 1

        try:
            with self._locked():
                result["remaining"] = len(list(self.quarantine_dir.glob("*.json")))
        except Exception:
            result["remaining"] = result["failed"]
        return result

    def status(self, scan, redact=None) -> dict:
        """Return only safe aggregate diagnostics; never payloads or filenames."""
        try:
            with self._locked():
                now = self._now()
                records = self._records_locked(scan, redact)
                quarantine_mtimes = []
                for path in self.quarantine_dir.glob("*.json"):
                    try:
                        info = path.lstat()
                        if stat.S_ISREG(info.st_mode) and not stat.S_ISLNK(info.st_mode):
                            quarantine_mtimes.append(info.st_mtime)
                    except OSError:
                        continue
                oldest = max(
                    (now - float(r[1]["created_at"]) for r in records),
                    default=0,
                )
                newest_quarantine_age = (
                    max(0, int(now - max(quarantine_mtimes)))
                    if quarantine_mtimes
                    else None
                )
                diagnostic = self._load_diagnostic_locked()
                return {
                    "queued": len(records),
                    "due": sum(float(r[1]["next_attempt_at"]) <= now for r in records),
                    "quarantined": len(quarantine_mtimes),
                    "oldest_age_seconds": max(0, int(oldest)),
                    "newest_quarantine_age_seconds": newest_quarantine_age,
                    "parsed_empty": diagnostic.get("parsed_empty", 0),
                }
        except Exception:
            return {"status": "unavailable"}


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
    current["byte_offset"] = offset
    current["file_id"] = file_id
    return current


def _bounded_jsonl_records(handle, revision):
    """Yield bounded records while hashing and consuming every source byte."""
    while True:
        first = handle.readline(MAX_TRANSCRIPT_BYTES + 1)
        if not first:
            return
        revision.update(first)
        oversized = len(first) > MAX_TRANSCRIPT_BYTES
        raw = b"" if oversized else first
        complete = first.endswith(b"\n")
        while not complete:
            chunk = handle.readline(MAX_TRANSCRIPT_BYTES + 1)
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
    if not _is_user_prompt(text):
        return
    bounded = text[:MAX_PROMPT_LEN]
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


def _parse_transcript(path: str, progress: dict | None = None):
    """Incrementally pull bounded working-set fields from a Claude JSONL."""
    prompts: list[str] = []
    files: list[str] = []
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
        progress = _resume_progress(progress, info, p)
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
        with p.open("rb") as fh:
            fh.seek(start_offset)
            for raw in _bounded_jsonl_records(fh, revision):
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
                    if _is_user_prompt(text):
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
                            progress["assistant_tail"] = (
                                block.get("text") or ""
                            )[:MAX_PROMPT_LEN]
                        elif btype == "tool_use":
                            name = block.get("name")
                            _record_tool_call(effort, name)
                            inp = block.get("input") or {}
                            if name == "Bash":
                                cmd = (inp.get("command") or "").strip().splitlines()
                                if cmd:
                                    _remember_unique(
                                        commands, cmd[0][:MAX_CMD_LEN]
                                    )
                                    progress["command_count"] = min(
                                        MAX_USAGE_COUNT,
                                        int(progress.get("command_count", 0)) + 1,
                                    )
                            elif name in EDIT_TOOLS:
                                fp = inp.get("file_path") or inp.get("notebook_path")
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
        files,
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


def _dedupe(items: list[str]) -> list[str]:
    seen: dict[str, None] = {}
    for it in items:
        seen.setdefault(it, None)
        if len(seen) >= MAX_ITEMS:
            break
    return list(seen.keys())


def _redact(items, redact) -> list[str]:
    """Redact matched spans while retaining the useful shape of each entry."""
    return [redact(item)[0] for item in items]


def _find_codex_rollout(session_id: str) -> str | None:
    """Locate a Codex session's rollout JSONL by its session id.

    Codex writes to ``$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<ts>-<uuid>.jsonl``.
    RS gives each session an isolated CODEX_HOME, so honor that env var.
    """
    if not session_id:
        return None
    home = os.environ.get("CODEX_HOME") or os.path.join(os.path.expanduser("~"), ".codex")
    matches = glob.glob(
        os.path.join(home, "sessions", "**", f"rollout-*-{session_id}.jsonl"),
        recursive=True,
    )
    return max(matches, key=os.path.getmtime) if matches else None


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


def _parse_codex_rollout(path: str, progress: dict | None = None):
    """Incrementally pull bounded working-set fields from a Codex rollout."""
    prompts: list[str] = []
    files: list[str] = []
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
        progress = _resume_progress(progress, info, path)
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
        with open(path, "rb") as fh:
            fh.seek(start_offset)
            for raw in _bounded_jsonl_records(fh, revision):
                if raw is None:
                    skipped_oversize += 1
                    continue
                try:
                    entry = json.loads(raw.decode("utf-8", errors="replace"))
                except Exception:
                    continue
                _merge_usage(usage, _usage_components(entry))
                etype = entry.get("type")
                payload = entry.get("payload") or {}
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
                elif etype == "event_msg" and payload.get("type") == "agent_message":
                    progress["source_schema"] = "codex_rollout_legacy_v1"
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
                        _remember_unique(commands, cmd)
                        progress["command_count"] = min(
                            MAX_USAGE_COUNT,
                            int(progress.get("command_count", 0)) + 1,
                        )
                    fp = _codex_file_from_args(name, args)
                    if fp:
                        _remember_unique(files, str(fp)[:MAX_PATH_LEN])
                        progress["file_count"] = min(
                            MAX_USAGE_COUNT,
                            int(progress.get("file_count", 0)) + 1,
                        )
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
                    elif role == "assistant" and text:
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
        files,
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


def _argv(flag: str) -> str | None:
    args = sys.argv[1:]
    for i, a in enumerate(args):
        if a == flag and i + 1 < len(args):
            return args[i + 1]
        if a.startswith(flag + "="):
            return a.split("=", 1)[1]
    return None


def _collect(agent: str, payload: dict, outbox: CaptureOutbox):
    """Dispatch to the right transcript parser for the agent.

    Returns (prompts, files, commands, assistant_tail, n_messages, cwd, trigger,
    usage, effort, revision, source_path, capture_progress)
    or None to skip. Claude uses the hook's transcript_path (JSONL); Codex is
    a rollout JSONL located by session id (RS gives it an isolated CODEX_HOME).
    """
    session_id = payload.get("session_id") or "unknown"
    if agent == "codex":
        rollout = payload.get("_idle_transcript_path") or _find_codex_rollout(session_id)
        if not rollout:
            return None
        source_identity = _source_identity(agent, rollout)
        parsed = _parse_codex_rollout(
            rollout, outbox.capture_progress(source_identity)
        )
        if not parsed:
            return None
        (
            prompts,
            files,
            commands,
            tail,
            n,
            cwd,
            usage,
            effort,
            revision,
            progress,
            skipped_oversize,
        ) = parsed
        outbox.record_oversize_skips(skipped_oversize)
        return (
            prompts,
            files,
            commands,
            tail,
            n,
            cwd,
            "process_exit",
            usage,
            effort,
            revision,
            rollout,
            progress,
        )
    # Claude Code (default).
    event = payload.get("hook_event_name", "")
    if event not in ("Stop", "SessionEnd", "PreCompact"):
        return None
    if event == "SessionEnd" and payload.get("reason") in SKIP_END_REASONS:
        return None
    transcript_path = payload.get("transcript_path")
    if not transcript_path:
        return None
    source_identity = _source_identity(agent, transcript_path)
    parsed = _parse_transcript(
        transcript_path, outbox.capture_progress(source_identity)
    )
    if not parsed:
        return None
    (
        prompts,
        files,
        commands,
        tail,
        n,
        usage,
        effort,
        revision,
        transcript_cwd,
        progress,
        skipped_oversize,
    ) = parsed
    outbox.record_oversize_skips(skipped_oversize)
    trigger = {
        "SessionEnd": "process_exit",
        "PreCompact": "pre_compact",
        "Stop": "stop",
    }[event]
    return (
        prompts,
        files,
        commands,
        tail,
        n,
        payload.get("cwd") or transcript_cwd,
        trigger,
        usage,
        effort,
        revision,
        transcript_path,
        progress,
    )


def _source_identity(agent: str, source_path: str) -> str:
    """Stable local identity; callers persist only its digest."""
    return f"{agent}:{os.path.abspath(os.path.expanduser(source_path))}"


def _source_stamp(source_path: str) -> str:
    """Cheap local change detector; the content digest remains authoritative."""
    try:
        info = os.lstat(source_path)
        if not stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode):
            return ""
        return f"{info.st_size}:{info.st_mtime_ns}"
    except OSError:
        return ""


def _build_handoff(
    agent: str,
    payload: dict,
    *,
    outbox: CaptureOutbox,
    detect_project_scope,
    redact_secret_spans,
    scan_for_secret,
    diagnostic: dict | None = None,
) -> tuple[dict, str, str, bool, str] | None:
    """Build one screened handoff plus its private local receipt coordinates."""
    session_id = payload.get("session_id") or "unknown"
    fleet_canary = (
        os.environ.get("METRIX_MEMORY_FLEET_CANARY") == "1"
        and session_id.startswith("memcanary_")
    )
    collected = _collect(agent, payload, outbox)
    if not collected:
        return None
    (
        prompts,
        files,
        commands,
        assistant_tail,
        n_messages,
        cwd,
        trigger,
        usage,
        effort,
        revision,
        source_path,
        progress,
    ) = collected

    parsed_empty = (
        int(progress.get("message_count", 0)) <= 0
        and int(progress.get("prompt_count", 0)) <= 0
        and int(progress.get("file_count", 0)) <= 0
        and int(progress.get("command_count", 0)) <= 0
        and not progress.get("assistant_tail")
    )
    if diagnostic is not None:
        diagnostic.update(
            parsed_empty=parsed_empty,
            source_identity=_source_identity(agent, source_path),
            revision=revision,
            source_stamp=_source_stamp(source_path),
            progress=progress,
        )

    # Skip trivial sessions — nothing durable to remember. Real work means
    # either tool activity (files/commands) or a genuine multi-turn exchange.
    if (
        int(progress.get("file_count", 0)) <= 0
        and int(progress.get("command_count", 0)) <= 0
        and int(progress.get("prompt_count", 0)) < 2
    ):
        return None

    files = _redact(files, redact_secret_spans)
    commands = _redact(commands, redact_secret_spans)
    first = prompts[0] if prompts else ""
    last = prompts[-1] if len(prompts) > 1 else ""
    first, _ = redact_secret_spans(first)
    last, _ = redact_secret_spans(last)
    assistant_tail, _ = redact_secret_spans(assistant_tail)
    progress["first_prompt"] = first
    progress["last_prompt"] = last or first
    progress["assistant_tail"] = assistant_tail
    progress["files_touched"] = files
    progress["commands_run"] = commands
    # Put the outcome before the (often card-sized) request. This makes the
    # bounded recall item useful even when the original prompt consumes most of
    # the available capture budget; the structured episodic row remains the
    # evidence source for files, commands, effort, and task-ready derivation.
    summary_bits = []
    if assistant_tail:
        summary_bits.append(f"Result: {assistant_tail}")
    if first:
        summary_bits.append(f"Asked: {first}")
    if last and last != first:
        summary_bits.append(f"Then: {last}")
    summary = (
        "\n".join(summary_bits)[:MAX_HANDOFF_SUMMARY_CHARS]
        or f"Session {session_id} activity."
    )
    summary, _ = redact_secret_spans(summary)
    if scan_for_secret(summary):
        summary = f"Session {session_id}: {len(files)} files, {len(commands)} commands."

    project = detect_project_scope(cwd)
    scope_type = "project" if project else "global_user"
    finalized = trigger == "process_exit"
    checkpoint = trigger == "stop"
    if checkpoint:
        # Content-derived revision keeps repeated Stop events for one completed
        # turn on one durable record even when Claude re-fires the hook.
        idempotency_key = f"capture:{agent}:{session_id}:revision:{revision}"
    else:
        # Preserve the established final/PreCompact key. Idle sweep emits the
        # same process_exit key as SessionEnd, so their race creates one row and
        # one consolidation job.
        idempotency_key = (
            f"capture:{agent}:{session_id}:{trigger}:{n_messages}"
        )

    metadata = {
        "source": "memory_capture_hook",
        "agent": agent,
        "trigger": trigger,
        "session_id": session_id,
        "prompt_count": progress["prompt_count"],
        "capture_revision": revision,
        "capture_phase": "final" if finalized else "checkpoint",
        "capture_origin": (
            "idle_sweep" if payload.get("_idle_sweep") else "hook"
        ),
        "memory_fleet_canary": fleet_canary,
    }
    if agent == "codex":
        metadata.update(
            rollout_schema=progress.get("source_schema") or "codex_rollout_unknown",
            rollout_cli_version=progress.get("source_version") or None,
        )

    handoff = dict(
        summary=summary,
        scope_type=scope_type,
        scope_id=project,
        files_touched=files or None,
        commands_run=commands or None,
        trigger=trigger,
        # Stop is an incremental safety checkpoint. Final SessionEnd/idle-sweep
        # and the pre-existing PreCompact path retain consolidation behavior.
        consolidation_requested=not checkpoint and not fleet_canary,
        idempotency_key=idempotency_key,
        usage=usage,
        effort=effort,
        metadata=metadata,
    )
    return (
        handoff,
        _source_identity(agent, source_path),
        revision,
        finalized,
        _source_stamp(source_path),
        progress,
    )


def _persist_handoff(
    outbox: CaptureOutbox,
    handoff: dict,
    source_identity: str,
    revision: str,
    finalized: bool,
    source_stamp: str,
    progress: dict,
    *,
    client,
    flushed: dict,
    scan_structure_for_secret,
    redact_structure_for_handoff,
) -> str:
    """Write ahead once, record the revision, then attempt live delivery."""
    key = handoff["idempotency_key"]
    if finalized and outbox.is_finalized(source_identity, revision):
        return "duplicate"
    if handoff.get("trigger") == "stop" and outbox.is_checkpointed(
        source_identity, revision
    ):
        return "duplicate"
    if key in flushed.get("delivered", []):
        outbox.mark_capture(
            source_identity,
            revision,
            finalized=finalized,
            source_stamp=source_stamp,
            progress=progress,
        )
        return "delivered"
    if outbox.contains(
        handoff,
        scan_structure_for_secret,
        redact_structure_for_handoff,
    ):
        # Heal the narrow crash window between durable enqueue and receipt write.
        outbox.mark_capture(
            source_identity,
            revision,
            finalized=finalized,
            source_stamp=source_stamp,
            progress=progress,
        )
        return "duplicate"
    queued = outbox.enqueue(
        handoff,
        scan_structure_for_secret,
        redact_structure_for_handoff,
    )
    if queued not in ("queued", "duplicate"):
        return queued
    outbox.mark_capture(
        source_identity,
        revision,
        finalized=finalized,
        source_stamp=source_stamp,
        progress=progress,
    )
    if queued != "queued" or client is None:
        return queued
    try:
        client.create_working_set_handoff(**handoff)
        outbox.discard(handoff)
        return "delivered"
    except Exception:
        # The write-ahead record is already due. A later hook or sweep retries it
        # with the same server idempotency key.
        return "queued"


def _redrain_after_contact(
    outbox: CaptureOutbox,
    client,
    scan_structure_for_secret,
    redact_structure_for_handoff,
) -> None:
    """A successful live write is the bounded trigger for quarantine recovery."""
    if client is None:
        return
    try:
        outbox.redrain_quarantine(
            lambda handoff: client.create_working_set_handoff(**handoff),
            scan_structure_for_secret,
            redact_structure_for_handoff,
        )
    except Exception:
        pass


def _repair_project_scope_capture(
    outbox: CaptureOutbox,
    *,
    agent: str,
    transcript_path: str,
    project: str,
    original_item_id: str,
    client,
    detect_project_scope,
    project_scope_candidate,
    redact_secret_spans,
    scan_for_secret,
    scan_structure_for_secret,
    redact_structure_for_handoff,
) -> str:
    """Re-capture one transcript under an explicit safe project scope.

    This is the legal one-shot repair for a historical junk scope: it submits a
    new idempotent handoff through the authenticated API, then supersedes the
    active mis-scoped item through the owner API. The original episodic receipt
    remains untouched for auditability.
    """
    safe_project = project_scope_candidate(project)
    if not safe_project:
        raise ValueError("project must be a non-path scope id")
    if not re.fullmatch(r"mem_[A-Za-z0-9][A-Za-z0-9_-]{0,127}", original_item_id):
        raise ValueError("original item must be a bounded mem_ id")
    path = Path(transcript_path).expanduser().resolve(strict=True)
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode):
        raise ValueError("transcript must be a regular file")
    session_id = _session_id_for_path(agent, path)
    if not session_id:
        raise ValueError("could not derive a bounded session id")
    payload = {
        "agent": agent,
        "session_id": session_id,
        "_idle_sweep": True,
        "cwd": str(path.parent),
    }
    if agent == "codex":
        payload["_idle_transcript_path"] = str(path)
    else:
        payload.update(
            {
                "hook_event_name": "SessionEnd",
                "reason": "project_scope_repair",
                "transcript_path": str(path),
            }
        )
    built = _build_handoff(
        agent,
        payload,
        outbox=outbox,
        detect_project_scope=detect_project_scope,
        redact_secret_spans=redact_secret_spans,
        scan_for_secret=scan_for_secret,
    )
    if not built:
        return "no_capture"
    handoff, source_identity, revision, finalized, source_stamp, progress = built
    repair_revision = f"{revision}:scope-repair-v1:{safe_project}"
    handoff["scope_type"] = "project"
    handoff["scope_id"] = safe_project
    handoff["idempotency_key"] = (
        f"capture-scope-repair:v1:{agent}:{session_id}:{revision}:{safe_project}"
    )
    handoff["metadata"] = {
        **handoff.get("metadata", {}),
        "capture_origin": "project_scope_repair",
        "scope_repair_version": 1,
    }
    repair_source_identity = f"{source_identity}:scope-repair:{safe_project}"
    if outbox.is_finalized(repair_source_identity, repair_revision):
        return "duplicate"
    queued = outbox.enqueue(
        handoff,
        scan_structure_for_secret,
        redact_structure_for_handoff,
    )
    if queued not in {"queued", "duplicate"}:
        return queued
    try:
        response = client.create_working_set_handoff(**handoff)
        new_item_id = (response.get("memory_item") or {}).get("id")
        if not isinstance(new_item_id, str) or not new_item_id.startswith("mem_"):
            raise ValueError("scope repair handoff returned no memory item")
        client.update_item_status(
            original_item_id,
            "superseded",
            superseded_by_id=new_item_id,
        )
        outbox.discard(handoff)
        outbox.mark_capture(
            repair_source_identity,
            repair_revision,
            finalized=True,
            source_stamp=source_stamp,
            progress=progress,
        )
        return "delivered"
    except Exception:
        # The idempotent corrected handoff remains queued. Re-running this exact
        # repair converges on the same new item before retrying the legal
        # supersede transition; no row is ever hand-edited.
        return "queued"


def _bounded_idle_seconds() -> int:
    raw = _argv("--idle-seconds") or os.environ.get(
        "METRIX_MEMORY_CAPTURE_IDLE_SECONDS"
    )
    try:
        value = int(raw) if raw is not None else DEFAULT_IDLE_SECONDS
    except (TypeError, ValueError):
        value = DEFAULT_IDLE_SECONDS
    return min(7 * 24 * 60 * 60, max(60, value))


def _transcript_roots() -> list[tuple[str, Path]]:
    claude = os.environ.get("METRIX_MEMORY_CLAUDE_TRANSCRIPT_ROOT")
    codex = os.environ.get("METRIX_MEMORY_CODEX_TRANSCRIPT_ROOT")
    codex_home = os.environ.get("CODEX_HOME")
    return [
        (
            "claude",
            Path(claude).expanduser()
            if claude
            else Path.home() / ".claude" / "projects",
        ),
        (
            "codex",
            Path(codex).expanduser()
            if codex
            else (
                Path(codex_home).expanduser()
                if codex_home
                else Path.home() / ".codex"
            )
            / "sessions",
        ),
    ]


def _session_id_for_path(agent: str, path: Path) -> str | None:
    if agent == "codex":
        match = CODEX_SESSION_ID_RE.search(path.stem)
        return match.group(1).lower() if match else None
    value = path.stem
    if re.fullmatch(r"[A-Za-z0-9_-]{1,128}", value):
        return value
    return f"transcript-{hashlib.sha256(path.name.encode()).hexdigest()[:24]}"


def _idle_transcripts(now: float, idle_seconds: int):
    """Return newest bounded regular inactive transcripts without following links."""
    candidates = []
    cutoff = now - idle_seconds
    for agent, root in _transcript_roots():
        try:
            root_info = root.lstat()
            if not stat.S_ISDIR(root_info.st_mode) or stat.S_ISLNK(root_info.st_mode):
                continue
        except OSError:
            continue
        try:
            for directory, names, files in os.walk(root, followlinks=False):
                names[:] = [
                    name
                    for name in names
                    if not os.path.islink(os.path.join(directory, name))
                ]
                for name in files:
                    if not name.endswith(".jsonl"):
                        continue
                    if agent == "codex" and not name.startswith("rollout-"):
                        continue
                    path = Path(directory) / name
                    try:
                        info = path.lstat()
                    except OSError:
                        continue
                    if (
                        not stat.S_ISREG(info.st_mode)
                        or stat.S_ISLNK(info.st_mode)
                        or info.st_size <= 0
                        or info.st_mtime > cutoff
                    ):
                        continue
                    session_id = _session_id_for_path(agent, path)
                    if session_id:
                        stamp = f"{info.st_size}:{info.st_mtime_ns}"
                        candidates.append(
                            (info.st_mtime, agent, path, session_id, stamp)
                        )
        except OSError:
            continue
    candidates.sort(key=lambda item: (-item[0], str(item[2])))
    return candidates


def _run_idle_sweep(
    outbox: CaptureOutbox,
    *,
    client,
    flushed: dict,
    detect_project_scope,
    redact_secret_spans,
    scan_for_secret,
    scan_structure_for_secret,
    redact_structure_for_handoff,
) -> dict:
    result = {
        "scanned": 0,
        "captured": 0,
        "already_final": 0,
        "parsed_empty": 0,
        "failed": 0,
    }
    for _, agent, path, session_id, source_stamp in _idle_transcripts(
        outbox._now(), _bounded_idle_seconds()
    ):
        source_identity = _source_identity(agent, str(path))
        if outbox.is_finalized_stamp(source_identity, source_stamp):
            result["already_final"] += 1
            continue
        if outbox.is_parsed_empty_stamp(source_identity, source_stamp):
            result["parsed_empty"] += 1
            continue
        if result["scanned"] >= MAX_SWEEP_SCAN_FILES:
            break
        result["scanned"] += 1
        payload = {
            "agent": agent,
            "session_id": session_id,
            "_idle_sweep": True,
        }
        if agent == "codex":
            payload["_idle_transcript_path"] = str(path)
        else:
            payload.update(
                {
                    "hook_event_name": "SessionEnd",
                    "reason": "idle_sweep",
                    "transcript_path": str(path),
                }
            )
        try:
            diagnostic = {}
            built = _build_handoff(
                agent,
                payload,
                outbox=outbox,
                detect_project_scope=detect_project_scope,
                redact_secret_spans=redact_secret_spans,
                scan_for_secret=scan_for_secret,
                diagnostic=diagnostic,
            )
            if not built:
                if agent == "codex" and diagnostic.get("parsed_empty"):
                    outbox.mark_parsed_empty(
                        diagnostic["source_identity"],
                        diagnostic["revision"],
                        source_stamp=diagnostic["source_stamp"],
                        progress=diagnostic["progress"],
                    )
                    outbox.record_parsed_empty(1)
                    result["parsed_empty"] += 1
                continue
            (
                handoff,
                source_identity,
                revision,
                finalized,
                source_stamp,
                progress,
            ) = built
            if outbox.is_finalized(source_identity, revision):
                result["already_final"] += 1
                continue
            status = _persist_handoff(
                outbox,
                handoff,
                source_identity,
                revision,
                finalized,
                source_stamp,
                progress,
                client=client,
                flushed=flushed,
                scan_structure_for_secret=scan_structure_for_secret,
                redact_structure_for_handoff=redact_structure_for_handoff,
            )
            if status == "delivered":
                _redrain_after_contact(
                    outbox,
                    client,
                    scan_structure_for_secret,
                    redact_structure_for_handoff,
                )
            if status in ("queued", "duplicate", "delivered"):
                result["captured"] += 1
            else:
                result["failed"] += 1
            if result["captured"] >= MAX_SWEEP_CAPTURES:
                break
        except Exception:
            result["failed"] += 1
    return result


def main() -> int:
    if os.environ.get(INTERNAL_EXECUTION_ENV) == "1":
        return 0
    from metrix_memory_client import (
        MemoryClient,
        _project_scope_candidate,
        detect_project_scope,
        redact_secret_spans,
        redact_structure_for_handoff,
        scan_for_secret,
        scan_structure_for_secret,
    )

    outbox = CaptureOutbox()
    repair_path = _argv("--repair-project-scope")
    if repair_path:
        project = _argv("--project")
        original_item_id = _argv("--original-item")
        agent = (_argv("--agent") or "claude").lower()
        if not project or not original_item_id or agent not in {"claude", "codex"}:
            print(
                "usage: memory_capture_hook.py --repair-project-scope PATH "
                "--project PROJECT --original-item mem_... --agent claude|codex",
                file=sys.stderr,
            )
            return 2
        try:
            status = _repair_project_scope_capture(
                outbox,
                agent=agent,
                transcript_path=repair_path,
                project=project,
                original_item_id=original_item_id,
                client=MemoryClient(timeout=10.0, client_label="capture:scope-repair"),
                detect_project_scope=detect_project_scope,
                project_scope_candidate=_project_scope_candidate,
                redact_secret_spans=redact_secret_spans,
                scan_for_secret=scan_for_secret,
                scan_structure_for_secret=scan_structure_for_secret,
                redact_structure_for_handoff=redact_structure_for_handoff,
            )
            print(f"status={status} project={_project_scope_candidate(project)}")
            return 0 if status in {"delivered", "queued", "duplicate"} else 1
        except Exception:
            print(
                "scope repair failed; verify the transcript, item, project, and Hub connection",
                file=sys.stderr,
            )
            return 1
    if "--outbox-status" in sys.argv[1:]:
        status = outbox.status(
            scan_structure_for_secret,
            redact_structure_for_handoff,
        )
        if status.get("status") == "unavailable":
            print("unavailable")
        else:
            newest_quarantine = status["newest_quarantine_age_seconds"]
            print(
                f"queued={status['queued']} due={status['due']} "
                f"quarantined={status['quarantined']} "
                f"parsed_empty={status['parsed_empty']} "
                f"oldest={status['oldest_age_seconds']}s "
                f"newest_quarantine={f'{newest_quarantine}s' if newest_quarantine is not None else 'none'}"
            )
        return 0
    if "--outbox-replay" in sys.argv[1:]:
        try:
            client = MemoryClient(timeout=10.0, client_label="capture:replay")
            replayed = outbox.replay_quarantine(
                lambda handoff: client.create_working_set_handoff(**handoff),
                scan_structure_for_secret,
                redact_structure_for_handoff,
            )
            print(
                f"delivered={replayed['delivered']} failed={replayed['failed']} "
                f"unreplayable={replayed['unreplayable']} "
                f"remaining={replayed['remaining']}"
            )
        except Exception:
            print("unavailable")
        return 0
    if "--sweep-idle" in sys.argv[1:]:
        try:
            client = MemoryClient(timeout=4.0, client_label="capture:idle-sweep")
            flushed = outbox.flush(
                lambda handoff: client.create_working_set_handoff(**handoff),
                scan_structure_for_secret,
                redact_structure_for_handoff,
            )
            if flushed.get("delivered"):
                _redrain_after_contact(
                    outbox,
                    client,
                    scan_structure_for_secret,
                    redact_structure_for_handoff,
                )
        except Exception:
            client = None
            flushed = {"delivered": []}
        try:
            swept = _run_idle_sweep(
                outbox,
                client=client,
                flushed=flushed,
                detect_project_scope=detect_project_scope,
                redact_secret_spans=redact_secret_spans,
                scan_for_secret=scan_for_secret,
                scan_structure_for_secret=scan_structure_for_secret,
                redact_structure_for_handoff=redact_structure_for_handoff,
            )
            print(
                f"scanned={swept['scanned']} captured={swept['captured']} "
                f"already_final={swept['already_final']} "
                f"parsed_empty={swept['parsed_empty']} failed={swept['failed']}"
            )
        except Exception:
            print("unavailable")
        return 0

    try:
        payload = json.load(sys.stdin)
    except Exception:
        return 0
    # Agent from an explicit flag (RS injection), else the wire payload, else Claude.
    agent = (_argv("--agent") or payload.get("agent") or "claude").lower()

    # A later hook invocation is the retry trigger. Keep the batch and timeout
    # small so teardown remains non-blocking even after an extended outage.
    try:
        client = MemoryClient(timeout=4.0, client_label=f"capture:{agent}")
        flushed = outbox.flush(
            lambda handoff: client.create_working_set_handoff(**handoff),
            scan_structure_for_secret,
            redact_structure_for_handoff,
        )
        if flushed.get("delivered"):
            _redrain_after_contact(
                outbox,
                client,
                scan_structure_for_secret,
                redact_structure_for_handoff,
            )
    except Exception:
        client = None
        flushed = {"delivered": []}

    try:
        built = _build_handoff(
            agent,
            payload,
            outbox=outbox,
            detect_project_scope=detect_project_scope,
            redact_secret_spans=redact_secret_spans,
            scan_for_secret=scan_for_secret,
        )
        if not built:
            return 0
        (
            handoff,
            source_identity,
            revision,
            finalized,
            source_stamp,
            progress,
        ) = built
        status = _persist_handoff(
            outbox,
            handoff,
            source_identity,
            revision,
            finalized,
            source_stamp,
            progress,
            client=client,
            flushed=flushed,
            scan_structure_for_secret=scan_structure_for_secret,
            redact_structure_for_handoff=redact_structure_for_handoff,
        )
        if status == "delivered":
            _redrain_after_contact(
                outbox,
                client,
                scan_structure_for_secret,
                redact_structure_for_handoff,
            )
    except Exception:
        return 0  # fail-silent: never disrupt session teardown
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
