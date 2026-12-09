"""End-of-session capture for host sessions (started outside the ADE).

The client parses its own transcript from a durable per-session cursor and
queues the span's working-set summary in a bounded private outbox before
sending it. The service registers the session under the selected binding and
admits the span. Global memory answers `unsupported` until the engine captures
global sessions; those handoffs stay queued and drain once it does.
"""
from __future__ import annotations
from capture.excerpts import checkpoint_summary, conversation_parts
import os
from pathlib import Path
import stat
import time
import uuid
from capture.state import State
from capture.transport import ClientError, internal_execution
from .client import GLOBAL, HostClient, detect_project, state_path

NAMESPACE = uuid.UUID("3f2b9a1e-5c0d-4e7a-9b61-2d8f4c7e1a90")
IDLE_SECONDS = 15 * 60
SWEEP_LIMIT = 8
UNSUPPORTED_RETRY = 6 * 3600
AGENTS = {"claude", "codex", "muse", "agy"}
AGY_TRANSCRIPTS = {"transcript_full.jsonl", "transcript.jsonl"}


def source_id(agent, session):
    return str(uuid.uuid5(NAMESPACE, f"{agent}:{session}"))


def _root(scope):
    return state_path() / ("capture-global" if scope == GLOBAL else "capture")


class HostState(State):
    """The capture outbox, drained to the host handoff route."""

    unsupported = ()

    def drain(self, client=None, redrain=False):
        self.prune()
        self.unsupported = set()
        rows = self.db.execute("SELECT id,source,payload,attempts,redrains FROM outbox WHERE due<=? AND (quarantine=0 OR (? AND redrains<3)) ORDER BY created LIMIT 3", (time.time(), redrain)).fetchall()
        done = 0
        import json
        for key, source, raw, attempts, redrains in rows:
            h = json.loads(raw)
            try:
                body = {k: h[k] for k in ("agent", "session_id", "phase", "summary", "files_touched", "commands_run", "usage", "effort")}
                body["key"] = key
                receipt = HostClient(h["scope"], client).request("/host/handoff", body)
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


def transcript(payload, agent):
    """The agent's own transcript: a regular file this user owns under home."""
    path = payload.get("transcript_path")
    if not path and agent == "codex":
        session = str(uuid.UUID(str(payload.get("session_id", ""))))
        home = Path(os.environ.get("CODEX_HOME", str(Path.home()/".codex")))
        matches = list((home/"sessions").glob(f"*/*/*/*{session}.jsonl"))[:2]
        if len(matches) != 1:
            raise ClientError("source_unavailable")
        path = str(matches[0])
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
    return p, info


def _phase(payload):
    event = payload.get("hook_event_name", "")
    return "final" if event in {"SessionEnd", "ProcessExit"} else "compact" if event == "PreCompact" else "checkpoint"


def capture(payload, agent, phase=None, config=None, scope=None, send=True):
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
            status = _span(state, source, scope, agent, session, cwd, path, info, phase)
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


def _span(state, source, scope, agent, session, cwd, path, info, phase):
    from capture.agy import _parse_agy_transcript
    from capture.claude import _parse_transcript
    from capture.codex import _parse_codex_rollout
    from capture.common import _resume_progress
    old = state.get(source)
    file_id = f"{info.st_dev}:{info.st_ino}"
    progress = old.get("progress") if old.get("file_id") == file_id else None
    start = (progress or {}).get("byte_offset", 0)
    if start == info.st_size and phase == "checkpoint":
        return "unchanged"
    parser = {"codex": _parse_codex_rollout, "agy": _parse_agy_transcript}.get(agent, _parse_transcript)
    parsed = parser(str(path), progress)
    if not parsed:
        return "malformed"
    if agent == "codex":
        prompts, files, commands, tail, _, _, usage, effort, _, after, _ = parsed
    else:
        prompts, files, commands, tail, _, usage, effort, _, _, after, _ = parsed
    rewound = progress is not None and _resume_progress(progress, info, str(path))["byte_offset"] != start
    metrics_complete = old.get("metrics_complete", True) and parsed[-1] == 0 and not rewound
    if old.get("file_id") and old["file_id"] != file_id:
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
    text = parts[0] if parts else checkpoint_summary(prompts, tail)
    if not text and not files and not commands and not usage and not (effort or {}).get("total_calls"):
        state.save(source, record)
        return "empty"
    handoff = {"scope": scope, "agent": agent, "session_id": session, "phase": phase,
               "summary": text or "Session tool activity.", "files_touched": files, "commands_run": commands,
               "usage": usage or {}, "effort": effort or {}, "generation": file_id, "start": start, "end": end}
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
    state.save(source, record)  # The cursor moves only once the span is queued.
    return "captured"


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
        path, info = transcript(payload, agent)
    except (ClientError, OSError, ValueError):
        return
    cwd = payload.get("cwd") or os.getcwd()
    project = detect_project(cwd)
    scope = "project:" + project if project else GLOBAL
    source = source_id(agent, session)
    state = HostState(_root(scope))
    try:
        with state.locked():
            old = state.get(source)
            if not old:
                state.save(source, {"progress": None, "file_id": f"{info.st_dev}:{info.st_ino}", "scope": scope,
                                    "agent": agent, "session_id": session, "cwd": str(cwd), "path": str(path),
                                    "final": False, "updated": time.time()})
    finally:
        state.close()


def recent_prompts(payload, agent):
    """The session's first and latest prompts, for a re-brief after compaction."""
    session = payload.get("session_id")
    if not isinstance(session, str):
        return []
    project = detect_project(payload.get("cwd") or os.getcwd())
    state = HostState(_root("project:" + project if project else GLOBAL))
    try:
        with state.locked():
            progress = state.get(source_id(agent, session)).get("progress") or {}
    finally:
        state.close()
    return [v for v in (progress.get("first_prompt"), progress.get("last_prompt")) if isinstance(v, str) and v]


def sweep(config=None, skip=None, now=None):
    """Close sessions that went idle without SessionEnd (crash, closed terminal)."""
    now = now or time.time()
    closed = 0
    for scope_root in (state_path()/"capture", state_path()/"capture-global"):
        if not scope_root.is_dir():
            continue
        state = HostState(scope_root)
        try:
            with state.locked():
                import json
                rows = [(s, json.loads(v)) for s, v in state.db.execute("SELECT source,state FROM boundaries").fetchall()]
            due = []
            for source, record in rows:
                if record.get("final") or source == skip or now - record.get("updated", now) < IDLE_SECONDS:
                    continue
                try:
                    if now - Path(record["path"]).stat().st_mtime < IDLE_SECONDS:
                        continue
                except (OSError, KeyError, TypeError):
                    continue
                due.append(record)
        finally:
            state.close()
        for record in due[:SWEEP_LIMIT - closed]:
            payload = {"session_id": record["session_id"], "cwd": record["cwd"], "transcript_path": record["path"],
                       "hook_event_name": "SessionEnd"}
            # Queued only: the next hook sends, so a briefing never waits on it.
            if capture(payload, record["agent"], "final", config, record.get("scope"), send=False) in {"captured", "empty", "unsupported"}:
                closed += 1
    return closed
