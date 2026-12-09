#!/usr/bin/env python3
"""Capability-token client for a standalone agent's hosted memory MCP.

This module is deliberately separate from :mod:`metrix_memory_client`, the
human owner's administrative client.  It reads one narrowly-scoped capability
token from ``~/.config/metrix/memory-agent.json`` and can only POST JSON-RPC to
the hosted memory MCP endpoint.  It has no login, refresh-token, owner-env, or
owner-session fallback.

The containing Unix account remains a trust boundary: another process running
as the same UID can read any file that UID can read.  Use a separate Unix
account/container when the agent must be isolated from the owner's files.
"""

from __future__ import annotations

import errno
import json
import os
import stat
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

DEFAULT_API_URL = "http://localhost:8080"
DEFAULT_CONFIG_PATH = Path.home() / ".config" / "metrix" / "memory-agent.json"
MCP_PATH = "/api/v1/memory/mcp"
TOKEN_PREFIX = "memagent_"
CLIENT_LABELS = frozenset({"hook", "mcp", "codex-mcp", "standalone-agent"})
HOOK_RECALL_BUDGET_SECONDS = 12.0
HOOK_RECALL_MAX_ATTEMPTS = 2
HOOK_RECALL_REQUEST_TIMEOUT_SECONDS = (
    HOOK_RECALL_BUDGET_SECONDS / HOOK_RECALL_MAX_ATTEMPTS
)
RETRYABLE_HTTP_STATUS_CODES = frozenset({408, 425, 429, 500, 502, 503, 504})
INTERNAL_EXECUTION_ENV = "METRIX_INTERNAL_EXECUTION"


def internal_execution() -> bool:
    """True inside an internal Metrix model execution (EXUSE-35).

    Such sessions are not memory clients; any recall they still make is sent
    with X-Metrix-Memory-Internal so the hub keeps it out of usefulness
    labelling, the judge queue, demotion, and the shadow experiment.
    """
    return os.environ.get(INTERNAL_EXECUTION_ENV) == "1"

# These are the only hosted tool calls a standalone agent may make.  Keep this
# defense-in-depth list narrower than the owner's memory administration surface.
ALLOWED_TOOLS = frozenset(
    {"recall", "context_pack", "remember", "correct", "memory.mark_useful"}
)
# Discovery may advertise delegated promotion workflows. Recognizing them is
# not permission to expose or call them through the standalone agent bridge.
HOSTED_TOOLS = ALLOWED_TOOLS | frozenset(
    {"memory.request_promotion", "memory.promotion_status", "memory.execute_promotion"}
)
ALLOWED_METHODS = frozenset(
    {
        "initialize",
        "notifications/initialized",
        "notifications/cancelled",
        "tools/list",
        "tools/call",
    }
)


def canonical_project_scope_id(value: str | None) -> str | None:
    """Canonical repo-name scope; Git-aware callers should pass origin first."""
    normalized = (value or "").strip().replace("\\", "/").rstrip("/")
    candidate = normalized.rsplit("/", 1)[-1].strip().lower()
    if candidate.endswith(".git"):
        candidate = candidate[:-4].strip()
    if (
        not candidate
        or candidate in {".", ".."}
        or candidate.endswith(":")
        or len(candidate) > 200
        or "/" in candidate
        or "\\" in candidate
        or "\x00" in candidate
    ):
        return None
    return candidate


