"""Memory operations for host sessions: project and global memory, both writable.

Recall runs one native recall per scope and keeps each scope's own receipt,
snapshot and ranking; nothing combined is invented. Writes go to exactly one
scope: the one named, else the session's project. Correct, forget and
feedback reach the scope that holds the item (recall receipts route feedback).
"""
from __future__ import annotations
import hashlib
import json
import re
import sqlite3
import time
import uuid
from capture.transport import ClientError
from .client import GLOBAL, HostClient, detect_project, legs, mark, private_dir, scope_name, state_path

CONTRACT = "tricktic.memory.client-recall.v2"
SOURCE = {"type": "agent_note", "id": "tricktic-memory-client",
          "evidence_note": "Recorded by an agent via the TrickTic memory client."}
# Forget and correct act on exactly the memory or candidate named, never a search hit.
EXACT_ID = re.compile(r"(?:mem|memcand)_[A-Za-z0-9_:.-]{1,240}")


def _key(client, name, arguments):
    raw = json.dumps([client.scope, name, arguments], sort_keys=True, separators=(",", ":"))
    return "host-" + hashlib.sha256(raw.encode()).hexdigest()[:48]


def _error(reply):
    error = reply.get("error") if isinstance(reply, dict) else None
    if error:
        from capture.transport import safe_error
        return safe_error((error.get("data") or {}).get("code") or "unavailable")
    if reply.get("result", {}).get("isError"):
        return "unavailable"
    return None


def _clients(arguments, cwd, config, **known):
    named = ([arguments["scope"]] if arguments.get("scope") is not None else []) + list(arguments.get("scopes") or [])
    if named:
        return [HostClient(scope_name(v), config) for v in named[:20]], True
    return legs(cwd, config, **known), False


class Unsaved(ClientError):
    """An automatic lookup whose receipts could not be saved. `reply` is what it
    found: only to tell whether something was lost, never to be shown.
    `complete`: every scope answered."""

    def __init__(self, cause, reply, complete):
        super().__init__("receipt_unsaved", True)
        self.cause, self.reply, self.complete = cause, reply, complete


