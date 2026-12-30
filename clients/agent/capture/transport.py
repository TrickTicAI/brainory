"""One scoped authority, bounded HTTP/JSON-RPC, no owner credential fallback."""
from __future__ import annotations
import json
import os
from pathlib import Path
import stat
import urllib.error
import urllib.parse
import urllib.request

VERSION = 1

SAFE_ERRORS = frozenset({"request_timeout", "provider_timeout", "provider_unavailable", "rate_limited", "internal",
    "unavailable", "feature_unconfigured", "snapshot_expired", "invalid_request", "capability_denied",
    "policy_denied", "policy_changed", "revision_conflict", "not_found", "memory_not_shown", "credential_expired",
    "secret_prohibited", "write_unconfirmed", "receipt_unsaved"})
RETRYABLE_ERRORS = frozenset({"request_timeout", "provider_timeout", "provider_unavailable", "rate_limited", "internal", "unavailable",
    "write_unconfirmed"})
# MCP tools that change memory. Each carries an idempotency key: the service
# returns a committed request's own result when the same request is sent again.
WRITE_TOOLS = frozenset({"remember", "correct", "forget", "memory.mark_useful", "memory.request_promotion",
    "memory.execute_promotion"})

# Static explanations only; server/provider messages can contain private text.
ERROR_MESSAGES = {
    "secret_prohibited": "Memory was not saved: the secret detector found credential-like material. Remove credential values or use named references, then submit again. If the text contains only ordinary prose, report a false positive.",
    "invalid_request": "Memory rejected the request format or a field value. Check the tool schema and required fields before submitting again.",
    "capability_denied": "The current credential does not permit this memory operation. Check its scope and permissions; retrying unchanged will not help.",
    "policy_denied": "The current memory policy does not permit this operation. Check the scope and memory controls before submitting again.",
    "policy_changed": "Memory changed since this request was prepared. Read the current state before submitting again.",
    "revision_conflict": "Memory changed since this request was prepared. Read the current state before submitting again.",
    "write_unconfirmed": "Memory did not confirm this change within its time limit, even after asking again, so it may or may not be saved. Call the same tool again with identical arguments: a change the service already committed is returned as it was, never applied twice.",
    "receipt_unsaved": "Memory answered, but this home could not save the receipt that marks need, so nothing is shown. Another process may hold the receipt store, the disk may be full or the memory state directory read-only. Try once more; `tricktic-mem status` counts briefings lost this way.",
}

def safe_error(reason):
    return reason if isinstance(reason, str) and reason in SAFE_ERRORS else "internal"

class ClientError(Exception):
    def __init__(self, reason="unavailable", retryable=False, status=None):
        self.reason = reason
        self.retryable = retryable or reason in RETRYABLE_ERRORS
        self.status = status
        super().__init__(reason)


def internal_execution():
    return any(os.environ.get(k) == "1" for k in
               ("TRICKTIC_MEMORY_INTERNAL_EXECUTION", "METRIX_INTERNAL_EXECUTION",
                "REMOTE_SESSION_INTERNAL_EXECUTION"))


def setting(name):
    """TRICKTIC_MEMORY_<name>, or the earlier METRIX_MEMORY_<name> when it is unset."""
    value = os.environ.get("TRICKTIC_MEMORY_" + name)
    return value if value is not None else os.environ.get("METRIX_MEMORY_" + name)


def private_file(path, max_bytes=65536):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode) or st.st_uid != os.getuid() or st.st_mode & 0o077 or st.st_size > max_bytes:
            raise ClientError("unsafe_config")
        with os.fdopen(fd, "r", closefd=False) as f:
            return json.load(f)
    finally:
        os.close(fd)


def safe_authority(value):
    url = urllib.parse.urlsplit(value)
    if url.username or url.password or url.query or url.fragment or url.path not in ("", "/") or not (
        url.scheme == "https" or url.scheme == "http" and url.hostname in ("localhost", "127.0.0.1", "::1")):
        raise ClientError("unsafe_authority")


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        raise ClientError("redirect_denied")


