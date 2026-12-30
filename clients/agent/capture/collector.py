"""Online admission precedes transcript reads; uncertain spans never backfill."""
from __future__ import annotations
from .excerpts import CONVERSATION_BYTES, checkpoint_summary, conversation_parts, pending_bytes, written_packets
import hashlib
import hmac
import json
import os
from pathlib import Path
import stat
import subprocess
import uuid
from .common import _empty_capture_progress
from .claude import _parse_transcript
from .codex import _parse_codex_rollout
from .transport import Client, ClientError, internal_execution
from .state import State


def workspace(config, cwd, verify_revision=True):
    cwd=Path(cwd).resolve(strict=True)
    def git(*args):
        r=subprocess.run(["git","-C",str(cwd),*args],capture_output=True,text=True,timeout=2)
        if r.returncode:
            raise ClientError("unverified_workspace")
        return r.stdout.strip()
    root=Path(git("rev-parse","--show-toplevel")).resolve(strict=True)
    entry=config.get("workspaces",{}).get(str(root))
    st=root.stat()
    if not isinstance(entry,dict) or entry.get("file_id")!=f"{st.st_dev}:{st.st_ino}":
        raise ClientError("unverified_workspace")
    # Receipt evidence can describe the edit that changed the checkout. It still
    # binds the registered root/incarnation; only new composition/injection needs
    # the pre-edit commit/dirty check. No capture caller disables this check.
    if not verify_revision:
        return entry
    # Exact observation belongs to this incarnation, never a branch-name alias.
    try:
        commit=git("rev-parse","--verify","HEAD")
    except ClientError:
        commit=None  # A registered unborn checkout has explicit unknown revision.
    if commit!=entry.get("commit_oid") or bool(git("status","--porcelain"))!=entry.get("dirty"):
        raise ClientError("stale_observation")
    return entry


RECLAIM = ("recovered", "remote-session-reclaim")


def codex_identity(path, info, session):
    """Only a top-level rollout for this exact thread may feed its cursor."""
    try:
        with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as f:
            if not os.path.samestat(info, os.fstat(f.fileno())):
                return False
            header = json.loads(f.readline(1024 * 1024))
        meta = header.get("payload") if isinstance(header, dict) else None
        if not isinstance(meta, dict) or header.get("type") != "session_meta" or meta.get("id") != session:
            return False
        source = meta.get("source")
        return source != "subagent" and not (isinstance(source, dict) and "subagent" in source)
    except (OSError, ValueError, RecursionError):
        return False


def durable_codex_rollout(session, recorded=None, home=None, roots=None):
    """EX-270: the durable copy of a Codex rollout the ADE moved.

    The ADE runs Codex with a per-session CODEX_HOME and, at teardown, copies
    its rollouts into the owner's own sessions directory, either at the same
    relative path, under recovered/remote-session-reclaim/, or under
    recovered/remote-session-reclaim/<ADE session>/, and deletes the runtime
    home. A capture that looked only at the recorded path lost the session
    (120 of 366 ended top-level Codex sessions on one host in a week).
    Returns the largest matching regular file this user owns, or None."""
    session = str(uuid.UUID(str(session)))
    root = Path(home or Path.home() / ".codex") / "sessions"
    if home is None and not root.resolve().is_relative_to(Path.home().resolve()):
        return None
    suffix = f"{session}.jsonl"
    candidates = []
    if recorded:
        parts = Path(recorded).parts
        if "sessions" in parts[:-1]:
            at = len(parts) - 1 - parts[::-1].index("sessions")
            relative = parts[at + 1:]
            if relative and ".." not in relative and relative[-1].endswith(suffix):
                candidates += [root.joinpath(*relative), root.joinpath(*RECLAIM, *relative)]
                if at > 1 and parts[at - 1] != "..":
                    candidates.append(root.joinpath(*RECLAIM, parts[at - 1], *relative))
    else:
        for pattern in ("*/*/*/", "/".join(RECLAIM) + "/*/*/*/", "/".join(RECLAIM) + "/*/*/*/*/"):
            candidates += root.glob(pattern + "*" + suffix)
    best = None
    for candidate in candidates:
        try:
            resolved = candidate.resolve(strict=True)
            if resolved != root.resolve().joinpath(candidate.relative_to(root)):
                continue  # Neither the leaf nor any directory below sessions may be a link.
            if roots is not None and not any(resolved.is_relative_to(Path(r).resolve()) for r in roots):
                continue
            info = candidate.stat()
        except (OSError, RuntimeError):
            continue
        if (stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid()
                and (best is None or info.st_size > best[1]) and codex_identity(candidate, info, session)):
            best = (candidate, info.st_size)
    return best[0] if best else None


