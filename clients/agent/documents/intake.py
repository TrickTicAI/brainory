"""Prepare one complete document before asking the authority to commit excerpts.

No input bytes or extracted text are put in an outbox. The authority must admit
the source before each read and again after extraction; its batch endpoint
rechecks the same policy and stores all excerpts in one transaction.
"""
from __future__ import annotations

import hashlib
from contextlib import contextmanager
from html.parser import HTMLParser
import http.client
import ipaddress
import os
from pathlib import Path
import re
import resource
import shutil
import signal
import socket
import ssl
import stat
import subprocess
import tempfile
import threading
import time
from urllib.parse import parse_qsl, urlsplit, urlunsplit

from capture.redaction import scan_for_secret

MAX_SOURCE_BYTES = 5 * 1024 * 1024
MAX_TEXT_CHARS = 500_000
MAX_TEXT_BYTES = 2 * 1024 * 1024
MIN_CHUNK_CHARS = 500
MAX_CHUNK_CHARS = 1900
MAX_CHUNKS = 300
FETCH_TIMEOUT = 30
PDF_TIMEOUT = 60


class DocumentError(Exception):
    """Safe, actionable intake failure without source content."""


@contextmanager
def _download_deadline():
    """Bound DNS, connect, headers and body in the CLI's main thread."""
    if threading.current_thread() is not threading.main_thread() or signal.getitimer(signal.ITIMER_REAL)[0]:
        yield
        return
    previous = signal.getsignal(signal.SIGALRM)
    def timed_out(*_):
        raise DocumentError("Document download timed out; retry a smaller public source.")
    signal.signal(signal.SIGALRM, timed_out)
    signal.setitimer(signal.ITIMER_REAL, FETCH_TIMEOUT)
    try:
        yield
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)


class _HtmlText(HTMLParser):
    ignored = {"script", "style", "noscript", "svg"}
    blocks = {"article", "blockquote", "br", "div", "h1", "h2", "h3", "h4", "h5", "h6", "header", "li", "main", "ol", "p", "pre", "section", "table", "td", "th", "tr", "ul"}

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.parts: list[str] = []
        self.depth = 0
        self.in_title = False
        self.title = ""

    def handle_starttag(self, tag, attrs):
        if tag in self.ignored:
            self.depth += 1
        elif not self.depth:
            if tag == "title":
                self.in_title = True
            if tag in self.blocks:
                self.parts.append("\n")

    def handle_endtag(self, tag):
        if tag in self.ignored:
            self.depth = max(0, self.depth - 1)
        elif not self.depth:
            if tag == "title":
                self.in_title = False
            if tag in self.blocks:
                self.parts.append("\n")

    def handle_data(self, data):
        if not self.depth:
            if self.in_title:
                self.title = f"{self.title} {data}".strip()
            self.parts.append(data)


def _normal(text: str) -> str:
    text = text.replace("\r\n", "\n").replace("\r", "\n").replace("\f", "\n\n")
    text = "".join(c for c in text if c in "\n\t" or ord(c) >= 32)
    text = re.sub(r"[ \t]+\n|\n[ \t]+", "\n", text)
    return re.sub(r"\n{3,}", "\n\n", text).strip()


def _decode(payload: bytes) -> str:
    try:
        return payload.decode("utf-8-sig")
    except UnicodeDecodeError as exc:
        raise DocumentError("Document text is not UTF-8; convert it or use PDF input.") from exc