def recall(arguments, cwd=None, config=None, *, session=None, confirms=False, **known):
    """`project=` when the caller already detected this checkout's project.
    `confirms`: the next prompt notices when this answer was never shown. Only
    then may automatic lookups overlap: global memory can answer, and count its
    standing instructions as sent, while the project lookup fails."""
    from .client import caller_session
    identity = session
    if identity is None and not arguments.get("session_id"):
        identity = caller_session()
    clients, explicit = _clients(arguments, cwd, config, **known)
    budget = dict(arguments.get("budget") or {})
    if not arguments.get("automatic"):
        budget.setdefault("max_items", 8)
    for field in ("max_items", "max_chars", "max_tokens"):
        if field in budget and (type(budget[field]) is not int or budget[field] < len(clients)):
            raise ClientError("aggregate_budget_too_small")
    from capture.profiles import begin_event, pending_output, scope_budget
    event = None
    measurable = len(clients) == 1 or (len(clients) == 2 and clients[0].scope != GLOBAL and clients[1].scope == GLOBAL)
    prefer_project = (not explicit and "budget" not in arguments and not arguments.get("automatic")
                      and len(clients) == 2 and clients[0].scope.startswith("project:")
                      and clients[1].scope == GLOBAL)
    origin = None
    results, content = [], []
    for client in clients:
        client.recall_session = identity

    paired = measurable and len(clients) == 2 and not explicit and not arguments.get("session_id")
    if paired and (confirms or not arguments.get("automatic")):
        clients[0].request_parallel = "automatic" if arguments.get("automatic") else "asked"
    scope_denied = {"policy_denied", "capability_denied", "not_found"}

    def request(index, client):
        args = {k: v for k, v in arguments.items() if k not in {"scope", "scopes", "budget"}}
        if not arguments.get("automatic") and client.scope == GLOBAL and clients[0].scope.startswith("project:"):
            args.setdefault("project_context", clients[0].scope[8:])
        args["budget"] = scope_budget(budget, index, len(clients), prefer_project)
        if event:
            args["composition"] = event
        return args

    def lookup(client, args):
        """A refusal inside a JSON-RPC reply counts like a refused request."""
        reply = client._rpc("recall", args, True)
        if _error(reply):
            raise ClientError(_error(reply))
        return reply

    def fetch():
        nonlocal origin, event, prefer_project
        for index, client in enumerate(clients):
            try:
                if origin is None:
                    event = begin_event(client, arguments, len(clients) - index) if measurable else None
                    origin = client
                if index == 0 and event and paired and getattr(client, "parallel_ready", False):
                    break
                reply = lookup(client, request(index, client))
            except ClientError as exc:
                if not explicit and client.scope != GLOBAL and exc.reason in scope_denied:
                    origin, event, prefer_project = None, None, False
                    continue
                raise
            yield client, reply
        else:
            return

        # Both grants use the same measurement ticket. Overlap their independent
        # HTTP reads, then compose in the same order as a serial lookup.
        from concurrent.futures import ThreadPoolExecutor
        project, owner = clients
        # Both requests are complete before either is sent: the fallback below
        # changes what `request` reads.
        asked = [request(index, client) for index, client in enumerate(clients)]
        with ThreadPoolExecutor(max_workers=1) as pool:
            other = pool.submit(lookup, owner, asked[1])
            try:
                project_reply = lookup(project, asked[0])
            except ClientError as exc:
                if exc.reason not in scope_denied:
                    raise
            else:
                yield project, project_reply
                yield owner, other.result()
                return
            # The project was refused after it admitted the ticket. Global
            # memory still serves this session, but that ticket can no longer
            # prove its output. Ask again only when it was refused too.
            origin, event, prefer_project = None, None, False
            try:
                owner_reply = other.result()
            except ClientError as exc:
                if exc.reason not in scope_denied:
                    raise
                event = begin_event(owner, arguments, 1)
                origin, owner_reply = owner, lookup(owner, request(1, owner))
            yield owner, owner_reply

    unsaved, complete = None, True
    try:
        for client, reply in fetch():
            result = reply.get("result", {})
            data = result.get("structuredContent", {}).get("recall", {})
            if not data.get("recall_id") or not isinstance(result.get("content"), list):
                raise ClientError("invalid_response")
            # Before anything is shown: a short handle means nothing without its
            # receipt. The project's is saved while the global lookup still runs.
            if unsaved is None:
                try:
                    remember_receipt(client.scope, data, RECEIPT_WAIT if arguments.get("automatic") else ASKED_RECEIPT_WAIT)
                except (ClientError, OSError, sqlite3.Error) as exc:
                    if not arguments.get("automatic"):
                        raise ClientError("receipt_unsaved", True) from None
                    unsaved = exc  # The other half still says whether anything was lost.
            results.append({"scope": client.scope, "result": result})
            content.extend(result["content"])
    except ClientError:
        if unsaved is None:
            raise
        complete = False
    if not results:
        raise ClientError("policy_denied")
    reply = {"jsonrpc": "2.0", "id": 1, "result": {"content": content,
            "structuredContent": {"contract": CONTRACT, "results": results}}}
    if unsaved is not None:
        raise Unsaved(unsaved, reply, complete)
    if arguments.get("automatic"):
        pending_output(origin, event, reply)
    return reply


def items(reply):
    """Recalled items across scopes, interleaved so every scope's best come first."""
    data = reply.get("result", {}).get("structuredContent", {})
    return recall_items(data)