def codex_path(payload, roots=None):
    path = payload.get("transcript_path")
    if path and not isinstance(path, str):
        raise ClientError("source_unavailable")
    if path and Path(path).exists():
        return path
    session = str(uuid.UUID(str(payload.get("session_id", ""))))
    home = Path(os.environ.get("CODEX_HOME", str(Path.home()/".codex")))
    if not path and home != Path.home()/".codex":
        matches = list((home/"sessions").glob(f"*/*/*/*{session}.jsonl"))
        if len(matches) == 1:
            return str(matches[0])
        if matches:
            raise ClientError("source_unavailable")
    moved = durable_codex_rollout(session, path, roots=roots)
    if moved is None:
        raise ClientError("source_unavailable")
    return str(moved)


def transcript(payload, agent, config):
    path = codex_path(payload, config.get("transcript_roots", [])) if agent == "codex" else payload.get("transcript_path")
    if not isinstance(path,str):
        raise ClientError("source_unavailable")
    raw=Path(path)
    p=raw.resolve(strict=True)
    if raw.is_symlink() or not any(p.is_relative_to(Path(r).resolve()) for r in config.get("transcript_roots",[])):
        raise ClientError("source_denied")
    st=p.stat()
    if not stat.S_ISREG(st.st_mode) or st.st_uid!=os.getuid():
        raise ClientError("source_denied")
    session = payload.get("session_id", "")
    if agent == "codex" and (p.name.startswith("rollout-") or len(session) == 36) and not codex_identity(p, st, session):
        raise ClientError("source_denied")
    return p,st


def _task_fields(payload):
    """EX-95: hashed task identity for effort; never blocks capture."""
    try:
        from automatic_context import task_fields
        return task_fields(payload,payload.get("cwd",os.getcwd()))
    except (ImportError,OSError,ValueError,TypeError):
        return {}


def guard(path,offset,key):
    with open(path,"rb") as f:
        f.seek(max(0,offset-4096))
        return hmac.new(key.encode(),f.read(min(offset,4096)),hashlib.sha256).hexdigest()