def detect_project_scope(cwd: str | None = None) -> str | None:
    """Return a stable repository name across clones and git worktrees.

    The checkout directory is not a project identity: task worktrees commonly
    use names such as ``metrix-some-task``. Prefer the configured origin, then
    the shared git directory, and only then the checkout root.
    """
    # The worker's synthetic fleet canary may outlive the checkout from which
    # its service launcher was generated.  Only that explicitly marked process
    # may carry the already-validated project identity independently of cwd;
    # normal hooks continue deriving scope from the repository itself.
    if os.environ.get("METRIX_MEMORY_FLEET_CANARY") == "1":
        project = canonical_project_scope_id(
            os.environ.get("METRIX_MEMORY_FLEET_CANARY_PROJECT")
        )
        if (
            project is not None
            and len(project) <= 128
            and all(ch.isascii() and (ch.isalnum() or ch in "-_.") for ch in project)
        ):
            return project

    wd = cwd or os.getcwd()

    def _git(*args: str) -> str | None:
        try:
            result = subprocess.run(
                ["git", *args],
                cwd=wd,
                capture_output=True,
                text=True,
                timeout=3,
                check=False,
            )
        except (OSError, subprocess.SubprocessError):
            return None
        return (
            result.stdout.strip()
            if result.returncode == 0 and result.stdout.strip()
            else None
        )

    remote = _git("config", "--get", "remote.origin.url")
    if remote:
        candidate = canonical_project_scope_id(remote)
        if candidate:
            return candidate
    common = _git("rev-parse", "--git-common-dir")
    if common:
        path = Path(common if os.path.isabs(common) else os.path.join(wd, common))
        if path.name == ".git":
            candidate = canonical_project_scope_id(path.parent.name)
            if candidate:
                return candidate
    top = _git("rev-parse", "--show-toplevel")
    return canonical_project_scope_id(Path(top).name) if top else None


class AgentMemoryError(RuntimeError):
    """Safe agent-client error; messages never contain credential material."""


class AgentMemoryTransportError(AgentMemoryError):
    """Transport failure with a bounded, credential-free diagnostic code."""

    def __init__(self, message: str, reason: str):
        super().__init__(message)
        self.reason = reason


def memory_failure_reason(exc: Exception) -> str:
    if isinstance(exc, AgentMemoryTransportError):
        return exc.reason
    cause = exc.reason if isinstance(exc, urllib.error.URLError) else exc
    if isinstance(cause, TimeoutError) or (
        isinstance(cause, OSError) and cause.errno == errno.ETIMEDOUT
    ):
        return "timeout"
    if isinstance(exc, (urllib.error.URLError, OSError)):
        return "unreachable"
    if isinstance(exc, AgentMemoryConfigError):
        return "configuration"
    return "client_error"


class AgentMemoryConfigError(AgentMemoryError):
    """The dedicated agent capability-token config is absent or unsafe."""


def _validate_api_url(value: Any) -> str:
    if not isinstance(value, str) or not value.strip():
        raise AgentMemoryConfigError("memory-agent config requires api_url")
    url = value.strip().rstrip("/")
    parsed = urllib.parse.urlsplit(url)
    if (
        parsed.scheme not in {"http", "https"}
        or not parsed.netloc
        or parsed.username is not None
        or parsed.password is not None
        or parsed.query
        or parsed.fragment
        or parsed.path not in {"", "/"}
    ):
        raise AgentMemoryConfigError(
            "memory-agent api_url must be an http(s) origin without credentials"
        )
    return url


def _validate_token(value: Any) -> str:
    if not isinstance(value, str) or not value.startswith(TOKEN_PREFIX):
        raise AgentMemoryConfigError(
            "memory-agent config requires a standalone memagent_ capability token"
        )
    if len(value) < len(TOKEN_PREFIX) + 20 or any(ch.isspace() for ch in value):
        raise AgentMemoryConfigError("memory-agent capability token is malformed")
    return value


def _validate_token_id(value: Any) -> str | None:
    if value is None:
        return None
    if not isinstance(value, str) or not value.startswith("memagtok_"):
        raise AgentMemoryConfigError("memory-agent token_id is malformed")
    return value


def _validate_scope_grants(value: Any) -> tuple[dict[str, str], ...]:
    if not isinstance(value, list) or not value:
        raise AgentMemoryConfigError("memory-agent config requires allowed_scopes")
    normalized: list[dict[str, str]] = []
    for grant in value:
        if not isinstance(grant, dict):
            raise AgentMemoryConfigError("memory-agent allowed_scopes is malformed")
        scope_type = grant.get("type")
        scope_id = grant.get("id")
        if scope_type == "global_user" and scope_id in {"self", "me"}:
            candidate = {"type": "global_user", "id": "self"}
        elif scope_type == "project" and isinstance(scope_id, str):
            project = canonical_project_scope_id(scope_id)
            if project is None:
                raise AgentMemoryConfigError("memory-agent allowed_scopes is malformed")
            candidate = {"type": "project", "id": project}
        else:
            raise AgentMemoryConfigError("memory-agent allowed_scopes is malformed")
        if candidate not in normalized:
            normalized.append(candidate)
    return tuple(normalized)