def _pdf(payload: bytes) -> str:
    executable = shutil.which("pdftotext")
    if not executable:
        raise DocumentError("PDF intake requires pdftotext (poppler-utils).")
    with tempfile.TemporaryDirectory(prefix="rs-memory-pdf-") as directory:
        source = Path(directory) / "input.pdf"
        output = Path(directory) / "output.txt"
        source.write_bytes(payload)

        def limits():
            resource.setrlimit(resource.RLIMIT_CPU, (PDF_TIMEOUT, PDF_TIMEOUT))
            resource.setrlimit(resource.RLIMIT_FSIZE, (MAX_TEXT_BYTES, MAX_TEXT_BYTES))
            resource.setrlimit(resource.RLIMIT_AS, (256 * 1024 * 1024, 256 * 1024 * 1024))

        try:
            process = subprocess.Popen(
                [executable, "-layout", str(source), str(output)],
                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL, start_new_session=True, preexec_fn=limits,
            )
        except OSError as exc:
            raise DocumentError("PDF extraction could not start; check pdftotext installation.") from exc
        try:
            process.communicate(timeout=PDF_TIMEOUT)
        except subprocess.TimeoutExpired as exc:
            os.killpg(process.pid, signal.SIGKILL)
            process.communicate()
            raise DocumentError("PDF extraction timed out; try a smaller document.") from exc
        if process.returncode or not output.exists() or output.stat().st_size > MAX_TEXT_BYTES:
            raise DocumentError("PDF extraction failed or exceeded its output limit.")
        return _decode(output.read_bytes())


class _PinnedHttp(http.client.HTTPConnection):
    def __init__(self, host: str, port: int, address: str, tls: bool):
        super().__init__(host, port, timeout=FETCH_TIMEOUT)
        self.address = address
        self.tls = tls

    def connect(self):
        sock = socket.create_connection((self.address, self.port), FETCH_TIMEOUT)
        self.sock = ssl.create_default_context().wrap_socket(sock, server_hostname=self.host) if self.tls else sock


def _public_addresses(host: str, port: int) -> list[str]:
    try:
        answers = socket.getaddrinfo(host, port, type=socket.SOCK_STREAM)
        addresses = sorted({answer[4][0] for answer in answers})
    except OSError as exc:
        raise DocumentError("Document host could not be resolved.") from exc
    if not addresses or any(not ipaddress.ip_address(ip).is_global for ip in addresses):
        raise DocumentError("Document URL resolves to a private or reserved address.")
    return addresses


def _url(source: str) -> tuple[str, str, str]:
    try:
        parsed = urlsplit(source)
        host = parsed.hostname
        port = parsed.port or (443 if parsed.scheme == "https" else 80)
    except ValueError as exc:
        raise DocumentError("Invalid document URL.") from exc
    if parsed.scheme not in ("http", "https") or not host or parsed.username or parsed.password:
        raise DocumentError("Use an HTTP(S) URL without embedded credentials.")
    if scan_for_secret(source):
        raise DocumentError("Document URL appears to contain a credential.")
    for name, _ in parse_qsl(parsed.query, keep_blank_values=True):
        if re.search(r"(?:token|key|secret|auth|password|sig|credential|session)", name, re.I):
            raise DocumentError("Document URL query appears to contain a credential.")
    ref = urlunsplit((parsed.scheme, parsed.netloc, parsed.path or "/", parsed.query, ""))
    return ref, host, str(port)


def _fetch(source: str) -> tuple[bytes, str]:
    deadline = time.monotonic() + FETCH_TIMEOUT
    parsed = urlsplit(source)
    _, host, port_text = _url(source)
    port = int(port_text)
    address = _public_addresses(host, port)[0]
    conn = _PinnedHttp(host, port, address, parsed.scheme == "https")
    try:
        path = (parsed.path or "/") + (f"?{parsed.query}" if parsed.query else "")
        conn.request("GET", path, headers={"Host": parsed.netloc, "User-Agent": "Remote-Session-memory-document/1", "Accept-Encoding": "identity"})
        response = conn.getresponse()
        if 300 <= response.status < 400:
            raise DocumentError("Document URL redirected; provide the final public URL explicitly.")
        if response.status != 200:
            raise DocumentError(f"Document URL returned HTTP {response.status}.")
        length = response.getheader("Content-Length")
        if length and length.isdecimal() and int(length) > MAX_SOURCE_BYTES:
            raise DocumentError("Document exceeds the 5 MiB intake limit.")
        content_type = (response.getheader("Content-Type") or "").split(";", 1)[0].lower()
        chunks = []
        size = 0
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise DocumentError("Document download timed out; retry a smaller public source.")
            conn.sock.settimeout(remaining)
            part = response.read1(min(64 * 1024, MAX_SOURCE_BYTES + 1 - size))
            if not part:
                break
            size += len(part)
            if size > MAX_SOURCE_BYTES:
                raise DocumentError("Document exceeds the 5 MiB intake limit.")
            chunks.append(part)
        return b"".join(chunks), content_type
    except (OSError, ssl.SSLError, http.client.HTTPException) as exc:
        raise DocumentError("Document download failed; check the public URL and retry.") from exc
    finally:
        conn.close()


