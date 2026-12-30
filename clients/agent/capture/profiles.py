"""Private per-binding profiles; authenticated identity precedes composition."""
import os
from pathlib import Path
import time
import uuid
from .transport import ClientError, safe_error

CONTRACT = "tricktic.memory.client-recall.v2"
IDENTITY = ("tenant_id", "installation_id", "authority_id", "authority_epoch", "upstream_owner_id")


def profiles(root):
    values = root.get("profiles")
    if root.get("version") != 2 or not isinstance(values, dict) or not 1 <= len(values) <= 32:
        raise ClientError("unsupported_client")
    for binding, config in values.items():
        if str(uuid.UUID(binding)) != binding or not isinstance(config, dict) or config.get("version") != 1 or config.get("binding_id") != binding:
            raise ClientError("invalid_profile")
    legacy = root.get("legacy_binding")
    if legacy is not None:
        uuid.UUID(legacy)
    return values


def metadata(client):
    view = client.request("/binding")
    scope = view.get("scope", {})
    caps = client.request("/controls/capabilities")
    fence = caps.get("fence")
    if view.get("expires_at", 0) <= time.time() or caps.get("expires_at", 0) <= time.time():
        raise ClientError("credential_expired")
    if (scope.get("binding_id") != client.config["binding_id"] or scope.get("actor_kind") != "agent"
            or any(scope.get(k) in (None, "") for k in IDENTITY)
            or caps.get("scope") != scope or not isinstance(fence, dict)
            or set(fence) != {"policy_epochs", "permission_revision", "deletion_watermark", "mode", "paused"}):
        raise ClientError("profile_authority_denied")
    client.profile_scope, client.profile_fence = scope, fence
    client.epochs = fence["policy_epochs"]
    return scope


# A grant that lapsed or was withdrawn. Identity or shape mismatches stay fatal.
UNUSABLE = frozenset({"credential_expired", "capability_denied", "policy_denied"})


def select(root, path, cwd, factory):
    from .collector import workspace
    candidates, globals_, degraded = [], [], []
    values = profiles(root)
    for config in values.values():
        client = factory(config)
        client.config_path = path
        client.profile_root = root
        # A caller-provided cwd can select only an independently attested root.
        try:
            entry = workspace(config, cwd)
            matched = True
        except (ClientError, OSError):
            matched = False
        # Profiles for unrelated attested workspaces need no network contact.
        if not matched and config.get("workspaces"):
            continue
        if matched:
            scope = metadata(client)
        else:
            # An unusable account-wide profile loses only its own leg; it must not
            # take attested project selection, policy or composition with it.
            try:
                if config.get("expires_at") is not None and config["expires_at"] <= time.time():
                    raise ClientError("credential_expired")
                scope = metadata(client)
            except ClientError as exc:
                if exc.reason not in UNUSABLE:
                    raise
                degraded.append({"binding_id": config["binding_id"], "reason": exc.reason})
                continue
        if scope.get("scope_type") == "global_user":
            if scope.get("repository_id") is not None or (not scope.get("read_only") and "memory.mark_useful" not in scope.get("capabilities", [])) or scope.get("upstream_project_id") != scope.get("upstream_owner_id") or config.get("workspaces"):
                raise ClientError("profile_authority_denied")
            globals_.append(client)
        elif matched and scope.get("scope_type") == "project" and scope.get("repository_id"):
            if entry.get("repository_id") != scope["repository_id"]:
                raise ClientError("profile_authority_denied")
            candidates.append(client)
    if len(candidates) > 1 or len(globals_) > 1:
        raise ClientError("unverified_workspace")
    if not candidates and not globals_:
        raise ClientError(degraded[0]["reason"] if degraded else "unverified_workspace")
    if not candidates:
        # Outside an attested project only the separately authorized global
        # recall profile is usable; this never establishes a capture workspace.
        globals_[0].degraded_profiles = degraded
        return globals_[0], []
    selected = candidates[0]
    selected.degraded_profiles = degraded
    for global_client in globals_:
        if (selected.base != global_client.base or any(selected.profile_scope[k] != global_client.profile_scope[k] for k in IDENTITY)):
            raise ClientError("profile_authority_denied")
    return selected, globals_


def state_root(client):
    base = Path(os.environ.get("REMOTE_SESSION_MEMORY_STATE", str(Path.home()/".local/state/remote-session/memory-capture")))
    root = getattr(client, "profile_root", None)
    if root is None or root.get("legacy_binding") == client.config["binding_id"]:
        return base
    return base.with_name(base.name + "-profiles") / str(uuid.UUID(client.config["binding_id"]))


def scope_budget(budget, index, count, prefer_project):
    """Split totals across scopes; implicit project lookups reserve five of eight items."""
    result = dict(budget)
    for field in ("max_items", "max_chars", "max_tokens"):
        if field in budget:
            share, extra = divmod(budget[field], count)
            result[field] = share + int(index < extra)
    if prefer_project:
        result["max_items"] = (5, 3)[index]
    return result


