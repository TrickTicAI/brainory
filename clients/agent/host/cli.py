"""`tricktic-mem` (also installed as `metrix-mem` on hosts upgraded from that name).

Recall, context packs and saving use this home's host credential (project and
global memory). Saves and corrections are decided automatically by the quality
judge; nothing waits for owner review. Owner administration (undoing a decision)
is not an agent command: it happens in the memory review screen.
"""
from __future__ import annotations
import argparse
import json
import os
import sys
from pathlib import Path
from capture.transport import ClientError, ERROR_MESSAGES
from . import memory
from .client import GLOBAL, HostClient, config_path, detect_project, load_config, state_path

RETIRED = {
    "pin": "Pinning was retired (owner, 2026-10-08).",
    "trust-writes": "Agent-save promotion is an owner policy in TrickTic Memory now.",
    "login": "TrickTic Memory has no owner login; agents use this host's credential.",
    "agent-token-bootstrap": "Credentials are issued when a host is provisioned.",
    "agent-token-list": "Credentials are issued when a host is provisioned.",
    "agent-token-revoke": "Credentials are issued when a host is provisioned.",
    "agent-token-rotate": "Credentials are issued when a host is provisioned.",
}
REVIEW = ("Saves are decided automatically by the quality judge in TrickTic Memory. Undoing a "
          "decision is an owner action in the memory review screen.")