def _validate_sensitivity_grants(value: Any) -> tuple[str, ...]:
    if not isinstance(value, list) or not value:
        raise AgentMemoryConfigError("memory-agent config requires allowed_sensitivities")
    normalized: list[str] = []
    for sensitivity in value:
        if sensitivity not in {"normal", "internal"}:
            raise AgentMemoryConfigError(
                "memory-agent allowed_sensitivities is malformed"
            )
        if sensitivity not in normalized:
            normalized.append(sensitivity)
    return tuple(normalized)


@dataclass(frozen=True)
class AgentMemoryConfig:
    api_url: str
    token: str = field(repr=False)
    token_id: str | None = None
    allowed_scopes: tuple[dict[str, str], ...] = field(
        default_factory=lambda: ({"type": "global_user", "id": "self"},)
    )
    allowed_sensitivities: tuple[str, ...] = ("normal", "internal")
    config_path: Path = field(default=DEFAULT_CONFIG_PATH, repr=False)

    def __post_init__(self) -> None:
        object.__setattr__(self, "api_url", _validate_api_url(self.api_url))
        object.__setattr__(self, "token", _validate_token(self.token))
        object.__setattr__(self, "token_id", _validate_token_id(self.token_id))
        object.__setattr__(
            self, "allowed_scopes", _validate_scope_grants(list(self.allowed_scopes))
        )
        object.__setattr__(
            self,
            "allowed_sensitivities",
            _validate_sensitivity_grants(list(self.allowed_sensitivities)),
        )
        object.__setattr__(self, "config_path", Path(self.config_path))

    @classmethod
    def load(cls, config_path: Path | None = None) -> "AgentMemoryConfig":
        """Load the dedicated config, rejecting aliases and permissive modes.

        ``config_path`` exists for owner bootstrap code and tests.  Normal agent
        operation supplies no argument and therefore reads exactly the fixed
        per-user ``memory-agent.json`` location.
        """
        path = config_path or DEFAULT_CONFIG_PATH
        fd = -1
        try:
            flags = os.O_RDONLY | getattr(os, "O_CLOEXEC", 0) | getattr(
                os, "O_NOFOLLOW", 0
            )
            fd = os.open(path, flags)
        except FileNotFoundError:
            raise AgentMemoryConfigError(
                "standalone memory is not bootstrapped; an owner must run "
                "`metrix-mem agent-token-bootstrap`"
            ) from None
        except OSError:
            raise AgentMemoryConfigError("cannot inspect memory-agent config") from None

        try:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode):
                raise AgentMemoryConfigError("memory-agent config must be a regular file")
            if hasattr(os, "getuid") and info.st_uid != os.getuid():
                raise AgentMemoryConfigError("memory-agent config must be owned by this user")
            if stat.S_IMODE(info.st_mode) != 0o600:
                raise AgentMemoryConfigError("memory-agent config permissions must be 0600")
            with os.fdopen(fd, "r", encoding="utf-8") as handle:
                fd = -1
                raw = json.load(handle)
        except AgentMemoryConfigError:
            raise
        except (OSError, UnicodeError, json.JSONDecodeError):
            raise AgentMemoryConfigError("memory-agent config is not valid JSON") from None
        finally:
            if fd >= 0:
                os.close(fd)
        if not isinstance(raw, dict):
            raise AgentMemoryConfigError("memory-agent config must be a JSON object")
        forbidden = {
            "owner_env_file",
            "owner_username",
            "owner_password",
            "session_token",
            "refresh_token",
        }.intersection(raw)
        if forbidden:
            raise AgentMemoryConfigError(
                "owner/session credentials are forbidden in memory-agent config"
            )
        return cls(
            api_url=_validate_api_url(raw.get("api_url")),
            token=_validate_token(raw.get("token")),
            token_id=_validate_token_id(raw.get("token_id")),
            allowed_scopes=_validate_scope_grants(raw.get("allowed_scopes")),
            allowed_sensitivities=_validate_sensitivity_grants(
                raw.get("allowed_sensitivities")
            ),
            config_path=path,
        )

    @classmethod
    def write_bootstrap(
        cls,
        *,
        api_url: str,
        token: str,
        token_id: str,
        allowed_scopes: list[dict[str, str]],
        allowed_sensitivities: list[str],
        config_path: Path | None = None,
    ) -> "AgentMemoryConfig":
        """Atomically persist a token returned by an explicit owner action."""
        config = cls(
            api_url=_validate_api_url(api_url),
            token=_validate_token(token),
            token_id=_validate_token_id(token_id),
            allowed_scopes=_validate_scope_grants(allowed_scopes),
            allowed_sensitivities=_validate_sensitivity_grants(allowed_sensitivities),
            config_path=config_path or DEFAULT_CONFIG_PATH,
        )
        if config.token_id is None:  # narrowed by validation, kept explicit
            raise AgentMemoryConfigError("memory-agent token_id is required")
        path = config.config_path
        path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        os.chmod(path.parent, 0o700)
        payload = {
            "api_url": config.api_url,
            "token": config.token,
            "token_id": config.token_id,
            "allowed_scopes": list(config.allowed_scopes),
            "allowed_sensitivities": list(config.allowed_sensitivities),
        }
        tmp = path.with_name(f".{path.name}.tmp-{os.getpid()}")
        try:
            fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            with os.fdopen(fd, "w", encoding="utf-8") as handle:
                json.dump(payload, handle, indent=2)
                handle.write("\n")
            os.chmod(tmp, 0o600)
            os.replace(tmp, path)
            os.chmod(path, 0o600)
        finally:
            try:
                tmp.unlink()
            except FileNotFoundError:
                pass
        return config

    def concrete_scopes(self, cwd: str | None = None) -> list[dict[str, str]]:
        project = detect_project_scope(cwd)
        scopes: list[dict[str, str]] = []
        for grant in self.allowed_scopes:
            if grant["type"] == "global_user":
                candidate = {"type": "global_user", "id": "self"}
            elif grant["id"] == "*":
                if not project:
                    continue
                candidate = {"type": "project", "id": project}
            else:
                if not project or grant["id"] != project:
                    continue
                candidate = dict(grant)
            if candidate not in scopes:
                scopes.append(candidate)
        if not scopes:
            raise AgentMemoryConfigError(
                "no granted memory scope applies to the current workspace"
            )
        return scopes

    def default_remember_scope(self, cwd: str | None = None) -> dict[str, str]:
        scopes = self.concrete_scopes(cwd)
        project = detect_project_scope(cwd)
        if project:
            for scope in scopes:
                if scope == {"type": "project", "id": project}:
                    return scope
        for scope in scopes:
            if scope["type"] == "global_user":
                return scope
        return scopes[0]

    def default_sensitivity(self) -> str:
        return "internal" if "internal" in self.allowed_sensitivities else "normal"


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    """Never forward a bearer through an HTTP redirect."""

    def redirect_request(self, request, fp, code, msg, headers, newurl):
        return None


