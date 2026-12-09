"""Metrix memory client — owner-authenticated access to the Hub memory surface.

This is the shared core used by the ``metrix-mem`` CLI, the MCP stdio server,
and the Claude Code session hook. It lets any agent running on the owner's machine
recall and contribute to the Metrix memory system over the owner-authenticated
HTTP routes (``/api/v1/memories`` and ``/api/v1/memory/*``).

Why these routes and not the hosted ``/api/v1/memory/mcp`` server:
    The hosted MCP server authenticates with a *per-run* token (minted by the
    hub at launch time and bound to a run/authorization/daemon) and explicitly
    rejects owner session tokens. A standalone agent in WSL has no run token, so
    it uses the owner REST surface instead. ``remember`` writes a *candidate*
    that the owner reviews/promotes (the system's governance flow); ``recall``
    returns promoted, active items.

Design rules:
    - stdlib only (urllib) so it runs anywhere with python3, no pip install.
    - never logs or prints the owner token or password.
    - self-healing auth: caches a session token, re-logs-in on 401 using owner
      credentials read from the local stack env file.
"""

from __future__ import annotations

import json
import hashlib
import math
import os
import re as _re
import shutil
import stat
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from datetime import datetime, timezone
from html.parser import HTMLParser
from pathlib import Path
from typing import Any, Iterable

DEFAULT_API_URL = "http://localhost:8080"
DEFAULT_CONFIG_PATH = Path(
    os.environ.get(
        "METRIX_MEMORY_CONFIG",
        str(Path.home() / ".config" / "metrix" / "memory-client.json"),
    )
)
DEFAULT_OWNER_ENV_FILE = Path(
    os.environ.get(
        "METRIX_OWNER_ENV_FILE",
        str(Path.home() / ".config" / "metrix" / "local-stack.env"),
    )
)
# Default recall budget — kept small so injected memory stays cheap in tokens.
DEFAULT_RECALL_LIMIT = 6
DEFAULT_RECALL_CHARS = 4000

DOCUMENT_INGEST_SCHEMA_VERSION = "metrix.memory.document_ingest.v1"
DEFAULT_DOCUMENT_CHUNK_CHARS = 1_800
MAX_DOCUMENT_CHUNK_CHARS = 1_900
MIN_DOCUMENT_CHUNK_CHARS = 500
MAX_DOCUMENT_SOURCE_BYTES = 5 * 1024 * 1024
MAX_DOCUMENT_TEXT_CHARS = 500_000
MAX_DOCUMENT_CHUNKS = 300
DOCUMENT_FETCH_TIMEOUT_SECONDS = 30.0
DOCUMENT_PDF_EXTRACT_TIMEOUT_SECONDS = 60.0

LOCAL_MEMORY_INGEST_SCHEMA_VERSION = "metrix.memory.local_file.v1"
LOCAL_MEMORY_CONTENT_LIMIT = 20_000
LOCAL_MEMORY_SUMMARY_LIMIT = 2_000
LOCAL_MEMORY_TITLE_LIMIT = 240
INTERNAL_EXECUTION_ENV = "METRIX_INTERNAL_EXECUTION"


def internal_execution() -> bool:
    """True inside an internal Metrix model execution (EXUSE-35).

    Such sessions are not memory clients; any recall they still make is sent
    with X-Metrix-Memory-Internal so the hub keeps it out of usefulness
    labelling, the judge queue, demotion, and the shadow experiment.
    """
    return os.environ.get(INTERNAL_EXECUTION_ENV) == "1"


class MemoryClientError(RuntimeError):
    """Raised for unrecoverable client errors (never carries secret material)."""


class MemorySecretError(MemoryClientError):
    """Raised when a write looks like it contains a secret (blocked client-side)."""


# Defense-in-depth scanner shared by strict memory writes and the redacting
# working-set handoff path. Strict writes still reject; episodic handoffs replace
# only the matched spans before transport.
_SECRET_PATTERNS = [
    # Keep these literal guards aligned with crates/memory::raw_secret_signal.
    # The Hub intentionally rejects even prose examples such as a backticked
    # ``Authorization: Bearer`` header with no value, so the local client must
    # classify them before transport rather than learning via a 400 response.
    (
        _re.compile(r"(?i)authorization\s*:\s*bearer"),
        "bearer token",
        "bearer_credential",
    ),
    (
        _re.compile(r"(?i)\bprivate\s+key\b"),
        "private key",
        "private_credential",
    ),
    (
        _re.compile(
            r"(?i)(?:\bapi_key\s*=|\bapi\s+key\s*:)"
        ),
        "API key",
        "assigned_credential",
    ),
    (
        _re.compile(r"(?i)\bpassword\s*[:=]"),
        "password",
        "assigned_credential",
    ),
    (
        _re.compile(r"(?i)\btoken\s*[:=]"),
        "token",
        "assigned_credential",
    ),
    (
        _re.compile(
            r"-----BEGIN [A-Z ]*PRIVATE KEY-----.*?"
            r"-----END [A-Z ]*PRIVATE KEY-----",
            _re.IGNORECASE | _re.DOTALL,
        ),
        "private key",
        "private_credential",
    ),
    (
        _re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----", _re.IGNORECASE),
        "private key",
        "private_credential",
    ),
    (
        _re.compile(r"\b(?:gh[pousr]|github_pat)_[A-Za-z0-9_]{16,}"),
        "GitHub token",
        "github_credential",
    ),
    (
        _re.compile(r"\bsk-[A-Za-z0-9]{16,}", _re.IGNORECASE),
        "API secret key",
        "provider_credential",
    ),
    (
        _re.compile(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
        "AWS access key id",
        "cloud_credential",
    ),
    (
        _re.compile(r"\bAIza[A-Za-z0-9_-]{31,}\b"),
        "Google API key",
        "cloud_credential",
    ),
    (
        _re.compile(r"\bxox[baprs]-[A-Za-z0-9-]{10,}"),
        "Slack token",
        "slack_credential",
    ),
    (
        _re.compile(
            r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}"
        ),
        "JWT",
        "jwt_credential",
    ),
    (
        _re.compile(
            r"(?i)\b(?:authorization\s*:\s*)?bearer\s+"
            r"(?:\$[A-Za-z_][A-Za-z0-9_]*|[^\s'\";]+)"
        ),
        "auth header",
        "bearer_credential",
    ),
    (
        _re.compile(
            r"(?i)\b[A-Za-z0-9_]*"
            r"(?:password|passwd|secret|api[_-]?key|access[_-]?token|token)"
            r"\s*[:=]\s*(?:\"[^\"]*\"|'[^']*'|[^\s;]+)"
        ),
        "credential assignment",
        "assigned_credential",
    ),
    (
        _re.compile(
            r"(?i)\b(?:postgres(?:ql)?|mysql|mariadb|mongodb|redis)"
            r"://[^\s:/@]+:[^\s/@]+@"
        ),
        "credential URL",
        "credential_url",
    ),
]


def _shannon_entropy(value: str) -> float:
    if not value:
        return 0.0
    counts: dict[str, int] = {}
    for character in value:
        counts[character] = counts.get(character, 0) + 1
    length = len(value)
    return -sum(
        (count / length) * math.log2(count / length)
        for count in counts.values()
    )


def _entropy_secret_spans(text: str) -> list[tuple[int, int, str, str]]:
    spans = []
    for match in _re.finditer(r"[A-Za-z0-9_./+=-]{40,}", text or ""):
        token = match.group(0)
        if (
            len(token) >= 64
            and all(character in "0123456789abcdefABCDEF" for character in token)
            and _shannon_entropy(token) >= 3.6
        ):
            spans.append(
                (match.start(), match.end(), "high entropy token", "opaque_credential")
            )
        elif (
            any(character.islower() for character in token)
            and any(character.isupper() for character in token)
            and any(character.isdigit() for character in token)
            and _shannon_entropy(token) >= 4.3
        ):
            spans.append(
                (match.start(), match.end(), "high entropy token", "opaque_credential")
            )
    return spans


def _secret_spans(text: str) -> list[tuple[int, int, str, str]]:
    candidates = [
        (match.start(), match.end(), label, marker)
        for pattern, label, marker in _SECRET_PATTERNS
        for match in pattern.finditer(text or "")
    ]
    candidates.extend(_entropy_secret_spans(text))
    # Prefer the widest match at a given offset (for example the whole
    # GH_TOKEN assignment rather than only its token value), then discard
    # overlaps so replacement is deterministic.
    candidates.sort(key=lambda span: (span[0], -(span[1] - span[0]), span[3]))
    selected = []
    covered_until = -1
    for span in candidates:
        if span[0] < covered_until:
            continue
        selected.append(span)
        covered_until = span[1]
    return selected


def scan_for_secret(text: str) -> str | None:
    """Return a human label if the text appears to contain a secret, else None."""
    spans = _secret_spans(text or "")
    return spans[0][2] if spans else None


def redact_secret_spans(text: str) -> tuple[str, list[str]]:
    """Replace secret-shaped spans while preserving surrounding handoff context."""
    spans = _secret_spans(text or "")
    if not spans:
        return text, []
    output = []
    labels = []
    cursor = 0
    for start, end, _, marker in spans:
        output.append(text[cursor:start])
        output.append(f"[REDACTED:{marker}]")
        labels.append(marker)
        cursor = end
    output.append(text[cursor:])
    return "".join(output), labels


