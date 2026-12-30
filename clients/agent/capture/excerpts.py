"""The conversation a session hands to the Writer (EX-202).

The Writer reads the conversation itself: every user message and every final
assistant answer (the last text of a turn), in order, redacted before it is
kept. Tool input and output, intermediate narration between tool calls and
private reasoning are not part of it. Nothing is picked by keywords.
"""
import json
import os
from pathlib import Path
import re
import stat

from .redaction import redact_secret_spans

# One Writer call reads at most this many bytes of conversation. A larger
# conversation is split, in order, into several parts and so several calls.
CONVERSATION_BYTES = 32_000
# The unsent conversation a private cursor keeps (32 Writer calls). Only a
# session that outgrows it between two extracted handoffs loses its oldest turns.
MAX_CONVERSATION_BYTES = 32 * CONVERSATION_BYTES
# What a checkpoint, which no Writer reads, carries: the latest answer and request.
CHECKPOINT_BYTES = 4800
RESULT_CHARS = 600
USER = "Earlier user: "
ASSISTANT = "Earlier assistant: "

# Remote Session managed_delegation.rs and held_notes.rs. Match a whole
# notification, including its instructions, before shortening a prompt.
_UUID = r"[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}"
_CHILD = re.compile(
    rf"(?:Its lead {_UUID} has ended or its host is offline, so the question came to you directly\. )?"
    rf"Managed child {_UUID} asks: "
)
_REPLY = re.compile(
    rf' Use answer_child\(question_id="({_UUID})", answer=\.\.\.\)'
    r'(?: after obtaining the answer; ask the operator if needed\.'
    r'|, or escalate_question\(question_id="\1", note=\.\.\.\) to pass it to your parent when you cannot answer it\.)\Z'
)
_HELD = "Held notes (information only; no reply needed):\n"
_NOTE = re.compile(r"- from (?:a session|session [0-9a-f]{8}|.+ \([0-9a-f]{8}\)): .*")
_HEADER = re.compile(r"# AGENTS\.md instructions for (?:[^\n]+\n+<INSTRUCTIONS>\n|/[^\n]+\Z)")


def owner_request(text, *, clipped=False):
    """Strip only producer wrappers. A quoted example or follow-up stays."""
    text = text.strip()
    if _HEADER.match(text):
        text = text.partition("\n</INSTRUCTIONS>")[2].strip()
        if text.startswith("<environment_context>"):
            text = text.partition("</environment_context>")[2].strip()
    if text.startswith(_HELD):
        batch, _, rest = text[len(_HELD):].partition("\n\n")
        # The server may cut the final sender line at 12,000 characters.
        size = len(_HELD) + len(batch)
        if clipped and batch.startswith("- from "):
            return ""  # The cursor may end halfway through a sender or child ID.
        truncated = size == 12_001 and batch.endswith("…") and batch.startswith("- from ")
        if truncated or (size <= 12_000 and all(_NOTE.fullmatch(line) for line in batch.split("\n"))):
            text = rest.strip()
    if _CHILD.match(text) and (clipped or _REPLY.search(text)):
        return ""
    return text


def _clean(text):
    if not isinstance(text, str):
        return ""
    text = text.strip()
    if not text or text.startswith(("<", "[")) or _HEADER.match(text):
        return ""
    clean = redact_secret_spans(text)[0]
    if len(clean.encode()) > MAX_CONVERSATION_BYTES:
        clean = clean.encode()[:MAX_CONVERSATION_BYTES].decode("utf-8", errors="ignore")
    return clean


def remember_turn(progress, role, text):
    """Keep one user message, or the newest assistant text of the current turn.

    The last assistant text before the next user message is that turn's final
    answer; earlier texts of the same turn are narration between tool calls."""
    if role == "user" and isinstance(text, str):
        # Even a generated wake ends the preceding assistant turn.
        _settle_answer(progress)
        text = owner_request(text)
    clean = _clean(text)
    if not clean:
        return
    if role == "assistant":
        progress["answer"] = clean
        return
    turns = progress.setdefault("conversation", [])
    if not turns or turns[-1] != ["user", clean]:  # Duplicate transcript formats.
        turns.append(["user", clean])
        _bound(turns)
    return clean  # Use the same redacted text for first/last prompt history.


def _settle_answer(progress):
    answer = progress.pop("answer", "")
    if answer:
        turns = progress.setdefault("conversation", [])
        turns.append(["assistant", answer])
        _bound(turns)