def parser():
    p = argparse.ArgumentParser(prog="tricktic-mem", description="TrickTic Memory for agents.")
    p.add_argument("--api-url", help=argparse.SUPPRESS)
    sub = p.add_subparsers(dest="command", required=True)

    sc = sub.add_parser("scorecard", help="plain-English memory quality report")
    sc.add_argument("--json", action="store_true")
    sc.add_argument("--daily", action="store_true", help="read the stored daily summary")
    sc.add_argument("--site-url", help="settings site URL (default: http://127.0.0.1:8192)")
    sc.add_argument("--account", help="account UUID, only for a site with multiple owners")
    sc.add_argument("--owner-config", help="private JSON file with version, url and owner service token")

    r = sub.add_parser("recall", help="search this repository's and global memory")
    r.add_argument("query")
    r.add_argument("--limit", type=int, default=6)
    r.add_argument("--project", help="search this project instead of the current repository")
    r.add_argument("--all-scopes", action="store_true", help="this repository and global memory (the default)")
    r.add_argument("--global", dest="global_scope", action="store_true", help="global memory only")
    r.add_argument("--no-content", action="store_true")
    r.add_argument("--as-of")
    r.add_argument("--session-id", help="native memory session UUID (ADE or direct recall)")
    r.add_argument("--provider-session-id", help="provider session ID for a host recall")
    r.add_argument("--agent", choices=["claude", "codex", "muse", "agy"])
    r.add_argument("--json", action="store_true")

    mark = sub.add_parser("mark", aliases=["mark-useful"], help="record helpful or unhelpful feedback on a recalled memory")
    mark.add_argument("memory_item_id")
    mark.add_argument("--recall-id", required=True, help="recall_id shown beside this memory")
    mark.add_argument("--verdict", choices=["useful", "not_useful", "helpful", "unhelpful", "positive", "negative", "mixed"], default="useful")
    mark.add_argument("--score", type=float)
    mark.add_argument("--json", action="store_true")

    cp = sub.add_parser("context-pack", help="bounded task, board-unit or free-text context")
    subject = cp.add_mutually_exclusive_group(required=True)
    subject.add_argument("--task")
    subject.add_argument("--board-unit")
    subject.add_argument("--text")
    cp.add_argument("--path-hint", action="append")
    cp.add_argument("--repository")
    cp.add_argument("--profile", choices=["tiny", "standard", "deep", "custom"], default="custom")
    cp.add_argument("--max-tokens", type=int, default=2000)
    from context.render import SECTIONS
    cp.add_argument("--section", action="append", choices=SECTIONS,
                    help="show selected sections; fetches current authorized context")
    cp.add_argument("--json", action="store_true")

    w = sub.add_parser("remember", help="save a memory (this repository by default)")
    w.add_argument("content")
    w.add_argument("--title")
    w.add_argument("--summary")
    w.add_argument("--kind", default="note", choices=["semantic", "procedural", "episodic", "pointer", "note"])
    w.add_argument("--tag", action="append")
    w.add_argument("--project")
    w.add_argument("--global", dest="global_scope", action="store_true")
    w.add_argument("--confidence", choices=["confirmed", "likely", "uncertain", "outdated"])
    w.add_argument("--sensitivity", choices=["normal", "internal"],
                   help="default internal; a normal-only project (such as a synthetic canary) needs normal")
    w.add_argument("--promote", dest="promote", action="store_true", default=None)
    w.add_argument("--review", dest="promote", action="store_false")
    w.add_argument("--json", action="store_true")

    for name, help_ in (("forget", "archive a memory (mem_ id) or withdraw a pending save (memcand_ id)"),
                        ("correct", "replace a wrong or outdated memory (mem_ or memcand_ id)")):
        c = sub.add_parser(name, help=help_)
        c.add_argument("old" if name == "correct" else "target")
        if name == "correct":
            c.add_argument("new")
            c.add_argument("--title")
            c.add_argument("--kind", default="note")
            c.add_argument("--confidence")
            c.add_argument("--reason", default="Corrected by an agent via tricktic-mem.")
        else:
            c.add_argument("--reason")
        c.add_argument("--project")
        c.add_argument("--global", dest="global_scope", action="store_true")
        c.add_argument("--json", action="store_true")

    cx = sub.add_parser("context", help="what memory knows for this repository and globally")
    cx.add_argument("--project")
    cx.add_argument("--limit", type=int, default=12)
    cx.add_argument("--json", action="store_true")

    pr = sub.add_parser("promote", help="request an owner promotion for a candidate (optional)")
    pr.add_argument("candidate_id")
    pr.add_argument("--json", action="store_true")
    for name in ("candidates", "review"):
        c = sub.add_parser(name, help="owner undo (memory review screen)")
        c.add_argument("--status", default="pending")
        c.add_argument("--limit", type=int, default=50)
        c.add_argument("--promote-all", action="store_true")
        c.add_argument("--reject-all", action="store_true")
        c.add_argument("--json", action="store_true")
    oc = sub.add_parser("outcome", help="report this task's outcome to the memory A/B experiment (hashed task, no content)")
    oc.add_argument("kind", choices=["correctness", "completion", "rework"])
    oc.add_argument("value", choices=["pass", "fail", "unknown"])
    task = oc.add_mutually_exclusive_group()
    task.add_argument("--board-unit", help="board unit such as EX-95 (default: from the branch or environment)")
    task.add_argument("--task", help="task id")
    task.add_argument("--branch", help="Git branch naming the task")
    oc.add_argument("--source", choices=["client", "ci", "owner", "board"], default="client")
    oc.add_argument("--observed-at", help="RFC 3339 time the outcome was observed (default: now)")
    oc.add_argument("--session-id", help="native memory session UUID")
    oc.add_argument("--project", help="this project instead of the current repository")
    oc.add_argument("--json", action="store_true")
    sub.add_parser("doctor", help="client, credential, service and capture health")
    sub.add_parser("status", help="service and credential health")
    for name in RETIRED:
        c = sub.add_parser(name, help="retired")
        c.add_argument("rest", nargs=argparse.REMAINDER)
    return p


def scope_for(args):
    if getattr(args, "global_scope", False):
        return {"type": GLOBAL}
    if getattr(args, "project", None):
        return {"type": "project", "id": args.project}
    return None


def emit_repository(args, reply, call):
    from context.repository import compose
    structured = reply["result"].get("structuredContent") or {}
    answer = compose(structured, call)
    if answer is None:
        return False
    emit(args, dict(structured, repository_answer=answer), [answer["text"]])
    return True


def emit(args, value, lines):
    if getattr(args, "json", False):
        print(json.dumps(value, ensure_ascii=False))
    else:
        print("\n".join(lines) if lines else "(nothing)")


