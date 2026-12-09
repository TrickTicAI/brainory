"""Metrix 2f02e08c handoff redaction, without administrative transport."""
import re as _re
import math
import json
from pathlib import Path
from typing import Any
_SECRET_PATTERNS = [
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
            r"(?i)\b(?:postgres(?:ql)?|mysql|mariadb|mongodb|redis)"
            r"://[^\s:/@]+:[^\s/@]+@"
        ),
        "credential URL",
        "credential_url",
    ),
]


# One syntax definition for this redactor and the Rust write backstop.
_SYNTAX = {name: _re.compile(pattern) for name, pattern in
           json.loads(Path(__file__).with_name("secret-syntax.json").read_text()).items()}


def _has_credential_value(value):
    value = value.strip("\"'`")
    return bool(value) and not _SYNTAX["reference"].fullmatch(value)


def _credential_spans(text):
    spans = [(m.start(), m.end(), "private key", "private_credential")
             for m in _SYNTAX["private_key"].finditer(text)]
    offset = 0
    while match := _SYNTAX["assignment"].search(text, offset):
        # Rescan the explanation after a negated label, including embedded assignments.
        offset = match.start("value")
        if match["separator"] == ":" and _SYNTAX["negated_prefix"].search(text[:match.start()]):
            continue
        if _has_credential_value(match["value"]):
            spans.append((match.start(), match.end(), "credential assignment", "assigned_credential"))
            offset = match.end()
    for match in _SYNTAX["bearer"].finditer(text):
        if _has_credential_value(match["value"]):
            spans.append((match.start(), match.end(), "auth header", "bearer_credential"))
    return spans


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


_ENV_NAME_RE = _re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
_PATH_RE = _re.compile(r"(?:/|~/|\./|\.\./)[A-Za-z0-9._/-]*")


def _entropy_parts(token: str, offset: int):
    """Mirror crates/memory secrets::entropy_parts: judge an env-style NAME=
    apart from its value and a filesystem path one segment at a time, so
    LD_LIBRARY_PATH=/opt/pg/lib/x86_64-linux-gnu is not an encoded key."""
    name, sep, value = token.partition("=")
    if sep and _ENV_NAME_RE.fullmatch(name) and value.lstrip("="):
        yield offset, name
        offset, token = offset + len(name) + 1, value
    root = next((r for r in ("/", "~/", "./", "../") if token.startswith(r)), None)
    if (
        root
        and _PATH_RE.fullmatch(token)
        and len([s for s in token[len(root):].split("/") if s]) >= 2
    ):
        position = offset
        for segment in token.split("/"):
            if segment:
                yield position, segment
            position += len(segment) + 1
    else:
        yield offset, token


def _entropy_secret_spans(text: str) -> list[tuple[int, int, str, str]]:
    spans = []
    for match in _re.finditer(r"[A-Za-z0-9_./+=-]{40,}", text or ""):
        for start, token in _entropy_parts(match.group(0), match.start()):
            if len(token) < 40:
                continue
            _entropy_span(spans, start, start + len(token), token)
    return spans


def _entropy_span(spans, start, end, token):
    if (
        len(token) >= 64
        and all(character in "0123456789abcdefABCDEF" for character in token)
        and _shannon_entropy(token) >= 3.6
    ):
        spans.append((start, end, "high entropy token", "opaque_credential"))
    elif (
        any(character.islower() for character in token)
        and any(character.isupper() for character in token)
        and any(character.isdigit() for character in token)
        and _shannon_entropy(token) >= 4.3
    ):
        spans.append((start, end, "high entropy token", "opaque_credential"))


def _secret_spans(text: str) -> list[tuple[int, int, str, str]]:
    candidates = [
        (match.start(), match.end(), label, marker)
        for pattern, label, marker in _SECRET_PATTERNS
        for match in pattern.finditer(text or "")
    ]
    candidates.extend(_credential_spans(text or ""))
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