def _path(source: str, root: str) -> Path:
    try:
        root_path = Path(root).expanduser().resolve(strict=True)
        path = Path(source).expanduser().resolve(strict=True)
    except OSError as exc:
        raise DocumentError("Document path or source root is unavailable.") from exc
    if not path.is_relative_to(root_path) or not path.is_file():
        raise DocumentError("Document path is outside the selected source root or is not a file.")
    return path


def _read(path: Path) -> bytes:
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except OSError as exc:
        raise DocumentError("Document file changed or cannot be read; select it again.") from exc
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_size > MAX_SOURCE_BYTES:
            raise DocumentError("Document is not a regular file or exceeds 5 MiB.")
        with os.fdopen(fd, "rb", closefd=False) as stream:
            try:
                data = stream.read(MAX_SOURCE_BYTES + 1)
            except OSError as exc:
                raise DocumentError("Document file changed while reading; select it again.") from exc
        if len(data) > MAX_SOURCE_BYTES:
            raise DocumentError("Document exceeds the 5 MiB intake limit.")
        return data
    finally:
        os.close(fd)


def prepare_document(source: str, root: str | None, admit, chunk_chars: int = 1800) -> dict:
    """admit(kind, ref) must synchronously check current authority policy."""
    if not MIN_CHUNK_CHARS <= chunk_chars <= MAX_CHUNK_CHARS:
        raise DocumentError("Chunk size must be between 500 and 1900 characters.")
    is_url = urlsplit(source).scheme.lower() in ("http", "https")
    if is_url:
        ref, _, _ = _url(source)
        kind = "url"
        title = Path(urlsplit(source).path).name or urlsplit(source).hostname or "Document"
        suffix = Path(urlsplit(source).path).suffix.lower()
    else:
        if root is None:
            raise DocumentError("Select a source root for a local document (--root).")
        path = _path(source, root)
        ref, kind, title, suffix = str(path), "path", path.name, path.suffix.lower()
    if len(ref.encode()) > 600 or any(ord(c) < 32 for c in ref):
        raise DocumentError("Document source label is too long or contains control characters.")
    admit(kind, ref)
    if is_url:
        with _download_deadline():
            payload, content_type = _fetch(source)
    else:
        payload, content_type = _read(path), ""
    admit(kind, ref)
    if suffix == ".pdf" or content_type == "application/pdf":
        text, media = _pdf(payload), "pdf"
    elif is_url and (content_type in ("text/html", "application/xhtml+xml") or suffix in (".html", ".htm")):
        parser = _HtmlText()
        parser.feed(_decode(payload))
        parser.close()
        text, media = "".join(parser.parts), "html"
        title = parser.title or title
    elif suffix in (".md", ".markdown") or content_type in ("text/markdown", "text/x-markdown"):
        text, media = _decode(payload), "markdown"
    elif suffix in (".txt", "") or content_type.startswith("text/"):
        text, media = _decode(payload), "text"
    else:
        raise DocumentError("Unsupported document type; use text, Markdown, PDF or an HTML URL.")
    text = _normal(text)
    if not text or len(text) > MAX_TEXT_CHARS or len(text.encode()) > MAX_TEXT_BYTES:
        raise DocumentError("Extracted document is empty or exceeds the text limit.")
    title = " ".join(title.split())
    if scan_for_secret(text) or scan_for_secret(title) or scan_for_secret(ref):
        raise DocumentError("Document contains a possible credential; remove it before intake.")
    # The complete text has been validated before any durable write or chunking.
    admit(kind, ref)
    return {"version": 1, "source_kind": kind, "source_ref": ref,
            "media_type": media, "title": title[:220], "source_sha256": hashlib.sha256(payload).hexdigest(),
            "text": text, "chunk_chars": chunk_chars, "review_policy": "owner_required"}