class Client:
    response_limit = 256 * 1024
    request_timeout = 4
    # The engine allows 30 seconds when asked and 20 at task start. Each
    # HTTP leg also needs time for service admission and delivery.
    recall_timeout = 32
    automatic_recall_timeout = 22
    # The project task-start chooser can add 3.5 seconds.
    chooser_extra_timeout = 4

    # EX-160: a save can run the write-time gate (duplicate scan, promotion)
    # inside the request and waits behind other writes to the same binding.
    # A write gets its own limit; when that passes, the client sends the same
    # request once more with the same idempotency key. The service waits for
    # the original and returns its committed result (or applies it once), so
    # a slow save is reported as saved, never as a plain failure or twice.
    write_timeout = 15

    @staticmethod
    def is_write(path, body):
        if path == "/host/write":
            return True
        if path in ("/mcp", "/mcp/read-only") and isinstance(body, dict) and body.get("method") == "tools/call":
            params = body.get("params")
            return isinstance(params, dict) and params.get("name") in WRITE_TOOLS
        return False

    def timeout_for(self, path, body):
        if self.is_write(path, body):
            return self.write_timeout
        if path == "/context-pack" and isinstance(body, dict) and body.get("bounded_recall"):
            return 48  # Direct task lookup, optional bounded research and transit.
        if path == "/mcp" and isinstance(body, dict) and body.get("method") == "tools/call":
            params = body.get("params")
            if isinstance(params, dict) and params.get("name") == "recall":
                args = params.get("arguments")
                if isinstance(args, dict) and args.get("automatic", False) is False:
                    return self.recall_timeout
                if isinstance(args, dict) and args.get("automatic") is True:
                    project = str(getattr(self, "scope", None) or "").startswith("project:")
                    return self.automatic_recall_timeout + (self.chooser_extra_timeout if project else 0)
        return self.request_timeout

    def __init__(self, config=None, cwd=None):
        self.config_path = None if config is not None else Path(os.environ.get("REMOTE_SESSION_MEMORY_CONFIG", str(Path.home()/".config/remote-session/memory-client.json")))
        self.config = config if config is not None else private_file(
            Path(os.environ.get("REMOTE_SESSION_MEMORY_CONFIG", str(Path.home()/".config/remote-session/memory-client.json"))))
        self.profile_root = None
        self.global_profiles = []
        self.degraded_profiles = []
        if self.config.get("version") == 2:
            from .profiles import select
            selected, globals_ = select(self.config, self.config_path, cwd or os.getcwd(), Client)
            self.__dict__.update(selected.__dict__)
            self.global_profiles = globals_
            return
        if self.config.get("version") != VERSION:
            raise ClientError("unsupported_client")
        safe_authority(self.config["url"])
        self.epochs = None
        self.base = self.config["url"].rstrip("/")+"/api/memory/v1"
        self.opener = urllib.request.build_opener(NoRedirect(), urllib.request.ProxyHandler({}))

    def assert_current(self):
        # Called while holding the capture lock. Revocation removes this file
        # before taking that same lock to scrub local data, fencing waiting hooks.
        if self.config_path is not None:
            try:
                current = self.current_config()
            except (OSError, ValueError):
                raise ClientError("credential_changed") from None
            if current.get("token") != self.config.get("token") or current.get("binding_id") != self.config.get("binding_id") or self.profile_root is not None and current != self.config:
                raise ClientError("credential_changed")

    def current_config(self):
        current = private_file(self.config_path) if self.config_path is not None else self.config
        if current.get("version") == 2:
            from .profiles import profiles
            current = profiles(current).get(self.config["binding_id"], {})
        return current

    def state_root(self):
        from .profiles import state_root
        return state_root(self)

    def request(self, path, body=None, key=None):
        if internal_execution():
            raise ClientError("internal_execution")
        self.assert_current()
        if getattr(self, "profile_scope", {}).get("scope_type") == "global_user":
            if path not in {"/binding", "/controls/capabilities", "/mcp"}:
                raise ClientError("capability_denied")
            if path == "/mcp" and (not isinstance(body, dict) or body.get("method") not in {"tools/list", "tools/call"}
                    or body.get("method") == "tools/call" and body.get("params", {}).get("name") not in self.global_tools()):
                raise ClientError("capability_denied")
        if not path.startswith("/") or ".." in path or "?" in path:
            raise ClientError("invalid_request")
        data = None if body is None else json.dumps(body, separators=(",", ":"),
                                                   ensure_ascii=path != "/documents/ingest").encode()
        limit = 4*1024*1024 if path == "/documents/ingest" else 128*1024
        if data is not None and len(data) > limit:
            raise ClientError("payload_too_large")
        headers = self.headers()
        if key:
            headers["Idempotency-Key"] = key
            if self.epochs is None:
                caps=self.request("/controls/capabilities")
                self.epochs=caps["fence"]["policy_epochs"]
            headers["X-Memory-Policy-Epochs"]=json.dumps(self.epochs)
        timeout = self.timeout_for(path, body)
        try:
            return self._send(path, data, headers, timeout)
        except ClientError as exc:
            if exc.reason != "request_timeout" or not key or not self.is_write(path, body):
                raise
        # The original may have committed after the limit: ask again with the
        # same key and body. Never a third attempt; never a different key.
        try:
            return self._send(path, data, headers, timeout)
        except ClientError as exc:
            if exc.reason == "request_timeout":
                raise ClientError("write_unconfirmed", True) from None
            raise

    def _send(self, path, data, headers, timeout):
        req = urllib.request.Request(self.base+path, data=data, headers=headers)
        try:
            with self.opener.open(req, timeout=timeout) as response:
                raw = response.read(self.response_limit+1)
                if len(raw)>self.response_limit:
                    raise ClientError("invalid_response")
                result = json.loads(raw)
                if not isinstance(result, dict):
                    raise ClientError("invalid_response")
                return result
        except urllib.error.HTTPError as exc:
            # Never include URLs, auth headers or upstream error bodies.
            reason = "policy_denied" if exc.code in (401,403,404,410) else {
                409: "revision_conflict", 429: "rate_limited", 504: "provider_timeout", 502: "provider_unavailable",
                503: "unavailable", 500: "internal"}.get(exc.code, "http_error")
            try:
                raw = exc.read(4097)
                body = json.loads(raw) if len(raw) <= 4096 else {}
                code = body.get("code") if isinstance(body, dict) else None
                if isinstance(code, str) and code in SAFE_ERRORS:
                    reason = code
            except (OSError, ValueError, TypeError):
                pass
            raise ClientError(reason, exc.code in (408,425,429,500,502,503,504), exc.code) from None
        except (OSError, ValueError, urllib.error.URLError) as exc:
            timed_out = isinstance(exc, TimeoutError) or isinstance(getattr(exc, "reason", None), TimeoutError)
            raise ClientError("request_timeout" if timed_out else "unavailable", True) from None

    def headers(self):
        return {"X-Memory-Contract":"ade.memory.facade.v1", "Authorization": "Bearer "+self.config["token"], "Content-Type": "application/json",
                "X-Memory-Binding": self.config["binding_id"]}

    def rpc(self, name, arguments, read_only=False):
        if name == "recall" and "session_id" not in arguments:
            from host.client import caller_session
            identity = caller_session()
            # A workspace alone is not evidence of the current caller. Match
            # the invocation's provider identity before using its attestation.
            if identity:
                entries = [e for e in self.config.get("workspaces", {}).values()
                           if (e.get("agent"), e.get("session_id")) == identity]
                if len(entries) == 1:
                    policy = self.request("/capture/capabilities/" + entries[0]["source_id"])
                    if policy.get("session_id"):
                        arguments = dict(arguments, session_id=policy["session_id"])
        if self.profile_root is not None:
            from .profiles import recall, feedback
            if name == "recall":
                return recall(self, arguments)
            if name == "memory.mark_useful":
                return feedback(self, arguments, read_only)
        event = None
        if name == "recall" and arguments.get("standing_only") is True:
            from .profiles import begin_event
            event = begin_event(self, arguments, 1)
            if event:
                arguments = dict(arguments, composition=event)
        reply = self._rpc(name, arguments, read_only)
        if name == "recall" and not reply.get("error"):
            data = reply.get("result", {}).get("structuredContent", {}).get("recall", {})
            if data.get("recall_id"):
                from .profiles import remember_receipt
                remember_receipt(self, data)
                if event:
                    from .profiles import pending_output
                    pending_output(self, event, reply)
        return reply

    def global_tools(self):
        scope = getattr(self, "profile_scope", {})
        return {"recall", "memory.mark_useful"} if not scope.get("read_only", True) and "memory.mark_useful" in scope.get("capabilities", []) else {"recall"}

    def _rpc(self, name, arguments, read_only=False):
        allowed={"recall","remember","correct","memory.mark_useful",
                 "memory.request_promotion","memory.promotion_status","memory.execute_promotion","forget"}
        if name not in allowed or read_only and name!="recall" or getattr(self, "profile_scope", {}).get("scope_type") == "global_user" and name not in self.global_tools():
            raise ClientError("capability_denied")
        key = None if name in {"recall","memory.promotion_status"} else arguments.get("idempotency_key")
        if name not in {"recall","memory.promotion_status"} and not key:
            raise ClientError("idempotency_key_required")
        params = {"name": name, "arguments": arguments}
        if name == "recall" and "chooser_excerpt" in arguments:
            # Older servers ignore call metadata. Their strict recall schema
            # receives the same arguments as before.
            args = dict(arguments)
            excerpt = args.pop("chooser_excerpt")
            params["arguments"] = args
            if excerpt is True and args.get("automatic") is True:
                params["_meta"] = {"tricktic.memory/chooser-excerpt": "v1"}
        return self.request("/mcp", {"jsonrpc":"2.0","id":1,"method":"tools/call","params":params}, key)
