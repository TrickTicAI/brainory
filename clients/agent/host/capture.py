"""End-of-session capture for host sessions (started outside the ADE).

The client parses its own transcript from a durable per-session cursor and
queues the span's working-set summary in a bounded private outbox before
sending it. The service registers the session under the selected binding and
admits the span. Global memory answers `unsupported` until the engine captures
global sessions; those handoffs stay queued and drain once it does.
"""
from __future__ import annotations
from capture.common import upgrade_prompt_history
from capture.excerpts import checkpoint_summary, conversation_parts
from contextlib import contextmanager
import json
import os
from pathlib import Path
import sqlite3
import stat
import time
import uuid
from capture.state import Busy, State, out_of_time
from capture.transport import ClientError, internal_execution
from .client import GLOBAL, HostClient, detect_project, private_dir, remove_old, state_path

NAMESPACE = uuid.UUID("3f2b9a1e-5c0d-4e7a-9b61-2d8f4c7e1a90")
IDLE_SECONDS = 15 * 60
SWEEP_LIMIT = 8
SWEEP_ATTEMPTS = 3
UNSUPPORTED_RETRY = 6 * 3600
# Sessions kept in the table, by last use. Only finished ones leave at the first
# limit. The second bounds the work under the lock; no normal home gets there.
ROWS, UNFINISHED_ROWS = 1024, 4096
NOTE_SECONDS = 7 * 86400  # A note is written in one go; a .tmp this old was cut off.
NOTES = "notes"  # Sessions noted but not yet in the table, one private file each.
AGENTS = {"claude", "codex", "muse", "agy"}
AGY_TRANSCRIPTS = {"transcript_full.jsonl", "transcript.jsonl"}


def source_id(agent, session):
    return str(uuid.uuid5(NAMESPACE, f"{agent}:{session}"))


def _root(scope):
    return state_path() / ("capture-global" if scope == GLOBAL else "capture")


class HostState(State):
    """The capture outbox, drained to the host handoff route."""

    unsupported = ()

    @contextmanager
    def locked(self, wait=None):
        """Under the lock every waiting note is in the table."""
        with super().locked(wait):
            self._take_notes()
            yield

    def _take_notes(self):
        remove_old((self.root / NOTES).glob("*.tmp"), NOTE_SECONDS)  # Never finished.
        notes = list((self.root / NOTES).glob("*.json"))
        records = []
        for path in notes:
            try:
                record = json.loads(path.read_text())
                records.append((record["updated"], path.stem, record))
            except (ValueError, KeyError, TypeError):
                continue  # Not a note this client wrote. It goes with the others.
        for updated, source, record in sorted(records, key=lambda note: note[0]):
            old = self.get(source)
            if not old:
                self.put(source, record)
            elif not old.get("final"):  # The session came back: used just now.
                self.put(source, dict(old, updated=max(updated, old.get("updated", 0))))
        if notes:
            self.make_room(0)
        self.db.commit()
        for path in notes:  # Only now that the table has them.
            path.unlink(missing_ok=True)

    def save(self, source, state):
        if not self.db.execute("SELECT 1 FROM boundaries WHERE source=?", (source,)).fetchone():
            self.make_room(1)  # Only a new session needs room.
        self.put(source, state)

    def put(self, source, state):
        # A replaced row gets the highest rowid, so their order is that of last use.
        self.db.execute("INSERT OR REPLACE INTO boundaries VALUES(?,?)", (source, json.dumps(state)))

    def make_room(self, more):
        """For `more` new rows. Closed sessions leave first. An unfinished one is what a later sweep
        closes, so it stays far longer (EX-301). SQLite looks for the flag in
        the rows past the first limit only; no record is parsed."""
        past = "DELETE FROM boundaries WHERE rowid<=(SELECT rowid FROM boundaries ORDER BY rowid DESC LIMIT 1 OFFSET ?)"
        self.db.execute(past + " AND instr(state,?)", (ROWS - more, '"final": true'))
        self.db.execute(past, (UNFINISHED_ROWS - more,))

    def drain(self, client=None, redrain=False):
        self.prune()
        self.unsupported = set()
        rows = self.db.execute("SELECT id,source,payload,attempts,redrains FROM outbox WHERE due<=? AND (quarantine=0 OR (? AND redrains<3)) ORDER BY created LIMIT 3", (time.time(), redrain)).fetchall()
        done = 0
        for key, source, raw, attempts, redrains in rows:
            if out_of_time():
                break  # The rest stays queued for the next hook.
            h = json.loads(raw)
            try:
                body = {k: h[k] for k in ("agent", "session_id", "phase", "summary", "files_touched", "commands_run", "usage", "effort")}
                body["key"] = key
                host = HostClient(h["scope"], client)
                if "binding" in h and host.binding().get("binding_id") != h["binding"]:
                    raise ClientError("scope_changed")
                receipt = host.request("/host/handoff", body)
                if not receipt.get("id"):
                    raise ClientError("invalid_response", True)
                self.db.execute("DELETE FROM outbox WHERE id=?", (key,))
                done += 1
            except ClientError as e:
                if e.reason == "unsupported":
                    # Not an attempt: the engine cannot capture this scope yet.
                    self.unsupported.add(source)
                    self.db.execute("UPDATE outbox SET due=? WHERE id=?", (time.time() + UNSUPPORTED_RETRY, key))
                elif not e.retryable:
                    self.scrub(source)
                else:
                    attempts += 1
                    self.db.execute("UPDATE outbox SET attempts=?,quarantine=?,redrains=?,due=? WHERE id=?",
                                    (attempts, int(attempts >= 8), redrains + int(redrain), time.time() + min(21600, 30 * 2 ** min(attempts, 10)), key))
                    break  # The service is unreachable; a hook never waits on more.
        return done