def _bound(turns):
    size = sum(len(text.encode()) for _, text in turns)
    while len(turns) > 1 and size > MAX_CONVERSATION_BYTES:
        size -= len(turns.pop(0)[1].encode())


def _quote_labels(text):
    # A quoted transcript in an answer or Result preview cannot create an
    # owner turn in the saved conversation.
    return re.sub(r"\n(?=Earlier (?:user|assistant): )", "\n> ", text)


def _pieces(label, text, room):
    """A turn as labelled lines of at most `room` bytes, split at line ends
    where possible, so a turn longer than one part continues in the next."""
    body = (_quote_labels(text) if label == ASSISTANT else text).encode()
    while body:
        cut = len(body)
        if cut > room:
            cut = body.rfind(b"\n", 0, room) + 1 or room
            while 0 < cut < len(body) and body[cut] & 0xC0 == 0x80:
                cut -= 1  # Never split inside one multibyte character.
        piece, body = body[:cut].decode(), body[cut:]
        if piece.strip():
            yield label + piece.rstrip("\n")


def conversation_parts(progress, tail="", budget=CONVERSATION_BYTES, limit=None):
    """Take the unsent conversation as Writer parts of at most `budget` bytes,
    in order; the first part opens with the session's latest result. With a
    `limit`, turns beyond that many parts stay unsent in the cursor."""
    _settle_answer(progress)
    turns = progress.get("conversation") or []
    progress["conversation"] = []
    parts, lines, size = [], [], 0
    result = _result(tail)
    if result and turns:
        lines, size = [result], len(result.encode())
    for index, (role, text) in enumerate(turns):
        label = USER if role == "user" else ASSISTANT
        pieces = list(_pieces(label, text, budget - len(label.encode()) - 1))
        for at, line in enumerate(pieces):
            added = len(line.encode()) + bool(lines)
            if lines and size + added > budget:
                parts.append("\n".join(lines))
                lines, size, added = [], 0, len(line.encode())
                if limit is not None and len(parts) >= limit:
                    rest = "\n".join(piece[len(label):] for piece in pieces[at:])
                    progress["conversation"] = [[role, rest], *[list(t) for t in turns[index + 1:]]]
                    return parts
            lines.append(line)
            size += added
    if lines:
        parts.append("\n".join(lines))
    return parts


def pending_bytes(progress):
    answer = progress.get("answer") or ""
    return len(answer.encode()) + sum(len(text.encode()) + 20 for _, text in progress.get("conversation") or [])


def _result(tail):
    clean = _clean(tail)
    return f"Result: {_quote_labels(clean)[:RESULT_CHARS]}" if clean else ""


def checkpoint_summary(prompts, tail):
    """The short record of a checkpoint that no Writer reads: the latest
    result and request, for session feedback and teardown."""
    parts = ([_result(tail)] if _clean(tail) else []) + [f"Asked: {_clean(p)}" for p in prompts[-1:] if _clean(p)]
    text = "\n".join(parts).encode()[:CHECKPOINT_BYTES]
    return text.decode("utf-8", errors="ignore")


# EX-197: a lesson an agent writes into a project's Markdown (docs, agent
# instructions) is often never said in conversation, and agents write those
# files with any tool (an edit, a patch, a script). A session's end also sends
# the Markdown its branch adds: lesson-like sentences, ranked, in separate
# handoffs for the same Writer and Judge. On by default since EX-202; the
# owner can switch it off.
STRONG_WORDS = re.compile(
    r"\b(never|always|must|only|do not|don't|does not|doesn't|cannot|can't|instead of|because|"
    r"by default|requires?|required|unless|refuse[sd]?|avoid|prefer|should|otherwise|so that|keeps?|stays?)\b", re.I)
WRITTEN_NOISE = re.compile(r"(?i:generated with|co-authored-by|https?://|\b(?:run|job) \d{6,})|"
                           r"\b[0-9a-f]{12,}\b|\b20\d\d-\d\d-\d\d\b|!\[")
MAX_WRITTEN = 24
PACKET_BYTES = 2400
MAX_PACKETS = 3
MAX_SENT = 400
SENTENCE_BYTES = 400
MAX_DIFF_BYTES = 2 * 1024 * 1024
SKIPPED_DIRS = ("/.claude/", "/.codex/", "/.git/", "/node_modules/", "/.local/state/")
INSTRUCTION_NAMES = {"agents.md", "claude.md", "gemini.md", "skill.md"}
PACKET_HEAD = "Written work: sentences the agent added to this project's Markdown files in this session."