REFUSALS = {
    "protected_forget_is_owner_only": "only the owner can forget this memory, from the memory review screen",
    "owner_candidate": "the owner proposed it; only the owner can act on it",
    "candidate_withdrawn": "that save was already withdrawn",
    "candidate_rejected": "that save was rejected; it is not in memory",
    "candidate_merged": "that save was merged into an existing memory; use the memory's mem_ id",
}


def outcome(tool, value, target):
    """One line saying what the service did, and whether it was refused.

    Never claims an archive or correction the service did not report."""
    reply = value.get(tool, value) if isinstance(value, dict) else {}
    result = reply.get("outcome")
    if result is None:  # A service from before outcomes were reported.
        if tool == "forget" and reply.get("status") == "archived":
            result = "archived"
        elif reply.get("memory_item_id") and tool == "correct" and reply.get("status") == "accepted":
            result = "applied"
        else:
            result = "queued"
    memory_id, candidate = reply.get("memory_item_id"), reply.get("candidate_id")
    if result == "refused":
        reason = reply.get("reason") or "refused"
        return f"Refused: {target} was not {'forgotten' if tool == 'forget' else 'corrected'} ({reason}): {REFUSALS.get(reason, 'the memory service refused it')}.", False
    lines = {
        ("forget", "archived"): f"Archived {memory_id or target}",
        ("forget", "withdrawn"): f"Withdrew pending save {candidate or target}; it will not be saved.",
        ("forget", "queued"): f"Forget of {target} is waiting for review ({candidate}); it is not archived yet.",
        ("correct", "applied"): f"Corrected {target}; the current version is {memory_id}.",
        ("correct", "replaced"): (f"Replaced pending save {target} with memory {memory_id}." if memory_id else
                                  f"Replaced pending save {target} with {candidate}; it goes to the quality judge."),
        ("correct", "queued"): f"Correction of {target} sent to the quality judge ({candidate}).",
    }
    return lines.get((tool, result), f"{tool} of {target}: {result}"), True


def finish(args, tool, value, target):
    line, ok = outcome(tool, value, target)
    if getattr(args, "json", False):
        print(json.dumps(value, ensure_ascii=False))
    else:
        print(line)
    if not ok and getattr(args, "json", False):
        print(line, file=sys.stderr)
    return 0 if ok else 1


def result_of(reply):
    if reply.get("error"):
        from capture.transport import safe_error
        raise ClientError(safe_error((reply["error"].get("data") or {}).get("code") or "unavailable"))
    if reply.get("result", {}).get("isError"):
        raise ClientError("unavailable")
    return reply.get("result", {}).get("structuredContent", reply.get("result", {}))