def transcript(payload, agent, *, noting=False):
    """The agent's own transcript: a regular file this user owns under home."""
    path = payload.get("transcript_path")
    if agent == "codex":
        from capture.collector import codex_path
        path = codex_path(payload)
    if not isinstance(path, str) or not path.endswith(".jsonl"):
        raise ClientError("source_unavailable")
    raw = Path(path)
    if agent == "agy" and (raw.name not in AGY_TRANSCRIPTS or str(payload.get("session_id")) not in raw.parts):
        # AGY names its own transcript under brain/<conversation>/; nothing else.
        raise ClientError("source_denied")
    if raw.is_symlink():
        raise ClientError("source_denied")
    p = raw.resolve(strict=True)
    info = p.stat()
    if not p.is_relative_to(Path.home().resolve()) or not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid():
        raise ClientError("source_denied")
    if agent == "codex":
        from capture.collector import codex_identity
        # SessionStart can precede the header. Only record the path then,
        # and require a matching header again before reading any turns.
        if noting and info.st_size == 0 and p.name.endswith(f"-{payload.get('session_id')}.jsonl"):
            return p, info
        if not codex_identity(p, info, payload.get("session_id")):
            raise ClientError("source_denied")
    return p, info


def _phase(payload):
    event = payload.get("hook_event_name", "")
    return "final" if event in {"SessionEnd", "ProcessExit"} else "compact" if event == "PreCompact" else "checkpoint"