def written_enabled():
    """On unless switched off: TRICKTIC_MEMORY_CAPTURE_WRITTEN=1|0 decides
    first, else the owner's private ~/.config/tricktic-memory/capture-written.json
    {"version": 1, "enabled": false} switches it off."""
    for prefix in ("TRICKTIC_MEMORY_", "METRIX_MEMORY_"):
        value = os.environ.get(prefix + "CAPTURE_WRITTEN")
        if value is not None:
            return value == "1"
    path = Path.home() / ".config" / "tricktic-memory" / "capture-written.json"
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except OSError:
        return True
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077 or info.st_size > 512:
            return True
        return json.loads(os.read(fd, 513)) != {"version": 1, "enabled": False}
    except (OSError, ValueError):
        return True
    finally:
        os.close(fd)


def markdown_path(path):
    path = str(path or "")
    low = path.casefold()
    return low.endswith((".md", ".markdown")) and not any(d in f"/{low}" for d in SKIPPED_DIRS)


def instruction_file(path):
    low = str(path).casefold()
    return low.rsplit("/", 1)[-1] in INSTRUCTION_NAMES or "/skills/" in f"/{low}"


def written_sentences(text):
    """Sentences of Markdown prose and list items, outside code, tables,
    headings and images: 6 to 80 words, mostly words rather than figures,
    without dates, run numbers or long hex identifiers."""
    paragraphs, current, fenced = [], [], False
    for raw in str(text).replace("\\`", "`").splitlines():
        line = raw.strip()
        if line.startswith(("```", "~~~")):
            fenced = not fenced
            continue
        item = re.match(r"(?:[-*+]|\d+[.)])\s+(?:\[[ xX]\]\s+)?", line)
        if fenced or not line or line.startswith(("#", "|", "<", "---", ">", "@", "![")) or item:
            if current:
                paragraphs.append(" ".join(current))
            current = [line[item.end():]] if item and not fenced else []
            continue
        current.append(line)
    if current:
        paragraphs.append(" ".join(current))
    for paragraph in paragraphs:
        for sentence in re.split(r"(?<=[.!?])\s+(?=[A-Z`*])", paragraph):
            words = sentence.split()
            figures = sum(any(ch.isdigit() for ch in w) for w in words)
            if 6 <= len(words) <= 80 and figures * 4 <= len(words) and not WRITTEN_NOISE.search(sentence):
                yield sentence.strip()


def remember_written(progress, path, text):
    """Markdown the agent wrote with an edit tool or a patch, kept (redacted,
    bounded) for the session's written handoff when its branch cannot be read."""
    if not text or not markdown_path(path) or not written_enabled():
        return
    name = Path(str(path)).name[:80]
    rows = progress.setdefault("written", [])
    for sentence in written_sentences(text):
        clean = _bounded(sentence)
        rows[:] = [row for row in rows if row[1] != clean]
        rows.append([name, clean, int(instruction_file(path))])
        if len(rows) > MAX_WRITTEN:
            del rows[0]


def _bounded(sentence):
    clean, _ = redact_secret_spans(sentence)
    encoded = clean.encode()
    if len(encoded) > SENTENCE_BYTES:
        clean = encoded[:SENTENCE_BYTES - 3].decode("utf-8", errors="ignore") + "…"
    return clean


PATCH_FILE = re.compile(r"^\*\*\* (Add|Update|Delete) File: (.+?)\s*$")


def remember_patch(progress, patch):
    """Markdown added by an apply_patch body (Codex), file by file."""
    if not isinstance(patch, str) or "*** Begin Patch" not in patch:
        return
    path, added = None, []
    for line in patch.splitlines() + ["*** End Patch"]:
        found = PATCH_FILE.match(line)
        if found or line.startswith("*** End Patch"):
            if path and added:
                remember_written(progress, path, "\n".join(added))
            path = found.group(2) if found and found.group(1) != "Delete" else None
            added = []
        elif path and line.startswith("+"):
            added.append(line[1:])