def recall_items(data):
    """Keep each native receipt beside its items, including older servers."""
    lists = []
    legs = data.get("results", []) if "results" in data else [{"result": {"structuredContent": data}}]
    for leg in legs:
        recall = leg.get("result", {}).get("structuredContent", {}).get("recall", {})
        scope = leg.get("scope")
        if isinstance(scope, dict):
            scope = scope.get("scope_type") or scope.get("type")
        lists.append([dict(item, _scope=scope, recall_id=recall.get("recall_id"))
                      for item in recall.get("items", []) if isinstance(item, dict)])
    out = []
    for rank in range(max((len(v) for v in lists), default=0)):
        out.extend(v[rank] for v in lists if rank < len(v))
    return out


RECEIPT_WAIT = 5  # Seconds. Receipts are held for one short transaction.
# An asked recall may wait longer, for a slow moment of the disk (EX-296). A hook may not:
# its host stops it. Codex ends a tool call after 90 seconds. Finding the project (3), the
# registration (4) and two lookups one after the other (32 each) leave 19 for two receipts.
ASKED_RECEIPT_WAIT = 9


def _receipts():
    from capture.state import State
    root = state_path() / "receipts"
    return State(root)


def remember_receipt(scope, data, wait=RECEIPT_WAIT):
    state = _receipts()
    rules = data.get("rules_brief") if isinstance(data.get("rules_brief"), dict) else {}
    # EX-184/203: rules delivered with this receipt are marked through it too.
    ruled = [i.get("id") for i in rules.get("items") or [] if isinstance(i, dict)]
    book = data.get("project_rulebook")
    if isinstance(book, dict):
        ruled.extend(i.get("id") for i in book.get("items") or [] if isinstance(i, dict))
    try:
        with state.locked(wait):
            state.db.execute("CREATE TABLE IF NOT EXISTS recall_routes (receipt TEXT PRIMARY KEY, scope TEXT NOT NULL, items TEXT NOT NULL, created REAL NOT NULL)")
            ids = [v for v in [*data.get("memory_item_ids", []), *ruled] if isinstance(v, str) and len(v) <= 256][:1000]
            state.db.execute("INSERT OR REPLACE INTO recall_routes VALUES(?,?,?,?)",
                             (str(uuid.UUID(str(data["recall_id"]))), scope, json.dumps(ids), time.time()))
    finally:
        state.close()


DROPPED_SECONDS = 7 * 86400
DROPPED_LIMIT = 200


def note_dropped(exc):
    """A briefing was found but not shown, because its receipts could not be
    saved. Leaves when and why, never what: `tricktic-mem status` counts these."""
    from capture.state import Busy
    busy = isinstance(exc, Busy) or isinstance(exc, sqlite3.OperationalError) and "locked" in str(exc)
    try:
        root, now = private_dir("dropped-briefings"), int(time.time())
        kept = sorted(root.iterdir())
        for path in kept[:-DROPPED_LIMIT] + [p for p in kept[-DROPPED_LIMIT:] if _dropped_at(p) < now - DROPPED_SECONDS]:
            path.unlink(missing_ok=True)
        mark(root / f"{now}.{'receipts_busy' if busy else 'receipts_unwritable'}.{uuid.uuid4().hex}")
    except (ClientError, OSError):
        pass  # Not even an empty file can be made in this home.


def _dropped_at(path):
    at = path.name.partition(".")[0]
    return int(at) if at.isdecimal() else 0