def capture(payload, agent, phase=None, config=None, scope=None, send=True, sweep_record=None, binding=None):
    """Queue and send this session's new span; returns a short status.

    `unsupported` means the span is queued but the service cannot capture this
    scope yet (global memory before engine support); it drains later."""
    if internal_execution():
        return "internal"
    if agent not in AGENTS or not isinstance(payload, dict):
        return "unsupported"
    session = payload.get("session_id")
    if not isinstance(session, str) or not 0 < len(session) <= 200:
        return "unsupported"
    phase = phase or _phase(payload)
    cwd = payload.get("cwd") or os.getcwd()
    try:
        path, info = transcript(payload, agent)
    except (ClientError, OSError, ValueError):
        return "source_unavailable"
    if scope is None:
        project = detect_project(cwd)
        scope = "project:" + project if project else GLOBAL
    source = source_id(agent, session)
    state = HostState(_root(scope))
    try:
        with state.locked():
            if sweep_record is not None and state.get(source) != sweep_record:
                return "changed"
            status = _span(state, source, scope, agent, session, cwd, path, info, phase, binding)
            state.db.commit()
            if send:
                state.drain(config)
            queued = state.db.execute("SELECT count(*) FROM outbox WHERE source=?", (source,)).fetchone()[0]
            if source in state.unsupported or status == "captured" and queued and scope == GLOBAL and _held(state, source):
                return "unsupported"
            return status
    finally:
        state.close()


def _held(state, source):
    return bool(state.db.execute("SELECT 1 FROM outbox WHERE source=? AND due>?", (source, time.time() + 3600)).fetchone())


def _span(state, source, scope, agent, session, cwd, path, info, phase, binding=None):
    from capture.agy import _parse_agy_transcript
    from capture.claude import _parse_transcript
    from capture.codex import _parse_codex_rollout
    from capture.common import _resume_progress
    old = state.get(source)
    file_id = f"{info.st_dev}:{info.st_ino}"
    moved = _moved(old, info, path) if old.get("file_id") != file_id else None
    progress = old.get("progress") if old.get("file_id") == file_id else moved
    start = (progress or {}).get("byte_offset", 0)
    if old and old.get("scope") != scope:
        return "scope_changed"
    if agent == "codex" and old.get("file_id") != file_id and old.get("progress") and not moved:
        # A shorter or divergent copy must not replay previously extracted turns.
        return "source_changed"
    rewound = progress is not None and _resume_progress(progress, info, str(path))["byte_offset"] != start
    if agent == "codex" and rewound:
        # A checkpoint has sent no turns to the Writer. An in-place rewrite
        # before extraction can start afresh, with incomplete metrics.
        if old.get("extracted") or old.get("final"):
            return "source_changed"
        progress, start = None, 0
    if start == info.st_size and (phase == "checkpoint" or old.get("final")):
        return "unchanged"
    parser = {"codex": _parse_codex_rollout, "agy": _parse_agy_transcript}.get(agent, _parse_transcript)
    if agent == "codex":
        # The parser must open the exact file we checked, without rewinding
        # over turns already handed to the Writer.
        parsed = parser(str(path), progress or {"file_id": file_id}, end_offset=info.st_size)
    else:
        parsed = parser(str(path), progress)
    if not parsed:
        return "malformed"
    if agent == "codex":
        prompts, files, commands, tail, _, _, usage, effort, _, after, _ = parsed
    else:
        prompts, files, commands, tail, _, usage, effort, _, _, after, _ = parsed
    metrics_complete = old.get("metrics_complete", True) and parsed[-1] == 0 and not rewound
    if old.get("file_id") and old["file_id"] != file_id and moved is None:
        metrics_complete = False
    if not isinstance(after.get("byte_offset"), int) or after["byte_offset"] < start:
        metrics_complete = False
        start = 0  # The parser restarted a rewritten transcript from the top.
    end = after["byte_offset"]
    if phase == "final":
        # The closing handoff describes the whole session, even after checkpoints.
        files = list(after.get("files_touched") or files)[:40]
        commands = list(after.get("commands_run") or commands)[:40]
    record = {"progress": after, "file_id": file_id, "scope": scope, "agent": agent, "session_id": session,
              "cwd": str(cwd), "path": str(path), "final": phase == "final", "updated": time.time(), "metrics_complete": metrics_complete}
    # EX-202: an extracted handoff carries the conversation itself, split
    # into Writer-sized parts; a checkpoint, which no Writer reads, does not.
    parts = conversation_parts(after, tail) if phase != "checkpoint" else []
    if agent == "codex" and old.get("final") and not parts and not after.get("conversation") and not after.get("answer"):
        # A teardown may append bookkeeping after SessionEnd. Do not emit the
        # previous prompt and answer again as a new final.
        state.save(source, dict(record, final=True))
        return "unchanged"
    text = parts[0] if parts else checkpoint_summary(prompts, tail)
    if not text and not files and not commands and not usage and not (effort or {}).get("total_calls"):
        state.save(source, record)
        return "empty"
    handoff = {"scope": scope, "agent": agent, "session_id": session, "phase": phase,
               "summary": text or "Session tool activity.", "files_touched": files, "commands_run": commands,
               "usage": usage or {}, "effort": effort or {}, "generation": file_id, "start": start, "end": end}
    if binding:
        handoff["binding"] = binding
    handoff["effort"]["measurement"] = "cumulative"
    handoff["effort"]["complete"] = metrics_complete
    try:
        from automatic_context import task_fields
        # EX-95: a hashed task identity only; the raw task stays local.
        handoff["effort"] = {**handoff["effort"], **task_fields({"cwd": cwd}, cwd)}
    except (ImportError, OSError, ValueError, TypeError):
        pass
    try:
        state.enqueue(source, handoff)
    except ClientError as exc:
        return exc.reason
    _more_parts(state, source, handoff, parts[1:], after, file_id)
    if phase == "final":
        _written(state, source, handoff, after, cwd, file_id)
    record["extracted"] = old.get("extracted", False) or phase != "checkpoint"
    state.save(source, record)  # The cursor moves only once the span is queued.
    return "captured"