def redact_structure_for_handoff(value: Any) -> tuple[Any, list[str]]:
    """Recursively redact string values in a JSON-shaped episodic handoff."""
    labels: list[str] = []
    if isinstance(value, str):
        redacted, found = redact_secret_spans(value)
        return redacted, found
    if isinstance(value, dict):
        redacted = {}
        for key, child in value.items():
            redacted_child, found = redact_structure_for_handoff(child)
            redacted[key] = redacted_child
            labels.extend(found)
        return redacted, labels
    if isinstance(value, (list, tuple)):
        redacted = []
        for child in value:
            redacted_child, found = redact_structure_for_handoff(child)
            redacted.append(redacted_child)
            labels.extend(found)
        return redacted, labels
    return value, labels


_SHA256_HEX_RE = _re.compile(r"^[0-9a-f]{64}$")


def _restore_derived_digests(
    body: dict[str, Any],
    idempotency_key: str | None,
    metadata: dict[str, Any] | None,
) -> None:
    """Put back the content digests redaction scrubbed from a handoff.

    Redaction classifies any high-entropy 64-character token as an opaque
    credential, which is right for a bearer token and wrong for a sha256 of the
    caller's own document. Only values that still *look* like a digest we
    computed are restored, so this can never smuggle back a real secret: a
    genuine credential does not match ^[0-9a-f]{64}$ after redaction replaced it.
    """
    if idempotency_key:
        body["idempotency_key"] = idempotency_key
    if not metadata:
        return
    original = metadata.get("document_ingest")
    target = body.get("metadata", {}).get("document_ingest")
    if not isinstance(original, dict) or not isinstance(target, dict):
        return
    for field in ("source_sha256", "excerpt_sha256"):
        value = original.get(field)
        if isinstance(value, str) and _SHA256_HEX_RE.match(value):
            target[field] = value
    fingerprint = original.get("document_fingerprint")
    if isinstance(fingerprint, str) and fingerprint.startswith("sha256:"):
        if _SHA256_HEX_RE.match(fingerprint[len("sha256:") :]):
            target["document_fingerprint"] = fingerprint


def scan_structure_for_secret(value: Any) -> str | None:
    """Recursively scan a JSON-shaped value without serializing secret material.

    Capture handoffs contain nested lists and metadata, so checking only the
    summary would leave paths, commands, or metadata able to carry a credential.
    Return only the scanner's generic label; callers must never include the
    offending value in logs or errors.
    """
    if isinstance(value, str):
        return scan_for_secret(value)
    if isinstance(value, dict):
        for key, child in value.items():
            leak = scan_for_secret(str(key)) or scan_structure_for_secret(child)
            if leak:
                return leak
    elif isinstance(value, (list, tuple)):
        for child in value:
            leak = scan_structure_for_secret(child)
            if leak:
                return leak
    return None


@dataclass(frozen=True)
class DocumentChunk:
    """One normalized, non-overlapping source excerpt."""

    text: str
    char_start: int
    char_end: int


@dataclass(frozen=True)
class LoadedDocument:
    """A bounded document after format-specific text extraction."""

    source_ref: str
    source_kind: str
    media_type: str
    title: str
    text: str
    source_sha256: str


class _DocumentHtmlTextExtractor(HTMLParser):
    """Small stdlib HTML-to-text adapter for owner-provided documentation URLs."""

    _IGNORED = {"script", "style", "noscript", "svg"}
    _BLOCKS = {
        "address", "article", "aside", "blockquote", "br", "dd", "div",
        "dl", "dt", "figcaption", "footer", "h1", "h2", "h3", "h4",
        "h5", "h6", "header", "hr", "li", "main", "nav", "ol", "p",
        "pre", "section", "table", "tbody", "td", "th", "thead", "tr",
        "ul",
    }

    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self._ignored_depth = 0
        self._parts: list[str] = []
        self.title = ""
        self._in_title = False

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        tag = tag.lower()
        if tag in self._IGNORED:
            self._ignored_depth += 1
            return
        if self._ignored_depth:
            return
        if tag == "title":
            self._in_title = True
        if tag in self._BLOCKS:
            self._parts.append("\n")

    def handle_endtag(self, tag: str) -> None:
        tag = tag.lower()
        if tag in self._IGNORED:
            if self._ignored_depth:
                self._ignored_depth -= 1
            return
        if self._ignored_depth:
            return
        if tag == "title":
            self._in_title = False
        if tag in self._BLOCKS:
            self._parts.append("\n")

    def handle_data(self, data: str) -> None:
        if self._ignored_depth or not data:
            return
        if self._in_title:
            self.title = f"{self.title} {data}".strip()
        self._parts.append(data)

    def text(self) -> str:
        return "".join(self._parts)


def _normalize_document_text(text: str) -> str:
    text = text.replace("\r\n", "\n").replace("\r", "\n").replace("\f", "\n\n")
    text = "".join(
        character
        for character in text
        if character in "\n\t" or ord(character) >= 32
    )
    text = _re.sub(r"[ \t]+\n", "\n", text)
    text = _re.sub(r"\n[ \t]+", "\n", text)
    text = _re.sub(r"\n{3,}", "\n\n", text)
    return text.strip()


def _decode_document_text(payload: bytes, label: str) -> str:
    try:
        return payload.decode("utf-8-sig")
    except UnicodeDecodeError as exc:
        raise MemoryClientError(
            f"{label} is not UTF-8 text; convert it to UTF-8 or use PDF input"
        ) from exc