class AgentMemoryClient:
    """Fail-closed JSON-RPC transport for the hosted memory MCP.

    ``timeout`` is a per-request timeout. Read-only recall may opt into one
    retry; mutating tools and raw MCP forwarding remain single-attempt.
    """

    def __init__(
        self,
        config: AgentMemoryConfig | None = None,
        *,
        timeout: float = 30.0,
        opener: Any | None = None,
        client_label: str = "mcp",
        agent: str | None = None,
        session_id: str | None = None,
        max_recall_attempts: int = 1,
    ):
        if client_label not in CLIENT_LABELS:
            raise AgentMemoryConfigError("memory client label is not permitted")
        if agent is not None and agent not in ("claude", "codex", "muse"):
            raise AgentMemoryConfigError("memory client agent is not permitted")
        if session_id is not None and (
            not isinstance(session_id, str)
            or not session_id
            or len(session_id) > 160
            or any(ord(ch) < 0x20 or ord(ch) > 0x7E for ch in session_id)
        ):
            raise AgentMemoryConfigError("memory client session id is malformed")
        if (
            isinstance(timeout, bool)
            or not isinstance(timeout, (int, float))
            or timeout <= 0
        ):
            raise AgentMemoryConfigError("memory client timeout must be positive")
        if (
            isinstance(max_recall_attempts, bool)
            or not isinstance(max_recall_attempts, int)
            or max_recall_attempts not in {1, 2}
        ):
            raise AgentMemoryConfigError(
                "memory recall attempts must be one or two"
            )
        self.config = config or AgentMemoryConfig.load()
        self.timeout = float(timeout)
        self.max_recall_attempts = max_recall_attempts
        self.client_label = client_label
        self.agent = agent
        self.session_id = session_id
        self.query_source: str | None = None
        # Content-free metadata from the most recent recall. Hooks persist this
        # beside their ok-rate so degraded-but-successful injections remain
        # observable without recording the query or recalled memory.
        self.last_recall_metadata: dict[str, Any] = {}
        # Ignore ambient proxy variables and reject redirects. The token must
        # reach only the exact origin deliberately written by the owner.
        self._opener = opener or urllib.request.build_opener(
            urllib.request.ProxyHandler({}), _NoRedirect()
        )

    @property
    def endpoint(self) -> str:
        return f"{self.config.api_url}{MCP_PATH}"

    def forward_rpc(
        self,
        message: dict[str, Any],
        *,
        max_attempts: int = 1,
    ) -> dict[str, Any] | None:
        if not isinstance(message, dict):
            raise AgentMemoryError("MCP request must be a JSON object")
        method = message.get("method")
        if not isinstance(method, str):
            raise AgentMemoryError("MCP request method must be a string")
        if method not in ALLOWED_METHODS:
            raise AgentMemoryError("standalone memory capability denies this MCP method")
        if method == "tools/call":
            params = message.get("params")
            name = params.get("name") if isinstance(params, dict) else None
            if not isinstance(name, str):
                raise AgentMemoryError("MCP tool name must be a string")
            if name not in ALLOWED_TOOLS:
                raise AgentMemoryError("standalone memory capability denies this tool")
        if (
            isinstance(max_attempts, bool)
            or not isinstance(max_attempts, int)
            or max_attempts not in {1, 2}
        ):
            raise AgentMemoryError("memory transport attempts must be one or two")

        data = json.dumps(message, separators=(",", ":")).encode("utf-8")
        request = urllib.request.Request(self.endpoint, data=data, method="POST")
        request.add_header("Content-Type", "application/json")
        request.add_header("Accept", "application/json")
        request.add_header("Cache-Control", "no-store")
        request.add_header("Authorization", f"Bearer {self.config.token}")
        request.add_header("X-Metrix-Memory-Client", self.client_label)
        if self.agent is not None:
            request.add_header("X-Metrix-Memory-Agent", self.agent)
        if self.session_id:
            request.add_header("X-Metrix-Memory-Session", self.session_id)
        if self.query_source in {"fixed", "board_unit", "first_prompt", "git_branch", "cwd_repo", "fleet_canary"}:
            request.add_header("X-Metrix-Memory-Query-Source", self.query_source)
        if internal_execution():
            request.add_header("X-Metrix-Memory-Internal", "1")
        for attempt in range(max_attempts):
            try:
                with self._opener.open(request, timeout=self.timeout) as response:
                    body = response.read().decode("utf-8")
                break
            except urllib.error.HTTPError as exc:
                if exc.code == 401:
                    raise AgentMemoryTransportError(
                        "standalone memory capability was rejected or expired; "
                        "ask the owner to rotate it", "http_401"
                    ) from None
                if (
                    exc.code in RETRYABLE_HTTP_STATUS_CODES
                    and attempt + 1 < max_attempts
                ):
                    continue
                raise AgentMemoryTransportError(
                    f"hosted memory MCP request failed with HTTP {exc.code}",
                    f"http_{exc.code}"
                ) from None
            except (urllib.error.URLError, OSError) as exc:
                if attempt + 1 < max_attempts:
                    continue
                raise AgentMemoryTransportError(
                    "hosted memory MCP is unavailable", memory_failure_reason(exc)
                ) from None

        if not body.strip():
            return None
        try:
            parsed = json.loads(body)
        except json.JSONDecodeError:
            raise AgentMemoryError("hosted memory MCP returned invalid JSON") from None
        if not isinstance(parsed, dict):
            raise AgentMemoryError("hosted memory MCP returned an invalid response")
        return parsed

    def call_tool(
        self,
        name: str,
        arguments: dict[str, Any],
        *,
        max_attempts: int = 1,
    ) -> dict[str, Any]:
        """Call one permitted hosted tool and return its structured payload."""
        if name not in ALLOWED_TOOLS:
            raise AgentMemoryError("standalone memory capability denies this tool")
        response = self.forward_rpc(
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": name, "arguments": arguments},
            },
            max_attempts=max_attempts,
        )
        if not isinstance(response, dict):
            raise AgentMemoryError("hosted memory MCP returned no response")
        if isinstance(response.get("error"), dict):
            raise AgentMemoryError("hosted memory MCP rejected the tool call")
        result = response.get("result")
        structured = result.get("structuredContent") if isinstance(result, dict) else None
        if not isinstance(structured, dict):
            raise AgentMemoryError("hosted memory MCP omitted structured tool output")
        return structured

    def recall(
        self,
        query: str,
        *,
        cwd: str | None = None,
        limit: int = 4,
        max_chars: int = 1_500,
        include_content: bool = False,
        as_of: str | None = None,
        latency_profile: str | None = None,
    ) -> tuple[list[dict[str, Any]], str | None]:
        # Recall goes straight to tools/call: hooks pay one HTTP round trip on
        # the healthy path, with at most one retry for transport unavailability.
        arguments: dict[str, Any] = {
            "query": query,
            "scopes": self.config.concrete_scopes(cwd),
            "budget": {
                "max_items": max(1, min(int(limit), 20)),
                "max_chars": max(128, min(int(max_chars), 8_000)),
            },
            "allowed_sensitivities": list(self.config.allowed_sensitivities),
            "include_content": bool(include_content),
        }
        if as_of:
            arguments["as_of"] = as_of
        if latency_profile is not None:
            if latency_profile != "hook_pretool" or as_of:
                raise AgentMemoryConfigError("unsupported recall latency profile")
            arguments["latency_profile"] = latency_profile
        payload = self.call_tool(
            "recall",
            arguments,
            max_attempts=self.max_recall_attempts,
        )
        recall = payload.get("recall")
        self.last_recall_metadata = {}
        if isinstance(recall, dict):
            stage_timings = {}
            response_metadata = payload.get("metadata")
            raw_timings = (
                response_metadata.get("stage_timings_ms")
                if isinstance(response_metadata, dict)
                else None
            )
            if isinstance(raw_timings, dict):
                for field in (
                    "authentication_ms",
                    "usage_window_ms",
                    "threshold_ms",
                    "embedding_ms",
                    "semantic_candidates_ms",
                    "lexical_candidates_ms",
                    "graph_candidates_ms",
                    "fusion_ms",
                    "hydration_ms",
                    "retrieval_ms",
                    "response_persistence_ms",
                    "mcp_wrapping_ms",
                    "total_ms",
                ):
                    value = raw_timings.get(field)
                    if (
                        isinstance(value, int)
                        and not isinstance(value, bool)
                        and 0 <= value <= 300_000
                    ):
                        stage_timings[field] = value
            degradation = recall.get("degradation")
            safe_degradation = {}
            if isinstance(degradation, dict):
                for field in ("stage", "reason", "budget_ms", "fallback_retriever"):
                    value = degradation.get(field)
                    if isinstance(value, (str, int)) and not isinstance(value, bool):
                        safe_degradation[field] = value
            load_shed = recall.get("load_shed")
            empty_reason = recall.get("empty_reason")
            if not (
                isinstance(empty_reason, str)
                and 0 < len(empty_reason) <= 128
                and all(ch.isalnum() or ch in "._-" for ch in empty_reason)
            ):
                empty_reason = None
            self.last_recall_metadata = {
                "degraded": bool(recall.get("degraded", False)),
                "degradation": safe_degradation,
                "empty_reason": empty_reason,
                "latency_profile": recall.get("latency_profile")
                if recall.get("latency_profile") in {"interactive", "hook_injection", "hook_pretool"}
                else None,
                "cache_hit": bool(recall.get("cache_hit", False)),
                "load_shed": [
                    stage
                    for stage in load_shed
                    if stage in {"rerank", "embedding", "graph"}
                ]
                if isinstance(load_shed, list)
                else [],
                "stage_timings_ms": stage_timings,
            }
        items = recall.get("items") if isinstance(recall, dict) else None
        recall_id = payload.get("recall_id")
        if not isinstance(recall_id, str) and isinstance(recall, dict):
            recall_id = recall.get("recall_id")
        if not isinstance(recall_id, str):
            recall_id = None
        if not isinstance(items, list):
            return [], recall_id
        return [item for item in items if isinstance(item, dict)], recall_id

    def context_pack(
        self,
        subject: dict[str, Any],
        *,
        repository: str | None = None,
        cwd: str | None = None,
        profile: str = "custom",
        max_tokens: int = 2_000,
    ) -> dict[str, Any]:
        """Compose a task context pack with the standalone recall capability."""
        project = repository or detect_project_scope(cwd) or "metrix"
        payload = self.call_tool(
            "context_pack",
            {
                "subject": subject,
                "repository": project,
                "profile": profile,
                "max_tokens": max(1, min(int(max_tokens), 1_000_000)),
            },
            max_attempts=self.max_recall_attempts,
        )
        pack = payload.get("context_pack")
        if not isinstance(pack, dict):
            raise AgentMemoryError("hosted memory MCP omitted the context pack")
        return pack