def _moved(old, info, path):
    """EX-270: the cursor of a transcript the ADE copied elsewhere, kept when
    the copy holds the same bytes before the cursor; otherwise None."""
    from capture.common import _resume_progress
    progress = old.get("progress")
    if not isinstance(progress, dict) or not old.get("path") or old["path"] == str(path):
        return None
    moved = dict(progress, file_id=f"{info.st_dev}:{info.st_ino}")
    resumed = _resume_progress(moved, info, str(path))
    return moved if resumed.get("byte_offset") == progress.get("byte_offset") else None


def _locate(record):
    """The record's transcript now: its recorded path, or for Codex the
    durable copy the ADE moved it to (EX-270). None when it is gone."""
    path = record.get("path")
    try:
        Path(path).stat()
        return path
    except (OSError, TypeError):
        pass
    if record.get("agent") != "codex":
        return None
    from capture.collector import durable_codex_rollout
    try:
        moved = durable_codex_rollout(record.get("session_id"), path)
    except (ValueError, TypeError, OSError):
        return None
    return str(moved) if moved else None


def _more_parts(state, source, handoff, parts, progress, file_id):
    """The rest of a conversation larger than one Writer call, each part in
    its own handoff of the same session. Every part names the session's files,
    so a never-capture path refuses all of them."""
    for summary in parts:
        n = int(progress.get("conversation_parts") or 0)
        progress["conversation_parts"] = n + 1
        extra = dict(handoff, phase="compact", summary=summary, usage={}, effort={},
                     generation=f"{file_id}:conversation:{n}")
        try:
            state.enqueue(source, extra)
        except ClientError:
            continue


def _written(state, source, handoff, progress, cwd, file_id):
    """EX-197: with the owner's switch on, the Markdown this session's branch
    adds goes to the same Writer and Judge in its own handoffs. A refused
    packet never holds back the session's own handoff."""
    from capture.excerpts import written_packets
    try:
        packets = written_packets(progress, cwd)
    except (OSError, ValueError):
        return
    for n, (summary, paths) in enumerate(packets):
        written = dict(handoff, phase="compact", summary=summary, files_touched=paths[:40], commands_run=[],
                       usage={}, effort={}, generation=f"{file_id}:written:{len(progress.get('written_sent', []))}:{n}")
        try:
            state.enqueue(source, written)
        except ClientError:
            continue