def recall(client, arguments):
    legs = [client] + client.global_profiles
    filters = ([arguments["scope"]] if arguments.get("scope") is not None else []) + arguments.get("scopes", [])
    if filters:
        known = [{"type": leg.profile_scope["scope_type"], "id": leg.profile_scope["upstream_project_id"]} for leg in legs]
        if any(value not in known for value in filters):
            raise ClientError("scope_denied")
        legs = [leg for leg, value in zip(legs, known) if value in filters]
    budget = dict(arguments.get("budget", {}))
    if not arguments.get("automatic"):
        budget.setdefault("max_items", 8)
    budget.setdefault("max_chars", 40000 if budget.get("max_tokens") is not None else 8000)
    for field in ("max_items", "max_chars", "max_tokens"):
        if field in budget and (type(budget[field]) is not int or budget[field] < len(legs)):
            raise ClientError("aggregate_budget_too_small")
    prefer_project = (not filters and "budget" not in arguments and not arguments.get("automatic")
                      and len(legs) == 2 and legs[0].profile_scope["scope_type"] == "project"
                      and legs[1].profile_scope["scope_type"] == "global_user")
    results, content, received = [], [], []
    event = begin_event(legs[0], arguments, len(legs)) if legs else None
    pinned = [(leg.profile_scope, leg.profile_fence) for leg in legs]
    # Each leg independently reauthenticates and preserves its exact receipt and
    # snapshot. No combined event ID, reranker score or scope is invented.
    for index, leg in enumerate(legs):
        old_scope, old_fence = leg.profile_scope, leg.profile_fence
        if metadata(leg) != old_scope or leg.profile_fence != old_fence:
            raise ClientError("profile_fence_changed")
        args = dict(arguments)
        if not arguments.get("automatic") and leg.profile_scope["scope_type"] == "global_user" and client.profile_scope["scope_type"] == "project":
            args.setdefault("project_context", client.profile_scope["upstream_project_id"])
        if event:
            args["composition"] = event
        args["budget"] = scope_budget(budget, index, len(legs), prefer_project)
        if filters:
            args.pop("scopes", None)
            args["scope"] = {"type": leg.profile_scope["scope_type"], "id": leg.profile_scope["upstream_project_id"]}
        if leg is not client:
            for key in ("workspace_id", "observation_id"):
                args.pop(key, None)
        reply = leg._rpc("recall", args, True)
        if reply.get("error"):
            # A valid RPC failure is not a malformed response. Preserve only
            # allowlisted codes, never upstream messages or a partial result.
            error = reply["error"]
            details = error.get("data") if isinstance(error, dict) else None
            code = details.get("code") if isinstance(details, dict) else None
            raise ClientError(safe_error(code))
        result = reply.get("result", {})
        payload = result.get("structuredContent", {})
        data = payload.get("recall", {})
        if result.get("isError") or not data.get("recall_id") or not isinstance(result.get("content"), list):
            raise ClientError("invalid_response")
        # Recheck after retrieval before publishing any leg (revocation/fence
        # changes abort the aggregate, including already fetched global data).
        if metadata(leg) != old_scope or leg.profile_fence != old_fence:
            raise ClientError("profile_fence_changed")
        received.append((leg, data))
        results.append({"binding_id": leg.config["binding_id"], "scope": leg.profile_scope,
                        "fence": leg.profile_fence, "result": result})
        content.extend(result["content"])
    for leg, (scope, fence) in zip(legs, pinned):
        if metadata(leg) != scope or leg.profile_fence != fence:
            raise ClientError("profile_fence_changed")
    for leg, data in received:
        remember_receipt(leg, data)
    reply = {"jsonrpc": "2.0", "id": 1, "result": {"content": content,
            "structuredContent": {"contract": CONTRACT, "results": results}}}
    if arguments.get("automatic"):
        pending_output(legs[0], event, reply)
    return reply


def remember_receipt(client, data):
    from .state import State
    state = State(state_root(client))
    try:
        with state.locked():
            state.db.execute("CREATE TABLE IF NOT EXISTS recall_routes (receipt TEXT PRIMARY KEY, credential TEXT NOT NULL, items TEXT NOT NULL, created REAL NOT NULL)")
            import json
            receipt = str(uuid.UUID(data["recall_id"]))
            items = data.get("memory_item_ids", [])
            for key in ("rules_brief", "project_rulebook"):
                if isinstance(data.get(key), dict) and isinstance(items, list):
                    items = items + [i["id"] for i in data[key].get("items", []) if isinstance(i, dict) and "id" in i]
            if not isinstance(items, list) or len(items) > 1000 or not all(isinstance(v, str) and len(v) <= 256 for v in items):
                raise ClientError("invalid_response")
            state.db.execute("INSERT OR REPLACE INTO recall_routes VALUES(?,?,?,?)", (receipt, client.config["credential_id"], json.dumps(items), time.time()))
    finally:
        state.close()