def dropped_briefings():
    """How many briefings this home dropped in the last seven days, and why."""
    root, since = state_path() / "dropped-briefings", time.time() - DROPPED_SECONDS
    rows = sorted((_dropped_at(p), p.name.split(".")[1]) for p in root.iterdir() if _dropped_at(p) >= since) if root.is_dir() else []
    if not rows:
        return {"state": "healthy", "last_7_days": 0}
    reasons = [reason for _, reason in rows]
    return {"state": "degraded", "last_7_days": len(rows), "reasons": {r: reasons.count(r) for r in sorted(set(reasons))},
            "last_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(rows[-1][0]))}


def _receipt_scope(receipt, item):
    try:
        receipt = str(uuid.UUID(str(receipt)))
    except ValueError:
        return None
    state = _receipts()
    try:
        with state.locked(RECEIPT_WAIT):
            state.db.execute("CREATE TABLE IF NOT EXISTS recall_routes (receipt TEXT PRIMARY KEY, scope TEXT NOT NULL, items TEXT NOT NULL, created REAL NOT NULL)")
            row = state.db.execute("SELECT scope,items FROM recall_routes WHERE receipt=?", (receipt,)).fetchone()
    finally:
        state.close()
    return row[0] if row and (item is None or item in json.loads(row[1])) else None


HANDLE = re.compile(r"(?:mem|memcand)_[A-Za-z0-9]{6}")
HANDLE_CHARS = 6
RESOLVE_ROWS = 500
RESOLVE_SECONDS = 7 * 24 * 3600


def handle(item_id):
    """EX-203: the short form a task start shows for a memory id (the service's
    `shape::text::handle`): its kind prefix and last six letters or digits."""
    kind, separator, rest = item_id.partition("_")
    tail = [c for c in rest if c.isascii() and c.isalnum()]
    if not separator or len(tail) <= HANDLE_CHARS + 2:
        return item_id
    return kind + "_" + "".join(tail[-HANDLE_CHARS:])


def resolve(arguments):
    """A short handle from a task start, as `memory_item_id`, becomes the full id
    through the receipts this home kept for its deliveries. A mark without a
    receipt gets the one that delivered it; a given receipt is searched first
    and never replaced. Ambiguous or unknown handles are left as they are."""
    target = arguments.get("memory_item_id")
    if not isinstance(target, str) or not HANDLE.fullmatch(target):
        return arguments
    state = _receipts()
    try:
        with state.locked(RECEIPT_WAIT):
            state.db.execute("CREATE TABLE IF NOT EXISTS recall_routes (receipt TEXT PRIMARY KEY, scope TEXT NOT NULL, items TEXT NOT NULL, created REAL NOT NULL)")
            rows = state.db.execute("SELECT receipt,items FROM recall_routes WHERE created>=? ORDER BY created DESC LIMIT ?",
                                    (time.time() - RESOLVE_SECONDS, RESOLVE_ROWS)).fetchall()
    finally:
        state.close()
    found = []
    for receipt, items in rows:
        for item in json.loads(items):
            if item == target:
                return arguments  # A real id that happens to look short.
            if handle(item) == target:
                found.append((receipt, item))
    given = arguments.get("recall_id")
    pick = [f for f in found if f[0] == str(given).lower()] or found
    if len({item for _, item in pick}) != 1:
        return arguments
    out = dict(arguments, memory_item_id=pick[0][1])
    if not given and ("recall_id" in arguments or "verdict" in arguments):
        out["recall_id"] = pick[0][0]
    return out


def write_scope(arguments, cwd, config=None):
    """The one scope a write lands in: the named one, else this project."""
    if arguments.get("scope") is not None:
        return HostClient(scope_name(arguments["scope"]), config)
    project = detect_project(cwd)
    if not project:
        return HostClient(GLOBAL, config)
    return HostClient("project:"+project, config)


def _write(client, tool, args, key, promotion=None):
    """Saving runs under this host's agent grant through the host write route
    (the native write tools admit agent writes only for an ADE workspace).
    The reply is the MCP tool's structured payload, `{tool: ...}`."""
    from .client import agent_name
    body = {"tool": tool, "arguments": args, "agent": agent_name()}
    if promotion:
        body["promotion"] = promotion
    payload = client.request("/host/write", body, key)
    return {"jsonrpc": "2.0", "id": 1, "result": {"content": [{"type": "text", "text": json.dumps(payload)}],
                                                   "structuredContent": payload}}


def remember(arguments, cwd=None, config=None, promotion="write_time"):
    """MCP saves are gated at write time; `tricktic-mem remember` asks the judge."""
    client = write_scope(arguments, cwd, config)
    scope = client.binding()
    args = {k: v for k, v in arguments.items() if k != "idempotency_key"}
    args["scope"] = {"type": scope.get("scope_type"), "id": scope.get("upstream_project_id")}
    args.setdefault("kind", "note")
    args.setdefault("sensitivity", "internal")
    args.setdefault("sources", [SOURCE])
    return _write(client, "remember", args, arguments.get("idempotency_key") or _key(client, "remember", args), promotion)


def _by_item(name, arguments, cwd, config, scope=None, promotion=None):
    """Correct/forget/feedback in the scope holding the item; others are untouched."""
    if scope:
        clients = [HostClient(scope, config)]
    elif arguments.get("scope") is not None:
        clients = [HostClient(scope_name(arguments["scope"]), config)]
    else:
        clients = legs(cwd, config)
    args = {k: v for k, v in arguments.items() if k not in {"scope", "idempotency_key"}}
    reply = None
    for client in clients:
        key = arguments.get("idempotency_key") or _key(client, name, args)
        try:
            if name in {"correct", "forget"}:
                reply = _write(client, name, args, key, promotion)
            else:
                reply = client._rpc(name, dict(args, idempotency_key=key))
        except ClientError as exc:
            if scope is None and arguments.get("scope") is None and client.scope != GLOBAL and exc.reason in {"policy_denied", "capability_denied", "not_found"}:
                continue
            if exc.status == 404 and name in {"correct", "forget"}:
                # No such memory or candidate in any scope this session uses.
                raise ClientError("not_found", False, 404) from None
            raise
        if _error(reply) not in ("not_found",):
            return reply
    if reply is None:
        raise ClientError("not_found")
    return reply


def exact_id(target):
    """A `mem_` memory id or `memcand_` candidate id, else `invalid_id`."""
    if not isinstance(target, str) or not EXACT_ID.fullmatch(target):
        raise ClientError("invalid_id")
    return target


def correct(arguments, cwd=None, config=None, promotion=None):
    """`promotion` decides a replaced pending save the way it was first saved:
    `tricktic-mem` passes "judge" (EX-160); a memory's correction is always judged."""
    arguments = resolve(arguments)
    exact_id(arguments.get("memory_item_id"))
    return _by_item("correct", arguments, cwd, config, promotion=promotion)


def forget(arguments, cwd=None, config=None):
    arguments = resolve(arguments)
    exact_id(arguments.get("memory_item_id"))
    return _by_item("forget", arguments, cwd, config)


def mark_useful(arguments, cwd=None, config=None):
    arguments = resolve(arguments)
    scope = _receipt_scope(arguments.get("recall_id"), arguments.get("memory_item_id")) if arguments.get("recall_id") else None
    return _by_item("memory.mark_useful", arguments, cwd, config, scope)


def promotion(name, arguments, cwd=None, config=None):
    client = write_scope(arguments, cwd, config)
    args = {k: v for k, v in arguments.items() if k != "scope"}
    if name != "memory.promotion_status":
        args.setdefault("idempotency_key", _key(client, name, args))
    return client._rpc(name, args)


def pack_body(arguments):
    """The native context-pack request for a task, board unit or free text."""
    subject = arguments.get("subject")
    hints = [h for h in arguments.get("path_hints") or [] if isinstance(h, str)][:20]
    if not isinstance(subject, dict):
        for kind, field in (("task", "task_id"), ("board_unit", "unit_id"), ("board_unit", "board_unit_id"), ("free_text", "text")):
            if isinstance(arguments.get(field), str) and arguments[field].strip():
                key = "unit_id" if kind == "board_unit" else field
                subject = {"kind": kind, key: arguments[field].strip()[:2000]}
                break
    if not isinstance(subject, dict):
        raise ClientError("invalid_request")
    subject = dict(subject, path_hints=hints or subject.get("path_hints", []))
    max_tokens = arguments.get("max_tokens", 2000)
    if type(max_tokens) is not int or not 1 <= max_tokens <= 16000:
        raise ClientError("invalid_request")
    profile = arguments.get("profile") if arguments.get("profile") in {"tiny", "standard", "deep", "custom"} else "custom"
    body = {"subject": subject, "max_tokens": max_tokens, "profile": profile}
    if arguments.get("automatic") is True:
        body["automatic"] = True  # A hook's pack is an automatic offer, not deliberate use.
    return body


def context_pack(arguments, cwd=None, config=None, *, session=None):
    """Task-start context for this project (or global memory outside one)."""
    named = arguments.get("repository")
    client = HostClient(scope_name(named), config) if isinstance(named, str) and named else write_scope({}, cwd, config)
    from .client import caller_session
    body = pack_body(arguments)
    if arguments.get("session_id"):
        body["session_id"] = arguments["session_id"]
    client.recall_session = session
    if session is None and not body.get("session_id"):
        client.recall_session = caller_session()
    pack = client.request("/context-pack", body)
    for data in pack_receipts(pack):
        remember_receipt(client.scope, data, ASKED_RECEIPT_WAIT)
    return pack


def pack_items(pack):
    if pack.get('schema_version') == 'memory.recall-composition/v1':
        return pack.get('recall_composition', {}).get('items', [])
    entries = (pack.get("sections") or {}).get("experiential_gotchas", {}).get("entries", [])
    found = []
    for entry in entries:
        if not isinstance(entry, dict) or not entry.get("memory_item_id"):
            continue
        receipt = next((p.get("source_ref") for p in entry.get("provenance", [])
                        if isinstance(p, dict) and p.get("source_kind") == "memory_recall_receipt_v1"), None)
        found.append(dict(entry, id=entry["memory_item_id"], recall_id=receipt))
    return found


def pack_receipts(pack):
    receipts = {}
    for item in pack_items(pack):
        if item.get("recall_id"):
            receipts.setdefault(item["recall_id"], []).append(item["id"])
    return [{"recall_id": receipt, "memory_item_ids": ids} for receipt, ids in receipts.items()]


def format_pack(pack, limit=1500, **selection):
    from context.render import render_pack
    return render_pack(pack, limit, **selection)


def format_items(found, header, limit=1500):
    # Reserve complete identity pairs before budgeting content. Never slice an
    # id or receipt at the end of a long briefing; omit whole rows instead.
    lines = [header] if header else []
    used = len(header)
    seen = set()
    for item in found:
        if isinstance(item.get("injection_text"), str):
            line = item["injection_text"]
            if line in seen:
                continue
            if used + len(line) + bool(lines) > limit:
                break
            used += len(line) + bool(lines)
            lines.append(line)
            seen.add(line)
            continue
        label = "global" if item.get("_scope") == GLOBAL else "project"
        title = item.get("title") or item.get("summary") or item.get("id") or "Memory"
        summary = item.get("summary") if item.get("summary") != title else None
        prefix = f"- [{label}] "
        identity = (f" (memory_item_id={item['id']}" +
                    (f", recall_id={item['recall_id']}" if item.get("recall_id") else "") + ")") if item.get("id") else ""
        remaining = limit - used - bool(lines) - len(prefix) - len(identity)
        if remaining < 1:
            break
        text = (title + (f": {summary}" if summary else "")).replace("\n", " ").replace("\r", " ")
        # Caveats in words, only when they change how far to rely on the
        # memory. Machine fields stay in the structured result (EX-164).
        from context.render import caveats
        notes = caveats(item)
        if notes:
            text += " [" + "; ".join(notes) + "]"
        if len(text) > remaining:
            continue  # Never present the beginning of a claim without its caveat.
        line = prefix + text + identity
        if line in seen:
            continue
        used += len(line) + bool(lines)
        lines.append(line)
        seen.add(line)
    return "\n".join(lines) if len(lines) > bool(header) else ""