def _extract_pdf_text(payload: bytes) -> str:
    executable = shutil.which("pdftotext")
    if executable is None:
        raise MemoryClientError(
            "PDF ingestion requires the `pdftotext` executable (package: poppler-utils)"
        )
    try:
        completed = subprocess.run(
            [executable, "-layout", "-", "-"],
            input=payload,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            check=False,
            timeout=DOCUMENT_PDF_EXTRACT_TIMEOUT_SECONDS,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise MemoryClientError("PDF text extraction failed") from exc
    if completed.returncode != 0:
        raise MemoryClientError("PDF text extraction failed")
    return _decode_document_text(completed.stdout, "extracted PDF content")


def _bounded_url_payload(response: Any) -> bytes:
    content_length = response.headers.get("Content-Length")
    if content_length:
        try:
            if int(content_length) > MAX_DOCUMENT_SOURCE_BYTES:
                raise MemoryClientError("document exceeds the 5 MiB ingestion limit")
        except ValueError:
            pass
    payload = response.read(MAX_DOCUMENT_SOURCE_BYTES + 1)
    if len(payload) > MAX_DOCUMENT_SOURCE_BYTES:
        raise MemoryClientError("document exceeds the 5 MiB ingestion limit")
    return payload


def _url_source_ref(source: str) -> tuple[str, urllib.parse.SplitResult]:
    parsed = urllib.parse.urlsplit(source)
    if parsed.scheme.lower() not in ("http", "https") or not parsed.netloc:
        raise MemoryClientError("document URL must use http or https")
    if parsed.username is not None or parsed.password is not None:
        raise MemorySecretError("refusing to fetch a document URL containing credentials")
    leak = scan_for_secret(source)
    if leak:
        raise MemorySecretError(
            f"refusing to fetch document URL: it looks like it contains a {leak}"
        )
    # Queries and fragments are useful for transport but are not durable
    # provenance: they commonly carry ephemeral access material.
    source_ref = urllib.parse.urlunsplit(
        (parsed.scheme.lower(), parsed.netloc, parsed.path or "/", "", "")
    )
    return source_ref, parsed


def load_document(source: str) -> LoadedDocument:
    """Load markdown/text/PDF from disk or text/PDF/HTML from an HTTP URL."""

    source = source.strip()
    if not source:
        raise MemoryClientError("document source must not be empty")

    parsed = urllib.parse.urlsplit(source)
    is_url = parsed.scheme.lower() in ("http", "https")
    content_type = ""
    title = ""
    if is_url:
        source_ref, parsed = _url_source_ref(source)
        request = urllib.request.Request(
            source,
            headers={"User-Agent": "Metrix-memory-document-ingest/1"},
        )
        try:
            with urllib.request.urlopen(
                request, timeout=DOCUMENT_FETCH_TIMEOUT_SECONDS
            ) as response:
                payload = _bounded_url_payload(response)
                content_type = (response.headers.get_content_type() or "").lower()
        except urllib.error.HTTPError as exc:
            raise MemoryClientError(
                f"document URL returned HTTP {exc.code}"
            ) from None
        except urllib.error.URLError as exc:
            raise MemoryClientError("could not fetch document URL") from exc
        suffix = Path(parsed.path).suffix.lower()
        title = Path(parsed.path).name or parsed.netloc
        source_kind = "url"
    else:
        path = Path(source).expanduser()
        if not path.exists() or not path.is_file():
            raise MemoryClientError("document path does not name a readable file")
        try:
            size = path.stat().st_size
            if size > MAX_DOCUMENT_SOURCE_BYTES:
                raise MemoryClientError("document exceeds the 5 MiB ingestion limit")
            payload = path.read_bytes()
        except OSError as exc:
            raise MemoryClientError("could not read document path") from exc
        source_ref = str(path.resolve())
        suffix = path.suffix.lower()
        title = path.name
        source_kind = "path"

    is_pdf = suffix == ".pdf" or content_type == "application/pdf"
    if is_pdf:
        text = _extract_pdf_text(payload)
        media_type = "pdf"
    elif is_url and content_type in ("text/html", "application/xhtml+xml"):
        parser = _DocumentHtmlTextExtractor()
        parser.feed(_decode_document_text(payload, "document URL response"))
        parser.close()
        text = parser.text()
        title = parser.title or title
        media_type = "html"
    elif suffix in (".md", ".markdown") or content_type in (
        "text/markdown", "text/x-markdown"
    ):
        text = _decode_document_text(payload, "markdown document")
        media_type = "markdown"
    elif suffix in (".txt", "") or content_type.startswith("text/"):
        text = _decode_document_text(payload, "text document")
        media_type = "text"
    else:
        raise MemoryClientError(
            "unsupported document type; use markdown, text, PDF, or an HTML URL"
        )

    normalized = _normalize_document_text(text)
    if not normalized:
        raise MemoryClientError("document contains no extractable text")
    if len(normalized) > MAX_DOCUMENT_TEXT_CHARS:
        raise MemoryClientError("extracted document exceeds the 500,000 character limit")
    leak = scan_for_secret(normalized)
    if leak:
        raise MemorySecretError(
            f"refusing to ingest document: extracted text contains a {leak}"
        )
    return LoadedDocument(
        source_ref=source_ref,
        source_kind=source_kind,
        media_type=media_type,
        title=title[:220] or "Owner-provided document",
        text=normalized,
        source_sha256=hashlib.sha256(payload).hexdigest(),
    )


def chunk_document_text(
    text: str, max_chars: int = DEFAULT_DOCUMENT_CHUNK_CHARS
) -> list[DocumentChunk]:
    """Split normalized text at paragraph/line/word boundaries with exact offsets."""

    if not MIN_DOCUMENT_CHUNK_CHARS <= max_chars <= MAX_DOCUMENT_CHUNK_CHARS:
        raise MemoryClientError(
            f"document chunk size must be between {MIN_DOCUMENT_CHUNK_CHARS} "
            f"and {MAX_DOCUMENT_CHUNK_CHARS} characters"
        )
    chunks: list[DocumentChunk] = []
    cursor = 0
    length = len(text)
    while cursor < length:
        while cursor < length and text[cursor].isspace():
            cursor += 1
        if cursor >= length:
            break
        hard_end = min(cursor + max_chars, length)
        end = hard_end
        if hard_end < length:
            minimum = cursor + max_chars // 2
            candidates = [
                text.rfind("\n\n", minimum, hard_end),
                text.rfind("\n", minimum, hard_end),
                text.rfind(" ", minimum, hard_end),
            ]
            boundary = max(candidates)
            if boundary >= minimum:
                end = boundary
        trimmed_end = end
        while trimmed_end > cursor and text[trimmed_end - 1].isspace():
            trimmed_end -= 1
        if trimmed_end <= cursor:
            trimmed_end = hard_end
        chunks.append(
            DocumentChunk(
                text=text[cursor:trimmed_end],
                char_start=cursor,
                char_end=trimmed_end,
            )
        )
        cursor = max(end, trimmed_end)
        if len(chunks) > MAX_DOCUMENT_CHUNKS:
            raise MemoryClientError(
                f"document produces more than {MAX_DOCUMENT_CHUNKS} chunks"
            )
    if not chunks:
        raise MemoryClientError("document contains no ingestible text")
    return chunks


def _memory_timestamp_is_current(value: Any, now: datetime) -> bool:
    """Null means open-ended; malformed or elapsed timestamps fail closed."""
    if value is None:
        return True
    if not isinstance(value, str) or not value.strip():
        return False
    try:
        parsed = datetime.fromisoformat(value.strip().replace("Z", "+00:00"))
    except ValueError:
        return False
    if parsed.tzinfo is None:
        return False
    return parsed.astimezone(timezone.utc) > now


def _memory_timestamp_has_started(value: Any, now: datetime) -> bool:
    """Required timestamps must be parseable, timezone-aware, and not future."""
    if not isinstance(value, str) or not value.strip():
        return False
    try:
        parsed = datetime.fromisoformat(value.strip().replace("Z", "+00:00"))
    except ValueError:
        return False
    if parsed.tzinfo is None:
        return False
    return parsed.astimezone(timezone.utc) <= now


@dataclass
class MemoryConfig:
    api_url: str = DEFAULT_API_URL
    token: str | None = None
    owner_env_file: str = str(DEFAULT_OWNER_ENV_FILE)
    config_path: Path = field(default=DEFAULT_CONFIG_PATH)
    # When True, agent `remember` writes are promoted immediately (owner-trusted,
    # zero-friction). Default False keeps the candidate-review governance flow.
    auto_promote: bool = False

    @classmethod
    def load(cls, config_path: Path | None = None) -> "MemoryConfig":
        path = config_path or DEFAULT_CONFIG_PATH
        api_url = os.environ.get("METRIX_API_URL")
        data: dict[str, Any] = {}
        if path.exists():
            try:
                data = json.loads(path.read_text())
            except (OSError, json.JSONDecodeError):
                data = {}
        return cls(
            api_url=(api_url or data.get("api_url") or DEFAULT_API_URL).rstrip("/"),
            token=os.environ.get("METRIX_MEMORY_TOKEN") or data.get("token"),
            owner_env_file=data.get("owner_env_file") or str(DEFAULT_OWNER_ENV_FILE),
            config_path=path,
            auto_promote=bool(data.get("auto_promote", False)),
        )

    def save_token(self, token: str) -> None:
        """Persist the session token with 0600 perms; never echoes the value."""
        self.token = token
        self.config_path.parent.mkdir(parents=True, exist_ok=True)
        payload = {
            "api_url": self.api_url,
            "token": token,
            "owner_env_file": self.owner_env_file,
            "auto_promote": self.auto_promote,
        }
        tmp = self.config_path.with_suffix(".tmp")
        tmp.write_text(json.dumps(payload, indent=2))
        os.chmod(tmp, stat.S_IRUSR | stat.S_IWUSR)
        tmp.replace(self.config_path)
        os.chmod(self.config_path, stat.S_IRUSR | stat.S_IWUSR)


def _read_owner_credentials(env_file: str) -> tuple[str, str]:
    """Read OWNER_USERNAME / OWNER_PASSWORD from env or the stack env file.

    Returns (username, password). The password is never logged.
    """
    username = os.environ.get("OWNER_USERNAME")
    password = os.environ.get("OWNER_PASSWORD")
    if username and password:
        return username, password
    path = Path(env_file)
    if path.exists():
        for raw in path.read_text().splitlines():
            line = raw.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            key, _, value = line.partition("=")
            key = key.strip()
            value = value.strip().strip('"').strip("'")
            if key == "OWNER_USERNAME" and not username:
                username = value
            elif key == "OWNER_PASSWORD" and not password:
                password = value
    if not username or not password:
        raise MemoryClientError(
            "owner credentials not found. Set OWNER_USERNAME/OWNER_PASSWORD or "
            f"point owner_env_file at the stack env file (looked at {env_file})."
        )
    return username, password


class MemoryClient:
    def __init__(
        self,
        config: MemoryConfig | None = None,
        timeout: float = 15.0,
        client_label: str = "cli",
        session_id: str | None = None,
    ):
        self.config = config or MemoryConfig.load()
        self.timeout = timeout
        # Usage-telemetry dimension sent as x-metrix-memory-client so the hub
        # can break recall traffic down by surface (cli | hook | mcp).
        self.client_label = client_label
        self.session_id = session_id

    # -- transport -----------------------------------------------------------

    def _request(
        self,
        method: str,
        path: str,
        body: dict[str, Any] | None = None,
        *,
        authed: bool = True,
        _retried: bool = False,
    ) -> Any:
        url = f"{self.config.api_url}{path}"
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(url, data=data, method=method)
        req.add_header("Content-Type", "application/json")
        req.add_header("X-Metrix-Memory-Client", self.client_label)
        if self.session_id:
            req.add_header("X-Metrix-Memory-Session", self.session_id)
        if internal_execution():
            req.add_header("X-Metrix-Memory-Internal", "1")
        if authed:
            token = self.config.token or self._login()
            req.add_header("Authorization", f"Bearer {token}")
        try:
            with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                raw = resp.read().decode()
            return json.loads(raw) if raw else None
        except urllib.error.HTTPError as exc:
            if exc.code == 401 and authed and not _retried:
                # Session expired/invalid — re-login once and retry.
                self._login(force=True)
                return self._request(
                    method, path, body, authed=authed, _retried=True
                )
            detail = _safe_error_detail(exc)
            raise MemoryClientError(
                f"{method} {path} failed: HTTP {exc.code} {detail}"
            ) from None
        except urllib.error.URLError as exc:
            raise MemoryClientError(
                f"cannot reach Hub API at {self.config.api_url} ({exc.reason}). "
                "Is the local stack running?"
            ) from None

    def _login(self, force: bool = False) -> str:
        if self.config.token and not force:
            return self.config.token
        username, password = _read_owner_credentials(self.config.owner_env_file)
        resp = self._request(
            "POST",
            "/api/v1/auth/login",
            {"username": username, "password": password},
            authed=False,
        )
        token = (resp or {}).get("token")
        if not token:
            raise MemoryClientError("login succeeded but returned no token")
        self.config.save_token(token)
        return token

    # -- high level operations ----------------------------------------------

    def health(self) -> dict[str, Any]:
        return self._request("GET", "/api/v1/health", authed=False) or {}

    def embedder_status(self) -> dict[str, Any]:
        try:
            return self._request("GET", "/api/v1/memory/embeddings/status") or {}
        except MemoryClientError:
            return {"status": "unknown"}

    def recall(
        self,
        query: str,
        *,
        limit: int = DEFAULT_RECALL_LIMIT,
        include_content: bool = True,
        scope_type: str | None = None,
        scope_id: str | None = None,
        max_chars: int | None = DEFAULT_RECALL_CHARS,
        as_of: str | None = None,
    ) -> list[dict[str, Any]]:
        """Recall active memory for a single scope (default: global_user)."""
        params: dict[str, str] = {
            "query": query,
            "limit": str(limit),
            "include_content": "true" if include_content else "false",
        }
        if scope_type:
            params["scope_type"] = scope_type
        if scope_id:
            params["scope_id"] = scope_id
        if as_of:
            params["as_of"] = as_of
        qs = urllib.parse.urlencode(params)
        resp = self._request("GET", f"/api/v1/memories?{qs}") or {}
        files = resp.get("files", [])
        if max_chars is not None:
            files = _truncate_files(files, max_chars)
        return files

    def recall_multi(
        self,
        query: str,
        *,
        projects: Iterable[str] = (),
        limit: int = DEFAULT_RECALL_LIMIT,
        include_content: bool = True,
        max_chars: int | None = DEFAULT_RECALL_CHARS,
        as_of: str | None = None,
    ) -> list[dict[str, Any]]:
        """Recall across global_user plus any project scopes, merged + deduped.

        This is the default for agents: it pulls the owner's cross-cutting memory
        (preferences, infra facts) together with memory scoped to the repos the
        agent cares about, ranked by relevance.
        """
        scopes: list[tuple[str | None, str | None]] = [(None, None)]
        for project in projects:
            if project:
                scopes.append(("project", project))
        per_scope: list[list[dict[str, Any]]] = []
        for scope_type, scope_id in scopes:
            try:
                per_scope.append(self.recall(
                    query, limit=limit, include_content=include_content,
                    scope_type=scope_type, scope_id=scope_id, max_chars=None,
                    as_of=as_of,
                ))
            except MemoryClientError:
                per_scope.append([])
        # Round-robin interleave so each scope's best hits surface near the top
        # (instead of all global results burying the current repo's results).
        seen: dict[str, dict[str, Any]] = {}
        for rank in range(limit):
            for files in per_scope:
                if rank < len(files):
                    f = files[rank]
                    seen.setdefault(f.get("id", f.get("path", "")), f)
        merged = list(seen.values())[: limit * 2]
        if max_chars is not None:
            merged = _truncate_files(merged, max_chars)
        return merged

    def context_pack(
        self,
        subject: dict[str, Any],
        *,
        repository: str = "metrix",
        profile: str = "custom",
        max_tokens: int = 2_000,
    ) -> dict[str, Any]:
        """Compose one bounded task context pack through the owner API."""
        response = self._request(
            "POST",
            "/api/v1/memory/context-pack",
            {
                "subject": subject,
                "repository": repository,
                "profile": profile,
                "max_tokens": max(1, min(int(max_tokens), 1_000_000)),
            },
        )
        if not isinstance(response, dict):
            raise MemoryClientError("context-pack endpoint returned an invalid response")
        return response

    def remember(
        self,
        content: str,
        *,
        title: str | None = None,
        summary: str | None = None,
        kind: str = "note",
        tags: list[str] | None = None,
        scope_type: str = "global_user",
        scope_id: str | None = None,
        confidence: str | None = None,
        sensitivity: str | None = None,
        source_note: str = "Recorded by an agent via the metrix-mem client.",
        promote: bool | None = None,
        metadata: dict[str, Any] | None = None,
        memory_path: str | None = None,
        sources: list[dict[str, Any]] | None = None,
    ) -> dict[str, Any]:
        """Propose a memory candidate. With promote=True, also activate it.

        Writes always create a *candidate*; promotion (owner-authorized) makes
        it recallable. Default is candidate-only so the owner stays in control;
        pass promote=True for trusted self-promotion, or set ``auto_promote`` in
        the client config to make all writes self-promote (promote=None defers
        to that config value).
        """
        if promote is None:
            promote = self.config.auto_promote
        if metadata is not None and not isinstance(metadata, dict):
            raise MemoryClientError("memory metadata must be an object")
        source_rows = sources if sources is not None else [
            {
                "type": "agent_note",
                "id": "metrix-mem-client",
                "evidence_note": source_note,
            }
        ]
        guarded = {
            "content": content,
            "title": title,
            "summary": summary,
            "tags": tags or [],
            "metadata": metadata or {},
            "sources": source_rows,
        }
        leak = scan_structure_for_secret(guarded)
        if leak:
            raise MemorySecretError(
                f"refusing to store memory: looks like it contains a {leak}. "
                "Memory is durable knowledge, not a secret store."
            )
        body: dict[str, Any] = {
            "content": content,
            "kind": kind,
            "scope": {"type": scope_type, "id": scope_id} if scope_id else None,
            "tags": tags or [],
            "sources": source_rows,
        }
        if body["scope"] is None:
            body.pop("scope")
        if title:
            body["title"] = title
        if summary:
            body["summary"] = summary
        if confidence:
            body["confidence"] = confidence
        if sensitivity:
            body["sensitivity"] = sensitivity
        if metadata:
            body["metadata"] = metadata
        if memory_path:
            body["path"] = memory_path
        resp = self._request("POST", "/api/v1/memories", body) or {}
        candidate_id = resp.get("candidate_id")
        file_obj = resp.get("file") or {}
        file_status = file_obj.get("status")
        # The owner write policy may auto-accept the write on POST. Prefer the
        # explicit review_required / memory_item_id the server now returns; fall
        # back to the file status for older servers. When the candidate is
        # already accepted we must NOT call promote again — that returns a
        # spurious 409 "already reviewed" even though the memory saved fine.
        server_item_id = resp.get("memory_item_id")
        review_required = resp.get("review_required")
        # A short-lived deployed adapter version emitted
        # ``review_required=false`` while still returning a pending candidate
        # and no accepted item. Never treat that contradictory flag alone as
        # proof of promotion: an accepted item id or accepted file status is
        # the durable evidence.
        already_accepted = bool(server_item_id) or file_status in (
            "promoted", "merged", "active", "accepted"
        )
        result = {
            "candidate_id": candidate_id,
            "status": file_status,
            "path": file_obj.get("path"),
            "promoted": bool(already_accepted),
            "write_op": resp.get("write_op"),
        }
        if server_item_id:
            result["item_id"] = server_item_id
        if promote and candidate_id and not already_accepted:
            try:
                item = (
                    self.promote(candidate_id, metadata=metadata)
                    if metadata
                    else self.promote(candidate_id)
                )
                result["promoted"] = True
                result["item_id"] = item.get("item_id")
            except MemoryClientError as exc:
                # Idempotent: another path already promoted this candidate. The
                # write itself succeeded, so treat "already reviewed" as success
                # rather than surfacing a spurious error to the caller.
                if "already been reviewed" in str(exc):
                    result["promoted"] = True
                else:
                    raise
        return result

    def create_working_set_handoff(
        self,
        *,
        summary: str,
        scope_type: str = "global_user",
        scope_id: str | None = None,
        plan: list[str] | None = None,
        decisions: list[str] | None = None,
        open_threads: list[str] | None = None,
        files_touched: list[str] | None = None,
        commands_run: list[str] | None = None,
        next_steps: list[str] | None = None,
        trigger: str = "manual",
        consolidation_requested: bool = True,
        idempotency_key: str | None = None,
        usage: dict | None = None,
        effort: dict | None = None,
        metadata: dict | None = None,
    ) -> dict[str, Any]:
        """Record an episodic working-set handoff for async consolidation.

        This is the cheap capture end of auto-memory: a hook ships raw session
        material (what happened, files touched, commands run) and the hub's
        consolidation worker distills it into durable memory candidates. Nothing
        is promoted here — the worker decides what is durable.
        """
        body: dict[str, Any] = {
            "summary": summary,
            "trigger": trigger,
            "consolidation_requested": consolidation_requested,
        }
        if scope_id:
            body["scope"] = {"type": scope_type, "id": scope_id}
        for key, val in (
            ("plan", plan),
            ("decisions", decisions),
            ("open_threads", open_threads),
            ("files_touched", files_touched),
            ("commands_run", commands_run),
            ("next_steps", next_steps),
        ):
            if val:
                body[key] = val
        if idempotency_key:
            body["idempotency_key"] = idempotency_key
        if usage:
            body["usage"] = usage
        if effort is not None:
            body["effort"] = effort
        if metadata:
            body["metadata"] = metadata
        body, _ = redact_structure_for_handoff(body)
        leak = scan_structure_for_secret(body)
        if leak:
            raise MemorySecretError(
                f"refusing to store handoff after redaction: unresolved {leak}. "
                "Episodic memory must not retain raw credentials."
            )
        # Redaction is entropy-based, so a sha256 hex digest reads as an opaque
        # credential and gets scrubbed. These particular values are not
        # credentials: we computed them ourselves from the caller's own bytes,
        # and the hub *requires* them to be 64 hex characters
        # (DocumentIngestProvenance::from_metadata). Leaving them redacted
        # silently broke document ingestion two ways — every document collapsed
        # onto the same idempotency key, and the worker rejected every excerpt
        # as tampered. Restore exactly these derived fields, nothing else.
        _restore_derived_digests(body, idempotency_key, metadata)
        return self._request("POST", "/api/v1/memory/working-set-handoff", body) or {}

    def ingest_document(
        self,
        source: str,
        *,
        scope_type: str = "global_user",
        scope_id: str | None = None,
        chunk_chars: int = DEFAULT_DOCUMENT_CHUNK_CHARS,
    ) -> dict[str, Any]:
        """Stage a document as bounded excerpts for asynchronous distillation.

        The complete extracted text is secret-scanned before the first request,
        so a rejected document cannot leave a partial set of Hub rows. Each
        chunk uses a content-derived idempotency key, making a retry converge on
        the same handoffs and downstream reconcile-on-write decisions.
        """

        document = load_document(source)
        chunks = chunk_document_text(document.text, chunk_chars)
        scope_fingerprint = hashlib.sha256(
            f"{scope_type}\0{scope_id or ''}".encode()
        ).hexdigest()[:16]
        fingerprint = f"sha256:{document.source_sha256}"
        responses: list[dict[str, Any]] = []
        for index, chunk in enumerate(chunks):
            excerpt_sha256 = hashlib.sha256(chunk.text.encode()).hexdigest()
            metadata = {
                "document_ingest": {
                    "schema_version": DOCUMENT_INGEST_SCHEMA_VERSION,
                    "document_fingerprint": fingerprint,
                    "source_kind": document.source_kind,
                    "media_type": document.media_type,
                    "source_ref": document.source_ref,
                    "source_title": document.title,
                    "source_sha256": document.source_sha256,
                    "chunk_index": index,
                    "chunk_count": len(chunks),
                    "char_start": chunk.char_start,
                    "char_end": chunk.char_end,
                    "excerpt_sha256": excerpt_sha256,
                    "excerpt": chunk.text,
                    "review_policy": "owner_required",
                }
            }
            response = self.create_working_set_handoff(
                summary=chunk.text,
                scope_type=scope_type,
                scope_id=scope_id,
                trigger="manual",
                consolidation_requested=True,
                idempotency_key=(
                    f"memory.document_ingest.v1:{document.source_sha256}:"
                    f"{scope_fingerprint}:{index}"
                ),
                metadata=metadata,
            )
            responses.append(response)

        return {
            "schema_version": DOCUMENT_INGEST_SCHEMA_VERSION,
            "document_fingerprint": fingerprint,
            "source_ref": document.source_ref,
            "source_kind": document.source_kind,
            "media_type": document.media_type,
            "source_title": document.title,
            "chunk_count": len(chunks),
            "review_policy": "owner_required",
            "handoff_ids": [
                response.get("handoff", {}).get("id")
                for response in responses
                if isinstance(response.get("handoff"), dict)
                and response.get("handoff", {}).get("id")
            ],
            "consolidation_job_ids": [
                response.get("consolidation_job_id")
                for response in responses
                if response.get("consolidation_job_id")
            ],
        }

    def promote(
        self,
        candidate_id: str,
        *,
        metadata: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        resp = (
            self._request(
                "POST",
                f"/api/v1/memory/candidates/{candidate_id}/promote",
                {"metadata": metadata} if metadata else {},
            )
            or {}
        )
        item = resp.get("item") or {}
        return {"item_id": item.get("id"), "status": item.get("status")}

    def update_item_status(
        self, item_id: str, status: str, superseded_by_id: str | None = None
    ) -> dict[str, Any]:
        body: dict[str, Any] = {"status": status}
        if superseded_by_id:
            body["superseded_by_id"] = superseded_by_id
        resp = self._request("PATCH", f"/api/v1/memory/items/{item_id}", body) or {}
        item = resp.get("item") or {}
        return {"item_id": item.get("id"), "status": item.get("status")}

    def archive_item(self, item_id: str) -> dict[str, Any]:
        return self.update_item_status(item_id, "archived")

    def get_item(self, item_id: str) -> dict[str, Any]:
        resp = self._request("GET", f"/api/v1/memory/items/{item_id}") or {}
        item = resp.get("item") if isinstance(resp, dict) else None
        if not isinstance(item, dict):
            raise MemoryClientError("memory item detail returned an invalid response")
        return item

    def set_pinned(self, item_id: str, pinned: bool) -> dict[str, Any]:
        resp = self._request(
            "PATCH", f"/api/v1/memory/items/{item_id}", {"pinned": pinned}
        ) or {}
        item = resp.get("item") or {}
        return {"item_id": item.get("id"), "pinned": item.get("pinned")}

    def pin(
        self, query_or_id: str, pinned: bool = True, *,
        scope_type: str | None = None, scope_id: str | None = None,
    ) -> dict[str, Any]:
        item_id = self.find_item_id(query_or_id, scope_type=scope_type, scope_id=scope_id)
        if not item_id:
            raise MemoryClientError(f"no active memory matched: {query_or_id!r}")
        return self.set_pinned(item_id, pinned)

    def find_item_id(
        self, query: str, *, scope_type: str | None = None, scope_id: str | None = None
    ) -> str | None:
        """Resolve a query to the id of the single best-matching active item."""
        if query.startswith("mem_"):
            return query
        files = self.recall(
            query, limit=1, include_content=False,
            scope_type=scope_type, scope_id=scope_id, max_chars=None,
        )
        return files[0]["id"] if files else None

    def forget(
        self, query_or_id: str, *, scope_type: str | None = None,
        scope_id: str | None = None,
    ) -> dict[str, Any]:
        """Archive the memory matching a query or id (reversible; not recalled)."""
        item_id = self.find_item_id(query_or_id, scope_type=scope_type, scope_id=scope_id)
        if not item_id:
            raise MemoryClientError(f"no active memory matched: {query_or_id!r}")
        result = self.archive_item(item_id)
        result["forgotten"] = item_id
        return result

    def correct(
        self, old_query_or_id: str, new_content: str, *,
        title: str | None = None, summary: str | None = None,
        kind: str = "note", tags: list[str] | None = None,
        scope_type: str = "global_user", scope_id: str | None = None,
        confidence: str | None = None, sensitivity: str | None = None,
        metadata: dict[str, Any] | None = None,
        memory_path: str | None = None,
        sources: list[dict[str, Any]] | None = None,
        source_note: str = "Correction via the metrix-mem client.",
    ) -> dict[str, Any]:
        """Replace a stale fact: write the new one, then supersede the old.

        Implements 'supersede, don't append' — the old item stays as queryable
        history pointing at its replacement; recall returns the new fact.
        """
        old_id = self.find_item_id(
            old_query_or_id, scope_type=scope_type if scope_id else None, scope_id=scope_id
        )
        new = self.remember(
            new_content, title=title, summary=summary, kind=kind, tags=tags,
            scope_type=scope_type, scope_id=scope_id, confidence=confidence,
            sensitivity=sensitivity, promote=True, source_note=source_note, metadata=metadata,
            memory_path=memory_path, sources=sources,
        )
        new_id = new.get("item_id")
        superseded = None
        if old_id and new_id and old_id != new_id:
            self.update_item_status(old_id, "superseded", superseded_by_id=new_id)
            superseded = old_id
        return {"new_item_id": new_id, "superseded": superseded,
                "candidate_id": new.get("candidate_id")}

    def context_digest(
        self, *, projects: Iterable[str] = (), limit: int = 12
    ) -> list[dict[str, Any]]:
        """A compact 'what do you know' briefing for global + project scopes.

        Returns only current, trusted, instruction-safe items (pinned + high
        usefulness first), deduped, for a SessionStart-style briefing. This is
        a prompt-injection boundary, so absent/invalid structural metadata is a
        rejection rather than an optimistic default.
        """
        wanted = [("global_user", None)]
        for p in projects:
            if p:
                wanted.append(("project", p))
        seen: dict[str, dict[str, Any]] = {}
        all_items = self.list_items(limit=200)
        now = datetime.now(timezone.utc)
        for it in all_items:
            structural = {
                "status",
                "trust_tier",
                "instruction_risk",
                "is_latest",
                "valid_from",
                "valid_until",
                "expires_at",
            }
            if not structural.issubset(it):
                continue
            if it.get("status") != "active":
                continue
            if it.get("trust_tier") not in {"owner", "derived_trusted"}:
                continue
            risk = it.get("instruction_risk")
            if risk != "none" and not (
                risk == "high"
                and _memory_timestamp_has_started(it.get("verified_at"), now)
            ):
                continue
            if it.get("is_latest") is not True:
                continue
            if not _memory_timestamp_has_started(it.get("valid_from"), now):
                continue
            if not _memory_timestamp_is_current(it.get("valid_until"), now):
                continue
            if not _memory_timestamp_is_current(it.get("expires_at"), now):
                continue
            scope = it.get("scope", {})
            key = (scope.get("type"), scope.get("id"))
            match = any(
                st == key[0] and (sid is None or sid == key[1])
                for st, sid in wanted
            )
            if match:
                seen.setdefault(it["id"], it)
        ranked = sorted(
            seen.values(),
            key=lambda i: (
                bool(i.get("pinned")),
                float(i.get("usefulness_score") or 0.0),
                i.get("updated_at") or "",
            ),
            reverse=True,
        )
        return [
            {"id": i["id"], "title": i.get("title"), "summary": i.get("summary"),
             "scope": i.get("scope", {}).get("type"), "pinned": i.get("pinned", False)}
            for i in ranked[:limit]
        ]

    def proactive_surface(
        self,
        *,
        files: Iterable[str] = (),
        commands: Iterable[str] = (),
        entities: Iterable[str] = (),
        text: str | None = None,
        project: str | None = None,
        limit: int = 5,
    ) -> dict[str, Any]:
        """EXQ-09 proactive surfacing: given the files/commands/entities in
        play, return the memories worth surfacing unprompted (within a tight
        budget) plus any cross-repo lessons reachable via the entity graph.

        Returns the raw response dict: ``{"surfaced": [...], "transfers": [...],
        "empty_reason": ...}``. Callers dedupe/throttle before showing anything.
        """
        body: dict[str, Any] = {
            "files": [f for f in files if f],
            "commands": [c for c in commands if c],
            "entities": [e for e in entities if e],
            "limit": limit,
        }
        if text:
            body["text"] = text
        if project:
            body["scope"] = {"type": "project", "id": project}
        return self._request("POST", "/api/v1/memory/proactive-surface", body) or {}

    def report_staleness_signal(
        self, item_id: str, *, flag: str | None, reason: str | None = None
    ) -> dict[str, Any]:
        """Flag an item as ``contradicted``/``stale`` (or clear it with
        ``flag=None``). The proactive hook calls this when a surfaced memory
        names a code path it cannot find in the repo it is working in."""
        body: dict[str, Any] = {"flag": flag}
        if reason:
            body["reason"] = reason
        return self._request(
            "POST", f"/api/v1/memory/items/{item_id}/staleness-signal", body
        ) or {}

    def list_candidates(
        self, status: str = "pending", limit: int = 50
    ) -> list[dict[str, Any]]:
        qs = urllib.parse.urlencode({"status": status, "limit": str(limit)})
        resp = self._request("GET", f"/api/v1/memory/candidates?{qs}") or {}
        return resp.get("items", [])

    def reject_candidate(self, candidate_id: str, notes: str | None = None) -> None:
        body = {"notes": notes} if notes else {}
        self._request("POST", f"/api/v1/memory/candidates/{candidate_id}/reject", body)

    def list_items(
        self,
        limit: int = 50,
        *,
        offset: int = 0,
        status: str | None = None,
        scope_type: str | None = None,
    ) -> list[dict[str, Any]]:
        params = {"limit": str(limit), "offset": str(max(0, offset))}
        if status:
            params["status"] = status
        if scope_type:
            params["scope_type"] = scope_type
        qs = urllib.parse.urlencode(params)
        resp = self._request("GET", f"/api/v1/memory/items?{qs}") or {}
        return resp.get("items", [])

    def list_all_items(self, *, page_size: int = 500) -> list[dict[str, Any]]:
        """Page through owner memory for local identity reconciliation."""
        page_size = max(1, min(int(page_size), 500))
        items: list[dict[str, Any]] = []
        offset = 0
        while True:
            params = urllib.parse.urlencode(
                {"limit": str(page_size), "offset": str(offset)}
            )
            resp = self._request("GET", f"/api/v1/memory/items?{params}") or {}
            page = resp.get("items", [])
            if not isinstance(page, list):
                raise MemoryClientError("memory item list returned an invalid response")
            items.extend(item for item in page if isinstance(item, dict))
            total = resp.get("total")
            offset += len(page)
            if not page or (isinstance(total, int) and offset >= total):
                break
            if len(page) < page_size and not isinstance(total, int):
                break
        return items


def _safe_error_detail(exc: urllib.error.HTTPError) -> str:
    try:
        body = exc.read().decode()
        parsed = json.loads(body)
        err = parsed.get("error", {})
        return f"{err.get('code', '')}: {err.get('message', '')}".strip(": ")
    except Exception:
        return ""


def clean_content(content: str | None) -> str:
    """Unwrap the file-memory markdown scaffolding to the bare fact.

    The /memories adapter renders content as a wrapped markdown document
    (frontmatter + ``# Title`` + ``## Summary`` / ``## Content`` / ``## Sources``
    sections). Agents want the body, not the scaffolding — prefer the Content
    section, else Summary, never Sources.
    """
    if not content:
        return ""
    text = content
    if text.startswith("---"):
        parts = text.split("---", 2)
        if len(parts) == 3:
            text = parts[2]
    if "## " not in text:
        return text.strip()
    sections: dict[str, list[str]] = {}
    current: str | None = None
    for line in text.splitlines():
        if line.startswith("## "):
            current = line[3:].strip().lower()
            sections[current] = []
        elif line.startswith("# "):
            continue
        elif current is not None:
            sections[current].append(line)
    for key in ("content", "summary"):
        body = "\n".join(sections.get(key, [])).strip()
        if body:
            return body
    for key, lines in sections.items():
        if key == "sources":
            continue
        body = "\n".join(lines).strip()
        if body:
            return body
    return text.strip()


def _truncate_files(files: list[dict[str, Any]], max_chars: int) -> list[dict[str, Any]]:
    out: list[dict[str, Any]] = []
    remaining = max_chars
    for f in files:
        if remaining <= 0:
            break
        summary = (f.get("summary") or "")[:remaining]
        remaining -= len(summary)
        item = {
            "id": f.get("id"),
            "title": f.get("title"),
            "summary": summary,
        }
        content = clean_content(f.get("content"))
        # Only attach content when it adds material beyond the summary.
        if content and len(content) > len(summary) + 40 and remaining > 0:
            item["content"] = content[:remaining]
            remaining -= len(item["content"])
        out.append(item)
    return out


def _project_scope_candidate(value: str | None) -> str | None:
    """Return a safe scope id or reject path-like/junk derivations."""
    candidate = (value or "").strip().removesuffix(".git").strip().lower()
    if (
        not candidate
        or candidate in {".", ".."}
        or os.path.isabs(candidate)
        or "/" in candidate
        or "\\" in candidate
        or "\x00" in candidate
    ):
        return None
    return candidate


def detect_project_scope(cwd: str | None = None) -> str | None:
    """Stable project id for the current git repo, identical across worktrees.

    Derived from the remote URL (``owner/repo`` → ``repo``) so every worktree,
    clone, and the main checkout of the same repo share one project memory.
    Falls back to the common git dir's parent name, then the toplevel name.
    """
    import subprocess

    # Hook payloads may carry a relative cwd such as "..". Resolve it before
    # combining Git's relative --git-common-dir output; otherwise Path("../.git")
    # has the literal parent name "..", which previously escaped as scope_id.
    wd = os.path.abspath(os.path.expanduser(cwd or os.getcwd()))

    def _git(*args: str) -> str | None:
        try:
            r = subprocess.run(
                ["git", *args], cwd=wd, capture_output=True, text=True, timeout=3
            )
            return r.stdout.strip() if r.returncode == 0 and r.stdout.strip() else None
        except Exception:
            return None

    remote = _git("config", "--get", "remote.origin.url")
    if remote:
        name = remote.rstrip("/\\").replace("\\", "/").rsplit("/", 1)[-1]
        name = name.rsplit(":", 1)[-1]
        candidate = _project_scope_candidate(name)
        if candidate:
            return candidate
    # Worktrees share one common dir; its parent is the canonical repo dir.
    common = _git("rev-parse", "--git-common-dir")
    if common:
        p = Path(common).expanduser()
        if not p.is_absolute():
            p = Path(wd) / p
        p = p.resolve(strict=False)
        if p.name == ".git":
            candidate = _project_scope_candidate(p.parent.name)
            if candidate:
                return candidate
    top = _git("rev-parse", "--show-toplevel")
    if top:
        return _project_scope_candidate(Path(top).resolve(strict=False).name)
    return _project_scope_candidate(Path(wd).name) if common else None


@dataclass(frozen=True)
class LocalMemoryFile:
    """One Claude Code file-memory record normalized for owner ingestion."""

    path: Path
    stable_path: str
    project_slug: str
    scope_id: str
    title: str
    summary: str
    content: str
    memory_type: str
    kind: str
    tags: tuple[str, ...]
    content_sha256: str
    source_sha256: str


@dataclass(frozen=True)
class LocalMemoryPlan:
    """A read-only reconciliation decision for one local memory path."""

    path: str
    scope_id: str | None
    action: str
    record: LocalMemoryFile | None = None
    existing_item_id: str | None = None
    duplicate_item_ids: tuple[str, ...] = ()
    reason: str | None = None

    def public(self) -> dict[str, Any]:
        value: dict[str, Any] = {
            "path": self.path,
            "scope": self.scope_id,
            "action": self.action,
        }
        if self.existing_item_id:
            value["existing_item_id"] = self.existing_item_id
        if self.reason:
            value["reason"] = self.reason
        return value


def _yaml_scalar(value: str) -> str:
    """Decode the small scalar subset emitted by Claude's memory writer."""
    value = value.strip()
    if len(value) >= 2 and value[0] == value[-1] == '"':
        try:
            parsed = json.loads(value)
            return parsed if isinstance(parsed, str) else value
        except json.JSONDecodeError:
            return value[1:-1]
    if len(value) >= 2 and value[0] == value[-1] == "'":
        return value[1:-1].replace("''", "'")
    return value


def _local_memory_frontmatter(text: str) -> tuple[dict[str, str], str]:
    lines = text.replace("\r\n", "\n").replace("\r", "\n").split("\n")
    if not lines or lines[0].strip() != "---":
        return {}, text.strip()
    closing = next(
        (index for index, line in enumerate(lines[1:], start=1) if line.strip() == "---"),
        None,
    )
    if closing is None:
        return {}, text.strip()
    values: dict[str, str] = {}
    in_metadata = False
    for raw in lines[1:closing]:
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        indent = len(raw) - len(raw.lstrip(" "))
        key, separator, value = raw.strip().partition(":")
        if not separator:
            continue
        if indent == 0:
            in_metadata = key == "metadata"
            if key in {"name", "description"}:
                values[key] = _yaml_scalar(value)
        elif in_metadata and key == "type":
            values["type"] = _yaml_scalar(value).lower()
    return values, "\n".join(lines[closing + 1 :]).strip()


def _humanize_local_memory_name(value: str) -> str:
    human = _re.sub(r"[-_]+", " ", value).strip()
    human = _re.sub(r"\s+", " ", human)
    if not human:
        return "Local memory"
    return human[0].upper() + human[1:]


def _escape_local_memory_controls(value: str) -> str:
    """Preserve PostgreSQL-incompatible controls as visible Unicode escapes."""
    return "".join(
        character
        if character in "\n\t" or (ord(character) >= 32 and ord(character) != 127)
        else f"\\u{ord(character):04x}"
        for character in value
    )


def _grouped_sha256(value: str) -> str:
    """Store a digest without making the secret scanner treat it as a token."""
    return "sha256:" + ":".join(value[index : index + 8] for index in range(0, 64, 8))


def _ungroup_sha256(value: Any) -> str | None:
    if not isinstance(value, str):
        return None
    compact = value.removeprefix("sha256:").replace(":", "")
    return compact if _SHA256_HEX_RE.fullmatch(compact) else None


def _claude_projects_root() -> Path:
    configured = os.environ.get("METRIX_CLAUDE_PROJECTS_DIR")
    return Path(configured).expanduser() if configured else Path.home() / ".claude" / "projects"


def _claude_slug_for_path(path: Path) -> str:
    return str(path.expanduser().resolve(strict=False)).replace(os.sep, "-")


def _decode_claude_project_slug(slug: str) -> Path | None:
    """Resolve Claude's slash-to-dash slug against real directory names.

    Hyphens inside a repository name make blind string replacement ambiguous.
    Walking only matching directory-name prefixes recovers paths such as
    ``-home-user-dev-example-project`` without guessing where to split them.
    """
    remaining = slug.lstrip("-")
    if not remaining:
        return Path("/")

    def walk(parent: Path, suffix: str, depth: int) -> Path | None:
        if depth > 24:
            return None
        try:
            children = sorted(
                (child for child in parent.iterdir() if child.is_dir()),
                key=lambda child: (-len(child.name), child.name),
            )
        except OSError:
            return None
        for child in children:
            if suffix == child.name:
                return child
            prefix = f"{child.name}-"
            if suffix.startswith(prefix):
                resolved = walk(child, suffix[len(prefix) :], depth + 1)
                if resolved is not None:
                    return resolved
        return None

    return walk(Path("/"), remaining, 0)


def local_memory_scope(memory_dir: Path) -> tuple[str | None, str]:
    project_slug = memory_dir.resolve(strict=False).parent.name
    project_path = _decode_claude_project_slug(project_slug)
    scope = detect_project_scope(str(project_path)) if project_path is not None else None
    if scope is None and project_path is not None:
        scope = _project_scope_candidate(project_path.name)
    return scope, project_slug


def discover_local_memory_dirs(
    directory: str | Path | None = None,
    *,
    all_projects: bool = False,
    cwd: str | None = None,
) -> list[Path]:
    """Find the requested Claude memory directory without relying on worktree paths."""
    root = _claude_projects_root()
    if directory is not None and all_projects:
        raise MemoryClientError("--dir and --all-projects cannot be combined")
    if directory is not None:
        requested = Path(directory).expanduser().resolve(strict=False)
        candidates = (
            [requested]
            if requested.name == "memory"
            else [
                root / _claude_slug_for_path(requested) / "memory",
                requested / "memory",
            ]
        )
        for candidate in candidates:
            if candidate.is_dir():
                return [candidate.resolve()]
        raise MemoryClientError("local memory directory does not exist")

    available = sorted(path.resolve() for path in root.glob("*/memory") if path.is_dir())
    if all_projects:
        return available
    current_scope = detect_project_scope(cwd)
    if not current_scope:
        raise MemoryClientError(
            "could not infer the current project; pass --dir or --all-projects"
        )
    matches = [path for path in available if local_memory_scope(path)[0] == current_scope]
    if not matches:
        raise MemoryClientError(
            f"no Claude local-memory directory matched project {current_scope!r}; pass --dir"
        )
    # Prefer the established directory with the most records when multiple
    # worktrees/clones of one remote map to the same project scope.
    return [
        max(
            matches,
            key=lambda path: sum(
                1 for item in path.glob("*.md") if item.name != "MEMORY.md"
            ),
        )
    ]


def parse_local_memory_file(path: str | Path, scope_id: str | None = None) -> LocalMemoryFile:
    source = Path(path).expanduser().resolve(strict=False)
    if source.name == "MEMORY.md":
        raise MemoryClientError("MEMORY.md is an index and is never ingested")
    if source.suffix.lower() != ".md" or not source.is_file():
        raise MemoryClientError("local memory path is not a markdown file")
    try:
        raw = source.read_text(encoding="utf-8")
    except (OSError, UnicodeError) as exc:
        raise MemoryClientError("local memory file is not readable UTF-8") from exc
    frontmatter, content = _local_memory_frontmatter(raw)
    content = _escape_local_memory_controls(content)
    if not content:
        raise MemoryClientError("local memory file has no body")
    if len(content) > LOCAL_MEMORY_CONTENT_LIMIT:
        raise MemoryClientError("local memory body exceeds the 20,000 character limit")
    project_slug = source.parent.resolve(strict=False).parent.name
    if scope_id:
        scope = _project_scope_candidate(scope_id)
    else:
        scope, project_slug = local_memory_scope(source.parent)
    if not scope:
        raise MemoryClientError("could not map local memory to a project scope")
    heading = next(
        (
            match.group(1).strip()
            for line in content.splitlines()
            if (match := _re.match(r"^#{1,3}\s+(.+?)\s*$", line))
        ),
        "",
    )
    title_source = frontmatter.get("name") or heading or source.stem
    title = _escape_local_memory_controls(
        _humanize_local_memory_name(title_source)
    )[:LOCAL_MEMORY_TITLE_LIMIT]
    summary = _escape_local_memory_controls(
        (frontmatter.get("description") or "").strip()
    )[:LOCAL_MEMORY_SUMMARY_LIMIT]
    memory_type = frontmatter.get("type", "project").strip().lower() or "project"
    kind = "semantic" if memory_type in {"project", "reference"} else "note"
    tags = (memory_type,) if memory_type in {"feedback", "project", "reference", "user"} else ()
    return LocalMemoryFile(
        path=source,
        stable_path=str(source),
        project_slug=project_slug,
        scope_id=scope,
        title=title,
        summary=summary,
        content=content,
        memory_type=memory_type,
        kind=kind,
        tags=tags,
        content_sha256=hashlib.sha256(content.encode("utf-8")).hexdigest(),
        source_sha256=hashlib.sha256(raw.encode("utf-8")).hexdigest(),
    )


def _local_memory_metadata(record: LocalMemoryFile) -> dict[str, Any]:
    return {
        "schema_version": LOCAL_MEMORY_INGEST_SCHEMA_VERSION,
        "local_memory_path": record.stable_path,
        "local_memory_content_sha256": _grouped_sha256(record.content_sha256),
        "local_memory_source_sha256": _grouped_sha256(record.source_sha256),
        "local_memory_project_slug": record.project_slug,
        "local_memory_type": record.memory_type,
    }


def _local_memory_candidate(record: LocalMemoryFile) -> dict[str, Any]:
    return {
        "title": record.title,
        "summary": record.summary,
        "content": record.content,
        "kind": record.kind,
        "tags": list(record.tags),
        "metadata": _local_memory_metadata(record),
        "sources": [
            {
                "type": "manual",
                "id": record.stable_path,
                "excerpt_ref": record.stable_path,
                "evidence_note": "Owner-authored Claude Code local memory file.",
            }
        ],
    }


def _local_memory_item_index(items: Iterable[dict[str, Any]]) -> dict[str, list[dict[str, Any]]]:
    index: dict[str, list[dict[str, Any]]] = {}
    for item in items:
        metadata = item.get("metadata")
        path = metadata.get("local_memory_path") if isinstance(metadata, dict) else None
        if isinstance(path, str) and path:
            index.setdefault(path, []).append(item)
    for rows in index.values():
        rows.sort(key=lambda item: str(item.get("updated_at") or ""), reverse=True)
    return index


def _plan_local_memory_record(
    record: LocalMemoryFile,
    existing: list[dict[str, Any]],
    *,
    include_user: bool,
) -> LocalMemoryPlan:
    if record.memory_type == "user" and not include_user:
        return LocalMemoryPlan(
            record.stable_path, record.scope_id, "skip_user", record=record,
            reason="pass --include-user to ingest user memory",
        )
    candidate = _local_memory_candidate(record)
    leak = scan_structure_for_secret(candidate)
    if leak:
        return LocalMemoryPlan(
            record.stable_path, record.scope_id, "skip_secret", record=record,
            reason=f"secret guard rejected {leak}",
        )
    active = [item for item in existing if item.get("status") == "active"]
    current = active[0] if active else (existing[0] if existing else None)
    duplicates = tuple(
        str(item["id"])
        for item in active[1:]
        if isinstance(item.get("id"), str)
    )
    if current is None:
        return LocalMemoryPlan(
            record.stable_path, record.scope_id, "create", record=record,
        )
    metadata = current.get("metadata") if isinstance(current.get("metadata"), dict) else {}
    source_sha = _ungroup_sha256(metadata.get("local_memory_source_sha256"))
    unchanged = (
        current.get("status") == "active"
        and source_sha == record.source_sha256
        and current.get("title") == record.title
        and current.get("kind") == record.kind
        # The Hub appends structural adapter/kind tags (for example ``mcp``
        # and ``note``). Local identity only owns its frontmatter type tag, so
        # treat those server-authored additions as an unchanged superset.
        and set(record.tags).issubset(
            set(current.get("tags") or [])
            if isinstance(current.get("tags"), list)
            else set()
        )
        and (current.get("scope") or {}).get("type") == "project"
        and (current.get("scope") or {}).get("id") == record.scope_id
    )
    action = "unchanged" if unchanged and not duplicates else "correct"
    return LocalMemoryPlan(
        record.stable_path,
        record.scope_id,
        action,
        record=record,
        existing_item_id=str(current.get("id")) if current.get("id") else None,
        duplicate_item_ids=duplicates,
    )


def plan_local_memory_ingest(
    client: MemoryClient,
    memory_dirs: Iterable[str | Path],
    *,
    include_user: bool = False,
    include_deletions: bool = True,
) -> list[LocalMemoryPlan]:
    """Classify every local file and prior twin without mutating the Hub."""
    directories = [Path(directory).expanduser().resolve(strict=False) for directory in memory_dirs]
    index = _local_memory_item_index(client.list_all_items())
    plans: list[LocalMemoryPlan] = []
    seen: set[str] = set()
    for directory in directories:
        scope_id, _ = local_memory_scope(directory)
        for path in sorted(directory.glob("*.md")):
            if path.name == "MEMORY.md":
                continue
            stable = str(path.resolve(strict=False))
            seen.add(stable)
            try:
                record = parse_local_memory_file(path, scope_id=scope_id)
            except MemoryClientError as exc:
                plans.append(
                    LocalMemoryPlan(stable, scope_id, "skip_invalid", reason=str(exc))
                )
                continue
            plans.append(
                _plan_local_memory_record(
                    record, index.get(record.stable_path, []), include_user=include_user
                )
            )
    if include_deletions:
        for stable_path, items in sorted(index.items()):
            local_path = Path(stable_path).expanduser().resolve(strict=False)
            if stable_path in seen or local_path.name == "MEMORY.md" or local_path.exists():
                continue
            if not any(
                local_path == directory or directory in local_path.parents
                for directory in directories
            ):
                continue
            for item in items:
                if item.get("status") == "active" and isinstance(item.get("id"), str):
                    plans.append(
                        LocalMemoryPlan(
                            stable_path,
                            (item.get("scope") or {}).get("id"),
                            "archive",
                            existing_item_id=item["id"],
                        )
                    )
    return plans


def apply_local_memory_plan(client: MemoryClient, plan: LocalMemoryPlan) -> dict[str, Any]:
    """Apply one precomputed local-memory action through owner REST routes."""
    if plan.action in {"unchanged", "skip_user", "skip_secret", "skip_invalid"}:
        return plan.public()
    if plan.action == "archive":
        if not plan.existing_item_id:
            raise MemoryClientError("archive plan has no memory item id")
        result = client.archive_item(plan.existing_item_id)
        return {**plan.public(), "result": "archived", **result}
    record = plan.record
    if record is None:
        raise MemoryClientError("write plan has no local memory record")
    candidate = _local_memory_candidate(record)
    common = {
        "title": record.title,
        "summary": record.summary or None,
        "kind": record.kind,
        "tags": list(record.tags),
        "scope_type": "project",
        "scope_id": record.scope_id,
        "confidence": "confirmed",
        "sensitivity": "internal",
        "promote": True,
        "metadata": candidate["metadata"],
        "memory_path": f"local-memory/{record.scope_id}/{record.path.name}",
        "sources": candidate["sources"],
        "source_note": "Owner-authored Claude Code local memory file.",
    }
    if plan.action == "correct" and plan.existing_item_id:
        result = client.correct(
            plan.existing_item_id,
            record.content,
            **{key: value for key, value in common.items() if key != "promote"},
        )
        applied = "corrected"
    else:
        result = client.remember(record.content, **common)
        applied = "created"
    protected = {result.get("item_id"), result.get("new_item_id")}
    archived_duplicates = 0
    for duplicate_id in plan.duplicate_item_ids:
        if duplicate_id not in protected:
            client.archive_item(duplicate_id)
            archived_duplicates += 1
    return {
        **plan.public(),
        "result": applied,
        "item_id": result.get("item_id") or result.get("new_item_id"),
        "archived_duplicates": archived_duplicates,
    }


def ingest_local_memories(
    client: MemoryClient,
    memory_dirs: Iterable[str | Path],
    *,
    include_user: bool = False,
    dry_run: bool = False,
    include_deletions: bool = True,
    max_attempts: int = 5,
) -> list[dict[str, Any]]:
    plans = plan_local_memory_ingest(
        client,
        memory_dirs,
        include_user=include_user,
        include_deletions=include_deletions,
    )
    if dry_run:
        return [plan.public() for plan in plans]
    retry_base = max(
        0.0, float(os.environ.get("METRIX_LOCAL_MEMORY_RETRY_BASE_SECONDS", "2"))
    )
    interval = max(
        0.0, float(os.environ.get("METRIX_LOCAL_MEMORY_INGEST_INTERVAL_SECONDS", "0.1"))
    )
    results = []
    for plan in plans:
        for attempt in range(max(1, max_attempts)):
            try:
                result = apply_local_memory_plan(client, plan)
                results.append(result)
                if result.get("result") in {"created", "corrected", "archived"} and interval:
                    time.sleep(interval)
                break
            except MemoryClientError as exc:
                message = str(exc).lower()
                transient = any(
                    marker in message
                    for marker in (
                        "http 429",
                        "http 500",
                        "http 502",
                        "http 503",
                        "http 504",
                        "cannot reach hub api",
                        "database_unavailable",
                    )
                )
                if not transient or attempt + 1 >= max(1, max_attempts):
                    raise
                time.sleep(retry_base * (2 ** attempt))
    return results


def sync_local_memory_path(
    client: MemoryClient,
    path: str | Path,
    *,
    include_user: bool = False,
    known_item_id: str | None = None,
) -> list[dict[str, Any]]:
    """Synchronize one hook-reported path, archiving its twin when deleted."""
    local_path = Path(path).expanduser().resolve(strict=False)
    if local_path.name == "MEMORY.md" or local_path.suffix.lower() != ".md":
        return []
    if local_path.exists():
        record = parse_local_memory_file(local_path)
        scope_id = record.scope_id
        title = record.title
    else:
        scope_id, _ = local_memory_scope(local_path.parent)
        if not scope_id:
            return []
        title = _humanize_local_memory_name(local_path.stem)[:LOCAL_MEMORY_TITLE_LIMIT]
        record = None
    # A PostToolUse hook must not page the entire owner corpus. Exact quoted
    # title + stem recall is bounded, then local path metadata supplies the
    # authoritative identity check. The one-shot CLI retains the exhaustive
    # paged index because it also reconciles deletions across a whole tree.
    existing: list[dict[str, Any]] = []
    if known_item_id and known_item_id.startswith("mem_"):
        try:
            known = client.get_item(known_item_id)
        except MemoryClientError as exc:
            if "http 404" not in str(exc).lower():
                raise
        else:
            metadata = known.get("metadata")
            if (
                isinstance(metadata, dict)
                and metadata.get("local_memory_path") == str(local_path)
            ):
                existing.append(known)
    recalled = (
        []
        if existing
        else client.recall(
            f'"{title}" {local_path.stem}',
            limit=20,
            include_content=False,
            scope_type="project",
            scope_id=scope_id,
            max_chars=None,
        )
    )
    recalled_twins = [
        item
        for item in recalled
        if isinstance(item.get("metadata"), dict)
        and item["metadata"].get("local_memory_path") == str(local_path)
    ]
    seen_ids = {item.get("id") for item in existing}
    existing.extend(item for item in recalled_twins if item.get("id") not in seen_ids)
    if not local_path.exists():
        results = []
        for item in existing:
            if item.get("status") == "active" and isinstance(item.get("id"), str):
                result = client.archive_item(item["id"])
                results.append({"path": str(local_path), "result": "archived", **result})
        return results
    if record is None:
        return []
    plan = _plan_local_memory_record(record, existing, include_user=include_user)
    return [apply_local_memory_plan(client, plan)]