def feedback(client, arguments, read_only):
    from .state import State
    import json
    receipt = arguments.get("recall_id")
    if not receipt:
        raise ClientError("recall_receipt_required")
    uuid.UUID(receipt)
    matches = []
    for leg in [client] + client.global_profiles:
        state = State(state_root(leg))
        try:
            with state.locked():
                exists = state.db.execute("SELECT name FROM sqlite_master WHERE type='table' AND name='recall_routes'").fetchone()
                row = state.db.execute("SELECT credential,items FROM recall_routes WHERE receipt=?", (receipt,)).fetchone() if exists else None
                if row and arguments.get("memory_item_id") in json.loads(row[1]):
                    matches.append(leg)
        finally:
            state.close()
    if len(matches) != 1:
        raise ClientError("recall_receipt_denied")
    leg = matches[0]
    # Credential rotation is not a change of receipt ownership. This private
    # binding-local route is only a routing hint; the service checks binding,
    # actor, item/revision, learning policy and revocation with today's grant.
    leg.assert_current()
    metadata(leg)
    # No project/owner retry: only an explicit feedback capability on this
    # delivery's own global grant can authorize its vote.
    return leg._rpc("memory.mark_useful", arguments, read_only)

# Optional v1 measurement. Tickets never select a scope or carry memory content.
# Output acknowledgement is queued only after every independently authorized leg
# completes. Hook emit flushes stdout before acknowledging; selection alone does
# not prove that the client wrote context. This does not prove model consumption.
import contextvars
_OUTPUT = contextvars.ContextVar('memory_output', default=())


class OutputEvent(dict):
    """Only event_id and ticket travel on recall requests."""
    item_output = False


def begin_event(client, arguments, count):
    if count not in (1, 2):
        return None
    from native_evidence import request, composition, diagnostic
    event_id = arguments.get('automatic_event_id') or str(uuid.uuid4())
    request(event_id, arguments.get('query_source'), count)
    try:
        result = client.request('/recall-events', {
            'action': 'begin', 'event_id': event_id,
            'automatic': bool(arguments.get('automatic')), 'expected_legs': count,
            **({'standing_only': True} if arguments.get('standing_only') is True else {}),
            'diagnostic': arguments.get('query_source') == 'diagnostic' or diagnostic()})
    except ClientError as exc:
        if exc.status in (404, 501) or exc.reason in ('unsupported', 'not_found'):
            return None  # Explicit legacy compatibility, no invented attribution.
        raise
    if result.get('contract') != 'memory.recall-event/v1':
        return None
    event = OutputEvent(event_id=str(uuid.UUID(result['event_id'])), ticket=str(uuid.UUID(result['ticket'])))
    event.item_output = result.get('item_output') is True
    event.rule_output = result.get("rule_output") is True
    composition(event)
    return event


def pending_output(client, event, reply):
    if event is None:
        return
    if getattr(event, "item_output", False):
        _OUTPUT.set(_OUTPUT.get() + ((client, event, reply),))
        return
    from host.memory import items
    selected = items(reply)
    # The automatic server's complete injection rows are the supported evidence.
    # Older text-only replies and truncated/omitted rows stay unacknowledged.
    rows = [item.get('injection_text') for item in selected]
    _OUTPUT.set(_OUTPUT.get() + ((client, event, rows),))


def acknowledge_output(text, fitted=None):
    pending = _OUTPUT.get()
    _OUTPUT.set(())
    for client, event, rows in pending:
        body = dict(event, action='acknowledge_output')
        if getattr(event, "item_output", False):
            from .output import appearances
            try:
                body['outputs'] = appearances(rows, text)
                if getattr(event, "rule_output", False) and fitted is not None:
                    before = appearances(rows, fitted) if fitted != text else body['outputs']
                    for leg, original in zip(body['outputs'], before):
                        leg["before_presentation"] = [ref for ref in original["emitted"]
                                                      if ref["section"] in ("theme", "rulebook")]
            except (KeyError, ValueError, TypeError, IndexError, AttributeError):
                continue  # Unsupported structure is not proof of an empty result.
            rows = [item for leg in body['outputs'] for item in leg['emitted']]
        elif any(not isinstance(row, str) or not row or row not in text for row in rows):
            continue
        from native_evidence import output
        try:
            client.request('/recall-events', body)
        except (ClientError, OSError, ValueError):
            output(event, rows, False)  # Output already emitted; ack remains unknown.
        else:
            output(event, rows, True)


def reset_output():
    _OUTPUT.set(())