def branch_markdown(cwd, timeout=5):
    """{path: added text} of the Markdown the checkout at `cwd` adds over its
    default branch: committed on the branch, staged, unstaged or new. Empty
    when `cwd` is not a Git checkout or no default branch is known."""
    import subprocess
    env = dict(os.environ, GIT_OPTIONAL_LOCKS="0", GIT_TERMINAL_PROMPT="0", LC_ALL="C")

    def git(*args):
        done = subprocess.run(["git", "-C", str(cwd), *args], capture_output=True, timeout=timeout, env=env,
                              stdin=subprocess.DEVNULL)
        return done.stdout.decode("utf-8", errors="replace").strip() if done.returncode == 0 else None
    try:
        root = git("rev-parse", "--show-toplevel")
        if not root:
            return {}
        head = git("rev-parse", "--abbrev-ref", "HEAD")
        base = None
        for ref in ("origin/HEAD", "origin/main", "origin/master", "main", "master"):
            if ref.split("/")[-1] == head:
                continue
            if git("rev-parse", "--verify", "-q", ref + "^{commit}"):
                base = git("merge-base", "HEAD", ref)
                if base:
                    break
        if not base:
            return {}
        diff = subprocess.run(["git", "-C", root, "diff", "--no-color", "--no-ext-diff", "--no-textconv",
                               "--no-renames", "-U0", base, "--", "*.md", "*.markdown"],
                              capture_output=True, timeout=timeout, env=env, stdin=subprocess.DEVNULL)
        if diff.returncode or len(diff.stdout) > MAX_DIFF_BYTES:
            return {}
        files, current = {}, None
        for line in diff.stdout.decode("utf-8", errors="replace").splitlines():
            if line.startswith("+++ "):
                current = str(Path(root) / line[6:]) if line.startswith("+++ b/") else None
            elif current and line.startswith("+") and markdown_path(current):
                files.setdefault(current, []).append(line[1:])
        cwd = root  # New files are listed from the checkout's top, wherever the session ran.
        for name in (git("ls-files", "--others", "--exclude-standard", "--", "*.md", "*.markdown") or "").splitlines():
            path = Path(root) / name
            if markdown_path(path) and path.is_file() and not path.is_symlink() and path.stat().st_size <= 256 * 1024:
                files[str(path)] = path.read_text(errors="replace").splitlines()
        return {path: "\n".join(lines) for path, lines in files.items()}
    except (OSError, ValueError, subprocess.SubprocessError):
        return {}


def _score(sentence, instruction):
    return 2 * instruction + min(3, len(STRONG_WORDS.findall(sentence)))


def written_packets(progress, cwd):
    """The session's written handoffs: summaries of at most PACKET_BYTES, the
    strongest lesson words first (an agent instruction file counts double),
    each with the Markdown files it quotes. Sentences an earlier session end
    already sent are not sent again."""
    if not written_enabled():
        return []
    import hashlib
    pool, seen = [], set()
    for path, text in branch_markdown(cwd).items():
        for order, sentence in enumerate(written_sentences(text)):
            pool.append((_score(sentence, instruction_file(path)), -order, Path(path).name[:80], _bounded(sentence), path))
    for order, row in enumerate(progress.get("written") or []):
        name, sentence = row[0], row[1]
        pool.append((_score(sentence, bool(row[2]) if len(row) > 2 else False), -order, name, sentence, None))
    sent = progress.setdefault("written_sent", [])
    packets, current, files, marks, size = [], [], set(), [], len(PACKET_HEAD.encode())
    for _, _, name, sentence, path in sorted(pool, key=lambda item: item[:2], reverse=True):
        digest = hashlib.sha256(sentence.casefold().encode()).hexdigest()[:16]
        if digest in seen or digest in sent:
            continue
        seen.add(digest)
        line = f"Written by the agent in {name}: {sentence}"
        added = len(line.encode()) + 1
        if size + added > PACKET_BYTES and current:
            packets.append(("\n".join([PACKET_HEAD, *current]), sorted(files)))
            current, files, size = [], set(), len(PACKET_HEAD.encode())
            if len(packets) == MAX_PACKETS:
                break
        current.append(line)
        marks.append(digest)
        size += added
        if path:
            files.add(path)
    if current and len(packets) < MAX_PACKETS:
        packets.append(("\n".join([PACKET_HEAD, *current]), sorted(files)))
    # Only what a packet carries counts as sent; a later session end may carry the rest.
    carried = sum(len(summary.splitlines()) - 1 for summary, _ in packets)
    sent.extend(marks[:carried])
    del sent[:-MAX_SENT]
    return packets