def _check_config() -> int:
    try:
        AgentMemoryConfig.load()
    except AgentMemoryConfigError as exc:
        print(str(exc), file=sys.stderr)
        return 1
    return 0


def _check_remote() -> int:
    """Check discovery without mutations; emit a safe status for install.sh."""
    try:
        client = AgentMemoryClient(timeout=4.0)
        for request_id, method in enumerate(("initialize", "tools/list"), start=1):
            response = client.forward_rpc(
                {"jsonrpc": "2.0", "id": request_id, "method": method, "params": {}}
            )
            if isinstance(response, dict) and response.get("error"):
                print(f"remote-rejected: hosted memory MCP rejected {method}", file=sys.stderr)
                return 1
            result = response.get("result") if isinstance(response, dict) else None
            if not isinstance(result, dict):
                raise AgentMemoryError("hosted memory MCP omitted a discovery result")
        tools = result.get("tools")
        if not isinstance(tools, list) or not tools or any(
            not isinstance(tool, dict)
            or not isinstance(tool.get("name"), str)
            or not tool["name"]
            for tool in tools
        ):
            print("catalog-mismatch: empty or malformed tool catalog", file=sys.stderr)
            return 1
        unknown = {tool["name"] for tool in tools} - HOSTED_TOOLS
        if unknown:
            # Quote names so a malformed catalog cannot inject terminal controls.
            names = ", ".join(json.dumps(name, ensure_ascii=True) for name in sorted(unknown))
            print(f"catalog-mismatch: unclassified tools: {names}", file=sys.stderr)
            return 1
    except AgentMemoryTransportError as exc:
        status = "remote-rejected" if exc.reason.startswith("http_") else "remote-unreachable"
        print(f"{status}: {exc}", file=sys.stderr)
        return 1
    except AgentMemoryConfigError as exc:
        print(f"local-invalid: {exc}", file=sys.stderr)
        return 1
    except AgentMemoryError as exc:
        print(f"remote-invalid-response: {exc}", file=sys.stderr)
        return 1
    print("remote-active")
    return 0


if __name__ == "__main__":
    if sys.argv[1:] == ["--check-config"]:
        raise SystemExit(_check_config())
    if sys.argv[1:] == ["--check-remote"]:
        raise SystemExit(_check_remote())
    if sys.argv[1:] not in (["--check-config"], ["--check-remote"]):
        print(
            "usage: metrix_memory_agent_client.py --check-config|--check-remote",
            file=sys.stderr,
        )
        raise SystemExit(2)