def run(args, cwd):
    if args.command in {"mark", "mark-useful"}:
        value = result_of(memory.mark_useful(mark_args(args), cwd))
        emit(args, value, [f"Recorded {value['mark_useful']['helpful_signal']} feedback for {args.memory_item_id}."])
        return 0
    if args.command == "scorecard":
        from .scorecard import run as scorecard_run
        return scorecard_run(args)
    if args.command in RETIRED:
        print(RETIRED[args.command], file=sys.stderr)
        return 2
    if args.command in {"candidates", "review"}:
        print(REVIEW, file=sys.stderr)
        return 2
    if args.command in {"recall", "context"}:
        scope = None if getattr(args, "all_scopes", False) else scope_for(args)
        query = args.query if args.command == "recall" else (detect_project(cwd) or "") + " project rules preferences decisions procedures"
        call = {"query": query[:4000], "budget": {"max_items": max(2, args.limit)}, "include_content": args.command == "recall" and not args.no_content}
        if args.command == "recall" and args.as_of:
            call["as_of"] = args.as_of
        if scope and scope.get("type") == GLOBAL:
            call["scope"] = scope
        elif scope:
            call["scopes"] = [scope, {"type": GLOBAL}]
        if getattr(args, "session_id", None):
            call["session_id"] = args.session_id
        from .client import caller_session
        if getattr(args, "session_id", None) and getattr(args, "provider_session_id", None):
            raise ClientError("invalid_session")
        identity = caller_session(args.provider_session_id, args.agent) if getattr(args, "provider_session_id", None) else None
        reply = memory.recall(call, cwd, session=identity)
        if emit_repository(args, reply, call):
            return 0
        found = memory.items(reply)[:args.limit]
        emit(args, reply["result"]["structuredContent"], [memory.format_items([f], "").strip() for f in found])
        return 0
    if args.command == "context-pack":
        pack = memory.context_pack({"task_id": args.task, "board_unit_id": args.board_unit, "text": args.text,
                                    "path_hints": args.path_hint or [], "repository": args.repository,
                                    "profile": args.profile, "max_tokens": args.max_tokens}, cwd)
        from context.render import pack_text
        # Plain reading text; named sections keep the strict qualified projection.
        emit(args, pack, [memory.format_pack(pack, 20000, max_tokens=args.max_tokens, sections=args.section)
                          if args.section else pack_text(pack)])
        return 0
    if args.command == "remember":
        call = {"content": args.content, "kind": args.kind}
        for field in ("title", "summary", "confidence", "sensitivity"):
            if getattr(args, field, None):
                call[field] = getattr(args, field)
        if args.tag:
            call["tags"] = args.tag
        if scope_for(args):
            call["scope"] = scope_for(args)
        if args.promote is not None:
            call["metadata"] = {"promote_requested": bool(args.promote)}
        value = result_of(memory.remember(call, cwd, promotion="judge"))
        emit(args, value, [f"Saved: {value.get('remember', value).get('candidate_id') or value.get('remember', value).get('memory_item_id') or 'ok'}"])
        return 0
    if args.command == "forget":
        item = memory.exact_id(args.target)
        call = {"memory_item_id": item}
        if args.reason:
            call["reason"] = args.reason
        if scope_for(args):
            call["scope"] = scope_for(args)
        return finish(args, "forget", result_of(memory.forget(call, cwd)), item)
    if args.command == "correct":
        item = memory.exact_id(args.old)
        call = {"memory_item_id": item, "content": args.new, "reason": args.reason}
        if args.title:
            call["title"] = args.title
        if scope_for(args):
            call["scope"] = scope_for(args)
        return finish(args, "correct", result_of(memory.correct(call, cwd, promotion="judge")), item)
    if args.command == "promote":
        value = result_of(memory.promotion("memory.request_promotion", {"candidate_ids": [args.candidate_id]}, cwd))
        emit(args, value, ["Promotion requested; the owner may act on it in the review screen."])
        return 0
    if args.command in {"doctor", "status"}:
        return doctor(args.command == "doctor", cwd)
    if args.command == "outcome":
        project = args.project or detect_project(cwd)
        if not project:
            raise ClientError("scope_denied")
        return report_outcome(args, HostClient("project:" + project), cwd)
    return 2


def outcome_body(args, cwd):
    """EX-95: the content-free outcome request. Only the hashed task key and
    enumerated states are sent; the board unit, task id or branch stays local."""
    import uuid
    from datetime import datetime, timezone
    from automatic_context import UNIT, branch_identity, task_identity, task_key
    if args.board_unit:
        if not UNIT.fullmatch(args.board_unit.strip()):
            raise ClientError("invalid_task")
        identity = ("board_unit", args.board_unit.strip().upper())
    elif args.task:
        if not 0 < len(args.task.strip()) <= 200:
            raise ClientError("invalid_task")
        identity = ("task", args.task.strip())
    elif args.branch:
        identity = branch_identity(args.branch)
    else:
        identity = task_identity({"cwd": cwd}, cwd)
    if not identity:
        raise ClientError("task_unidentified")
    if args.observed_at:
        try:
            observed = datetime.fromisoformat(args.observed_at.replace("Z", "+00:00"))
        except ValueError:
            raise ClientError("invalid_time") from None
        if observed.tzinfo is None:
            raise ClientError("invalid_time")
    else:
        observed = datetime.now(timezone.utc)
    body = {"task_key": task_key(*identity), "task_kind": identity[0], "kind": args.kind,
            "value": args.value, "source": args.source,
            "observed_at": observed.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "idempotency_key": "outcome-" + uuid.uuid4().hex}
    if args.session_id:
        try:
            body["session_id"] = str(uuid.UUID(args.session_id))
        except ValueError:
            raise ClientError("invalid_session") from None
    return body