def note_session(payload, agent):
    """Remember a live session so a later sweep can close it if it never ends."""
    session = payload.get("session_id")
    if not isinstance(session, str) or not 0 < len(session) <= 200:
        return
    try:
        path, info = transcript(payload, agent, noting=True)
    except (ClientError, OSError, ValueError):
        return
    cwd = payload.get("cwd") or os.getcwd()
    project = detect_project(cwd)
    scope = "project:" + project if project else GLOBAL
    source = source_id(agent, session)
    # A file of its own, so neither the lock nor a busy database can cost this
    # session its note (EX-299). Whoever takes the lock next, which is usually
    # this hook's own sweep, moves it into the table.
    private_dir(_root(scope).name)
    notes = private_dir(f"{_root(scope).name}/{NOTES}")
    temp = notes / f"{source}.{uuid.uuid4().hex}.tmp"
    with os.fdopen(os.open(temp, os.O_CREAT | os.O_EXCL | os.O_WRONLY | os.O_NOFOLLOW, 0o600), "w") as out:
        json.dump({"progress": None, "file_id": f"{info.st_dev}:{info.st_ino}", "scope": scope,
                   "agent": agent, "session_id": session, "cwd": str(cwd), "path": str(path),
                   "final": False, "updated": time.time()}, out)
        out.flush()
        os.fsync(out.fileno())
    os.replace(temp, notes / f"{source}.json")


def recent_prompts(payload, agent):
    """The session's first and latest prompts, for a re-brief after compaction."""
    session = payload.get("session_id")
    if not isinstance(session, str):
        return []
    project = detect_project(payload.get("cwd") or os.getcwd())
    state, progress = None, {}
    try:
        # Read before the briefing is printed: never wait for a sender's lock.
        state = HostState(_root("project:" + project if project else GLOBAL))
        progress = state.get(source_id(agent, session)).get("progress") or {}
    except sqlite3.OperationalError:
        pass
    finally:
        if state:
            state.close()
    upgrade_prompt_history(progress)
    prompts = (progress.get("first_prompt"), progress.get("last_prompt"))
    return list(dict.fromkeys(v for v in prompts if isinstance(v, str) and v))


def sweep(config=None, skip=None, now=None):
    """Close sessions that went idle without SessionEnd (crash, closed terminal)."""
    now = now or time.time()
    due = []
    for scope_root in (state_path()/"capture", state_path()/"capture-global"):
        if not scope_root.is_dir():
            continue
        state = HostState(scope_root)
        try:
            with state.locked():
                rows = [(s, json.loads(v)) for s, v in state.db.execute("SELECT source,state FROM boundaries")]
        finally:
            state.close()
        for source, record in rows:
            if record.get("final") or source == skip or now - record.get("updated", now) < IDLE_SECONDS:
                continue
            if record.get("sweep_failures", 0) < SWEEP_ATTEMPTS:
                due.append((scope_root, source, record))

    # Both queues share one budget, including unsuccessful attempts.
    closed = attempts = 0
    for root, source, record in sorted(due, key=lambda row: row[2]["updated"]):
        if attempts >= SWEEP_LIMIT:
            break
        path = _locate(record)
        try:
            if path is None or now - Path(path).stat().st_mtime < IDLE_SECONDS:
                continue
        except OSError:
            continue
        attempts += 1
        payload = {"session_id": record["session_id"], "cwd": record["cwd"], "transcript_path": path,
                   "hook_event_name": "SessionEnd"}
        try:
            status = capture(payload, record["agent"], "final", config, record["scope"],
                             send=False, sweep_record=record)
        except Busy:
            break  # Not this session's failure. The next sweep finds it again.
        except (ClientError, OSError, ValueError):
            status = "failed"
        if status in {"captured", "empty"}:
            closed += 1
            continue
        # Never penalize a session that resumed or closed since our snapshot.
        state = HostState(root)
        try:
            with state.locked():
                if state.get(source) == record:
                    state.save(source, dict(record, sweep_failures=record.get("sweep_failures", 0) + 1))
        finally:
            state.close()
    return closed
