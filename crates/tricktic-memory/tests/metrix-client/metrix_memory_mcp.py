#!/usr/bin/env python3
"""Restricted stdio bridge to the hosted Metrix memory MCP.

The bridge authenticates only with the standalone ``memagent_`` capability in
``~/.config/metrix/memory-agent.json``.  It never imports the owner's client,
logs in, refreshes a session, or calls owner REST routes.  The hosted server is
authoritative; this process adds a local allow-list so crafted stdio requests
cannot exceed recall/context-pack reads, remember/correction proposals, and
usefulness feedback. Corrections share the hosted remember capability and quota.
"""

from __future__ import annotations

import json
import os
import sys
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
from metrix_memory_agent_client import (  # noqa: E402
    ALLOWED_TOOLS,
    AgentMemoryClient,
    AgentMemoryError,
    canonical_project_scope_id,
)

_client: AgentMemoryClient | None = None
CLIENT_LABEL_ENV = "METRIX_MEMORY_CLIENT_LABEL"


def client() -> AgentMemoryClient:
    global _client
    if _client is None:
        label = os.environ.get(CLIENT_LABEL_ENV, "mcp").strip() or "mcp"
        agent = os.environ.get("METRIX_MEMORY_CLIENT_AGENT") or (
            "codex" if label == "codex-mcp" else None
        )
        runtime_session = {
            "codex": "CODEX_THREAD_ID", "claude": "CLAUDE_SESSION_ID",
        }.get(agent)
        _client = AgentMemoryClient(
            client_label=label,
            agent=agent,
            session_id=os.environ.get("METRIX_MEMORY_CLIENT_SESSION")
            or (os.environ.get(runtime_session) if runtime_session else None)
            or None,
        )
    return _client


def _error_response(request_id: Any, code: int, message: str) -> dict[str, Any]:
    return {
        "jsonrpc": "2.0",
        "id": request_id,
        "error": {"code": code, "message": message},
    }


def _filter_tool_list(response: dict[str, Any]) -> dict[str, Any]:
    """Intersect a hosted tools/list response with the standalone allow-list."""
    result = response.get("result")
    if isinstance(result, dict) and isinstance(result.get("tools"), list):
        result["tools"] = [
            tool
            for tool in result["tools"]
            if isinstance(tool, dict) and tool.get("name") in ALLOWED_TOOLS
        ]
    return response


def _prepare_request(request: dict[str, Any]) -> dict[str, Any]:
    """Fill safe ambient defaults while leaving explicit scopes untouched."""
    if request.get("method") != "tools/call":
        return request
    params = request.get("params")
    if not isinstance(params, dict):
        return request
    name = params.get("name")
    arguments = params.get("arguments")
    if not isinstance(name, str) or not isinstance(arguments, dict):
        return request
    prepared = dict(request)
    prepared_params = dict(params)
    prepared_arguments = dict(arguments)
    scope = prepared_arguments.get("scope")
    if isinstance(scope, dict) and scope.get("type") == "project":
        project = canonical_project_scope_id(scope.get("id"))
        if project:
            prepared_arguments["scope"] = {**scope, "id": project}
    scopes = prepared_arguments.get("scopes")
    if isinstance(scopes, list):
        prepared_scopes = []
        for candidate in scopes:
            if isinstance(candidate, dict) and candidate.get("type") == "project":
                project = canonical_project_scope_id(candidate.get("id"))
                if project:
                    candidate = {**candidate, "id": project}
            prepared_scopes.append(candidate)
        prepared_arguments["scopes"] = prepared_scopes
    if name == "context_pack" and isinstance(prepared_arguments.get("repository"), str):
        project = canonical_project_scope_id(prepared_arguments["repository"])
        if project:
            prepared_arguments["repository"] = project
    if name == "recall" and "scope" not in prepared_arguments and "scopes" not in prepared_arguments:
        prepared_arguments["scopes"] = client().config.concrete_scopes()
        prepared_arguments.setdefault(
            "allowed_sensitivities",
            list(client().config.allowed_sensitivities),
        )
        prepared_arguments.setdefault("budget", {"max_items": 4, "max_chars": 1_500})
    elif name == "remember":
        prepared_arguments.setdefault("kind", "note")
        prepared_arguments.setdefault("scope", client().config.default_remember_scope())
        prepared_arguments.setdefault(
            "sensitivity", client().config.default_sensitivity()
        )
        prepared_arguments.setdefault(
            "sources",
            [
                {
                    "type": "memory_mcp",
                    "id": client().config.token_id or "standalone-agent",
                    "evidence_note": "Proposed by the standalone memory capability.",
                }
            ],
        )
    prepared_params["arguments"] = prepared_arguments
    prepared["params"] = prepared_params
    return prepared


def handle(request: dict[str, Any]) -> dict[str, Any] | None:
    request_id = request.get("id") if isinstance(request, dict) else None
    try:
        response = client().forward_rpc(_prepare_request(request))
    except AgentMemoryError as exc:
        return _error_response(request_id, -32001, str(exc))
    if response is None:
        return None
    response.setdefault("jsonrpc", "2.0")
    response.setdefault("id", request_id)
    if request.get("method") == "tools/list":
        response = _filter_tool_list(response)
    return response


def main() -> int:
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            request = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(request, dict):
            continue
        response = handle(request)
        # JSON-RPC notifications have no response, including error responses.
        if request.get("id") is None or response is None:
            continue
        sys.stdout.write(json.dumps(response) + "\n")
        sys.stdout.flush()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