def report_outcome(args, client, cwd):
    body = outcome_body(args, cwd)
    try:
        reply = client.request("/quality/causal-ab/outcomes", body)
    except ClientError as exc:
        if exc.status not in {404, 501}:
            raise
        # An older service has no outcome route; nothing was recorded.
        reply = {"accepted": False, "reason": "unsupported"}
    if reply.get("accepted") is True:
        line = f"Recorded {args.kind} {args.value} for this task ({body['task_kind']})."
    elif reply.get("reason") == "experiment_disabled":
        line = "The memory experiment is off for this project; the outcome was not recorded."
    else:
        line = "This memory service does not record task outcomes yet; nothing was recorded."
    emit(args, {**reply, "task_kind": body["task_kind"]}, [line])
    return 0


def doctor(full, cwd):
    report = {"config": str(config_path())}
    try:
        config = load_config()
        report["credential"] = {"state": "healthy", "expires_at": config.get("expires_at")}
    except (ClientError, OSError, ValueError) as exc:
        report["credential"] = {"state": getattr(exc, "reason", "missing")}
        print(json.dumps(report, indent=2))
        return 1
    project = detect_project(cwd)
    report["project"] = project
    ok = True
    for scope in ([f"project:{project}"] if project else []) + [GLOBAL]:
        try:
            view = HostClient(scope).binding()
            report[scope] = {"state": "healthy", "scope_type": view.get("scope_type"),
                             "capabilities": view.get("capabilities")}
        except ClientError as exc:
            report[scope] = {"state": exc.reason}
            ok = ok and scope != GLOBAL
    report["dropped_briefings"] = memory.dropped_briefings()
    if full:
        from installer.main import active_root
        active = active_root(Path.home())
        report["bundle"] = active.resolve().name if active.is_symlink() else ("unmanaged" if active.exists() else "not_installed")
        from .capture import HostState
        outbox = {}
        for name in ("capture", "capture-global"):
            root = state_path()/name
            if root.is_dir():
                state = HostState(root)
                try:
                    outbox[name] = state.db.execute("SELECT count(*) FROM outbox").fetchone()[0]
                finally:
                    state.close()
        report["capture_outbox"] = outbox
    print(json.dumps(report, indent=2))
    return 0 if ok else 1


def ade_run(args, cwd):
    """Homes the ADE manages without a host credential: its one scoped profile."""
    from capture.transport import Client
    import hashlib
    client = Client(cwd=cwd)
    if getattr(args, "global_scope", False) or getattr(args, "project", None):
        raise ClientError("scope_denied")
    def key(value):
        return "cli-" + hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()[:48]
    if args.command == "outcome":
        return report_outcome(args, client, cwd)
    if args.command in {"mark", "mark-useful"}:
        call = memory.resolve(mark_args(args))  # EX-203: a task start's short handle.
        call["idempotency_key"] = key(call)
        value = result_of(client.rpc("memory.mark_useful", call))
        emit(args, value, [f"Recorded {value['mark_useful']['helpful_signal']} feedback for {args.memory_item_id}."])
        return 0
    if args.command == "recall":
        if args.provider_session_id:
            raise ClientError("invalid_session")
        call = {"query": args.query[:4000], "budget": {"max_items": args.limit}}
        if args.session_id:
            call["session_id"] = args.session_id
        reply = client.rpc("recall", call, True)
        if emit_repository(args, reply, call):
            return 0
        emit(args, result_of(reply), [memory.format_items(memory.items(reply), "", 4000)])
        return 0
    scope = client.request("/binding").get("scope", {})
    if args.command == "remember":
        call = {"content": args.content, "kind": args.kind, "sources": [memory.SOURCE],
                "scope": {"type": scope.get("scope_type"), "id": scope.get("upstream_project_id")}}
        call["idempotency_key"] = key(call)
        emit(args, result_of(client.rpc("remember", call)), ["Saved."])
        return 0
    if args.command in {"forget", "correct"}:
        target = memory.exact_id(args.target if args.command == "forget" else args.old)
        if not target.startswith("mem_"):
            # Candidates are decided through this home's host credential.
            raise ClientError("candidate_host_only")
        call = {"memory_item_id": target}
        if args.command == "correct":
            call.update(content=args.new, reason=args.reason)
        call["idempotency_key"] = key(call)
        return finish(args, args.command, result_of(client.rpc(args.command, call)), target)
    raise ClientError("unsupported_client")