def process(payload,agent,client=None,state=None):
    if internal_execution():
        return "internal"
    if agent not in {"claude","codex","muse"} or not isinstance(payload,dict):
        return "unsupported"
    client=client or Client(cwd=payload.get("cwd",os.getcwd()))
    owned=state is None
    state=state or State(client.state_root() if hasattr(client, "state_root") else None)
    try:
        entry=workspace(client.config,payload.get("cwd",os.getcwd()))
        if entry.get("agent")!=agent or entry.get("session_id")!=payload.get("session_id"):
            raise ClientError("source_denied")
        source=entry["source_id"]
        uuid.UUID(source)
        path,info=transcript(payload,agent,client.config)
        file_id=f"{info.st_dev}:{info.st_ino}"
        with state.locked():
            if hasattr(client, "assert_current"):
                client.assert_current()
            old=state.get(source)
            generation=old.get("generation",str(uuid.uuid4()))
            previous=old.get("end",0)
            changed=old.get("file_id")!=file_id or info.st_size<previous
            if changed:
                generation=str(uuid.uuid4())
            uncertain=changed or old.get("uncertain",True)
            local={"generation":generation,"end":info.st_size,"file_id":file_id,
                   "guard":old.get("guard") if not changed and previous==info.st_size else None,"uncertain":True,
                   "numeric_progress":old.get("numeric_progress", {}) if not changed else {},
                   # EX-202: the redacted conversation not yet sent to a Writer,
                   # carried across admitted spans of one generation.
                   "conversation":old.get("conversation", {}) if not changed else {},
                   "effort_complete":old.get("effort_complete", info.st_size == 0) and (not uncertain or info.st_size == 0)}
            # Persist unknown BEFORE network/parse: a killed hook cannot make a
            # later invocation assume continuous online admission.
            state.save(source,local)
            state.db.commit()
            try:
                boundary=client.request("/capture/boundary",{
                    "version":1,"source_id":source,"observation_id":entry["observation_id"],
                    "generation":generation,"end":info.st_size,"uncertain":uncertain})
            except ClientError:
                return "offline"
            if boundary.get("version")!=1 or boundary.get("source_id")!=source or boundary.get("generation")!=generation or boundary.get("end")!=info.st_size:
                raise ClientError("invalid_response")
            if old.get("epochs")!=boundary.get("policy_epochs") or old.get("watermark")!=boundary.get("deletion_watermark") or boundary.get("reason")=="excluded":
                state.scrub(source)
                local["conversation"] = {}
                if old.get("epochs") is not None or boundary.get("reason") == "excluded":
                    local["effort_complete"] = False
            client.epochs=boundary["policy_epochs"]
            local.update(epochs=boundary["policy_epochs"],watermark=boundary["deletion_watermark"],uncertain=False)
            state.save(source,local)
            state.drain(client)
            if not boundary.get("admission_id"):
                if payload.get("hook_event_name") in {"SessionEnd","ProcessExit"} and boundary.get("reason")=="admitted":
                    client.request("/capture/finalize",{"source_id":source},str(uuid.uuid5(uuid.UUID(source),generation+":final:"+str(info.st_size))))
                return boundary.get("reason","unsupported")
            start=boundary.get("start")
            if not isinstance(start,int) or not 0<=start<=info.st_size or uncertain:
                raise ClientError("invalid_response")
            if start!=previous:
                local["conversation"] = {}  # Never join turns across an unadmitted gap.
            if old.get("guard") is not None and old["guard"]!=guard(path,previous,source):
                local.update(uncertain=True,generation=str(uuid.uuid4()),guard=None,conversation={})
                state.save(source,local)
                state.db.commit()
                try:
                    reset=client.request("/capture/boundary",{
                        "version":1,"source_id":source,"observation_id":entry["observation_id"],
                        "generation":local["generation"],"end":info.st_size,"uncertain":True})
                    if (reset.get("version"),reset.get("source_id"),reset.get("generation"),reset.get("end")) == (1,source,local["generation"],info.st_size):
                        if reset.get("policy_epochs")!=local["epochs"] or reset.get("deletion_watermark")!=local["watermark"]:
                            state.scrub(source)
                        local.update(uncertain=False,epochs=reset["policy_epochs"],watermark=reset["deletion_watermark"])
                        state.save(source,local)
                except ClientError:
                    pass
                return "rewritten"
            local["guard"]=guard(path,info.st_size,source)
            state.save(source,local)
            progress=_empty_capture_progress()
            progress.update(local["numeric_progress"])
            progress.update({k: v for k, v in local["conversation"].items() if k in ("conversation", "answer")})
            progress.update(byte_offset=start,file_id=file_id)
            # Upstream parser uses a private in-memory SHA guard; the durable
            # boundary stores only a keyed guard, never a content-derived hash.
            with path.open("rb") as f:
                f.seek(max(0,start-4096))
                progress["cursor_guard"]=hashlib.sha256(f.read(min(start,4096))).hexdigest()[:24]
            parser=_parse_codex_rollout if agent=="codex" else _parse_transcript
            parsed=parser(str(path),progress,end_offset=info.st_size)
            if not parsed:
                return "malformed"
            if agent=="codex":
                prompts,files,commands,tail,_,_,usage,effort,_,after,_=parsed
            else:
                prompts,files,commands,tail,_,usage,effort,_,_,after,_=parsed
            if after["byte_offset"]>info.st_size:
                raise ClientError("invalid_span")
            local["numeric_progress"] = {k: dict(after[k]) for k in ("usage_components", "effort", "codex_usage_snapshot") if k in after}
            local["effort_complete"] = local["effort_complete"] and parsed[-1] == 0
            state.save(source, local)
            event=payload.get("hook_event_name","")
            phase="final" if event in {"SessionEnd","ProcessExit"} else "compact" if event=="PreCompact" else "checkpoint"
            # EX-202: one handoff per admitted span and phase. A checkpoint
            # carries the whole unsent conversation while it fits one Writer
            # part, because a teardown without new bytes finalizes the latest
            # handoff. A conversation that outgrows a part sends its first part
            # as this span's compact handoff, which a Writer reads; the rest
            # waits for the next span. A final span has room for two parts.
            early=None
            if phase=="checkpoint":
                if pending_bytes(after)>CONVERSATION_BYTES:
                    early=conversation_parts(after,tail,limit=1)[0]
                unsent={"conversation":[list(t) for t in after.get("conversation") or []],"answer":after.get("answer","")}
                whole=conversation_parts(unsent,tail,limit=1)
                text=whole[0] if whole and not unsent["conversation"] else checkpoint_summary(prompts,tail)
            else:
                parts=conversation_parts(after,tail,limit=2 if phase=="final" else 1)
                text=parts[0] if parts else checkpoint_summary(prompts,tail)
                early=parts[1] if len(parts)>1 else None
            local["conversation"]={k: after[k] for k in ("conversation","answer") if after.get(k)} if phase!="final" else {}
            if not text and not files and not commands and not usage and not (effort or {}).get("total_calls"):
                state.save(source, local)
                return "empty"
            handoff={"version":1,"source_id":source,"admission_id":boundary["admission_id"],"generation":generation,
                     "start":start,"end":info.st_size,"phase":phase,"summary":text or "Session tool activity.",
                     "files_touched":files,"commands_run":commands,"usage":usage,"effort":effort}
            handoff["effort"]["measurement"] = "cumulative"
            handoff["effort"]["complete"] = local["effort_complete"]
            handoff["effort"] = {**handoff["effort"], **_task_fields(payload)}
            if early:
                state.enqueue(source,{**handoff,"phase":"compact","summary":early,"usage":{},"effort":{}})
            state.enqueue(source,handoff)
            state.save(source,local)
            if phase=="final" and not early:
                # EX-197: one written-work packet shares the admitted span as its compact handoff.
                for summary,paths in written_packets(after,payload.get("cwd",os.getcwd()))[:1]:
                    try:
                        state.enqueue(source,{**handoff,"phase":"compact","summary":summary,"files_touched":paths[:40],
                                              "commands_run":[],"usage":{},"effort":{}})
                    except ClientError:
                        pass
            state.db.commit()  # durable before send; lost acknowledgement replays
            state.drain(client)
            return "captured"
    finally:
        if owned:
            state.close()