def main(argv=None):
    args = parser().parse_args(argv)
    try:
        from .client import available, explicit_host_config
        explicit = explicit_host_config()
        if args.command in {"recall", "remember", "forget", "correct", "mark", "mark-useful", "outcome"} and explicit is None and ("REMOTE_SESSION_MEMORY_CONFIG" in os.environ or not available()):
            return ade_run(args, os.getcwd())
        return run(args, os.getcwd())
    except ClientError as exc:
        writes = {"remember", "forget", "correct", "mark", "mark-useful"}
        hint = {"request_timeout": (" The change was not confirmed within its time limit. Running the same command again"
                                    " with identical arguments is safe: a committed change is returned, never applied twice."
                                    if args.command in writes else " The lookup exceeded its time limit. Retrying may help."),
                "provider_timeout": " The search provider took too long. Retrying may help.",
                "provider_unavailable": " The search provider is unavailable. Retrying may help.",
                "rate_limited": " The request limit was reached. Wait a little before retrying.",
                "internal": " Memory encountered an internal error. Retrying may help; if it continues, check service health.",
                "unavailable": " Memory is temporarily unavailable. Retrying may help.",
                "feature_unconfigured": " This feature is not configured. Configure it before retrying.",
                "scorecard_owner_config_required": " Run in a terminal to sign in with your memory site password, or use --owner-config for automation. Agent credentials cannot inspect quality.",
                "unsupported": " This memory service does not accept it from host sessions yet.",
                "invalid_id": " forget and correct need an exact memory id (mem_...) or pending-save id"
                              " (memcand_...); nothing was searched or changed. Find the id with `tricktic-mem recall`.",
                "not_found": " No memory or pending save has that id in this repository's or global memory.",
                "memory_not_shown": " This memory was never shown to this caller in that recall. Send the same mark again with the recall_id that did: in a recall result, the one on the memory's own row; in a briefing, the one in the heading above the memory. Where that heading names two, take the one for the label on the memory's line, [project] or [global].",
                "candidate_host_only": " Pending saves (memcand_...) can be withdrawn only from a host session.",
                "task_unidentified": " No task identity was found; pass --board-unit, --task or --branch.",
                "invalid_task": " Use a board unit such as EX-95 or a task id of at most 200 characters.",
                "invalid_time": " Use an RFC 3339 time with a timezone, such as 2026-10-24T12:00:00Z."}.get(exc.reason, "")
        message = ERROR_MESSAGES.get(exc.reason, hint.strip() or "Check the reason code before retrying.")
        if args.command == "scorecard" and exc.reason in {"policy_denied", "capability_denied"}:
            message = "The configured owner service credential cannot inspect this memory account."
        if getattr(args, "json", False):
            print(json.dumps({"error": {"code": exc.reason, "message": message, "retryable": exc.retryable}}), file=sys.stderr)
        else:
            print(f"Memory request failed ({exc.reason}). {message}", file=sys.stderr)
        return 1
    except (OSError, ValueError, KeyError, TypeError):
        # Never echo configuration, paths, credentials or upstream bodies.
        print("Memory request failed (unavailable).", file=sys.stderr)
        return 1


def mark_args(args):
    import uuid
    item = memory.exact_id(args.memory_item_id)
    if not item.startswith("mem_"):
        raise ClientError("invalid_id")
    try:
        receipt = str(uuid.UUID(args.recall_id))
    except ValueError:
        raise ClientError("invalid_recall_id") from None
    call = {"memory_item_id": item, "recall_id": receipt, "verdict": args.verdict}
    if args.score is not None:
        call["score"] = args.score
    return call
