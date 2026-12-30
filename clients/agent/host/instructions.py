"""Content-free fingerprints of locally identifiable loaded instructions.

Only instruction roots and explicit relative Markdown/@ includes are followed;
no directory crawl, network fetch, or text leaves this process.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import time
import uuid


def fingerprint(text):
    normalized = ' '.join((token.lower() for token in re.findall(r'[A-Za-z0-9]+', text, flags=re.ASCII)))
    return hashlib.sha256(('instruction-chunk/v1:' + normalized).encode()).hexdigest() if len(normalized) >= 24 else None


def fingerprints(cwd, loaded_files=()):
    root = Path(cwd).resolve()
    # Ancestor instructions are loaded by supported agents; descend only when
    # the client explicitly identifies a file, never guess unrelated subtrees.
    pending = [p / name for p in (root, *root.parents) for name in ('AGENTS.md', 'CLAUDE.md')]
    pending.extend(Path(p) if Path(p).is_absolute() else root / p for p in loaded_files if isinstance(p, str))
    seen, hashes = set(), set()
    while pending and len(seen) < 64 and len(hashes) < 512:
        path = pending.pop(0)
        try:
            path = path.resolve()
            if path in seen or not path.is_file() or path.stat().st_size > 131072:
                continue
            seen.add(path)
            text = path.read_text(encoding='utf-8')
        except (OSError, UnicodeError, ValueError):
            continue
        chunks = [text, *text.splitlines(), *re.split(r'\n\s*\n', text), *re.split(r'(?<=[.!?])\s+', text)]
        hashes.update(h for chunk in chunks if (h := fingerprint(chunk)))
        # Markdown links are references, not necessarily loaded includes. Only
        # explicit @file imports and include directives attest loading.
        includes = re.findall(r'(?:^|\s)@([^\s<>]+\.md)\b', text)
        includes += re.findall(r'<!--\s*include:\s*([^>]+\.md)\s*-->', text, re.I)
        for value in includes:
            if '://' not in value and not Path(value).is_absolute():
                pending.append(path.parent / value)
    return sorted(hashes)[:512]


def context(cwd, payload=None, **known):
    """`project=` when the caller already detected it."""
    from .client import detect_project
    payload = payload or {}
    loaded = payload.get('loaded_instruction_files', [])
    return {'project_context': known['project'] if 'project' in known else detect_project(cwd),
            'instruction_fingerprints': fingerprints(cwd, loaded if isinstance(loaded, list) else [])}


# EX-299: the service counts standing instructions as sent when it answers, so
# a start that fails after that would leave them unseen for the whole session.
# An open file marks a start until its text is shown. The next prompt that finds
# one adds a random fingerprint, which no instruction matches; the service sees
# another client state and sends its current instructions, or the notice that
# none are left, once more. It works with every service version.
OPEN, AGAIN = ".open", ".again"
MARK_SECONDS = 30 * 86400  # Not used for this long: `keep` renews the marks of a session in use.


def _key(payload, agent):
    return hashlib.sha256(json.dumps([agent, payload.get("session_id")]).encode()).hexdigest()[:32]


def keep(payload, agent):
    """This session is in use, so its marks are not old, whatever this prompt does."""
    from .client import state_path
    for path in (state_path() / "task-starts").glob(f"{_key(payload, agent)}.*"):
        try:
            os.utime(path)
        except OSError:
            pass


def once(prints):
    """Fingerprints no other prompt sends: whatever the service counts as sent
    with them, it sends again to the next one."""
    return sorted([*prints[:511], uuid.uuid4().hex * 2])


def _once_more(root, key):
    from .client import mark
    new = root / f"{key}.{uuid.uuid4().hex * 2}{AGAIN}"
    mark(new)
    for path in root.glob(f"{key}.*{AGAIN}"):
        if path != new:
            path.unlink(missing_ok=True)


def opened(payload, agent, prints):
    """Mark this start as not shown yet; the fingerprints to send with it."""
    from .client import mark, private_dir, remove_old
    root = private_dir("task-starts")
    remove_old(root.iterdir(), MARK_SECONDS)  # Of sessions that never came back.
    key = _key(payload, agent)
    unseen = list(root.glob(f"{key}.*{OPEN}"))
    if unseen:
        _once_more(root, key)
        for path in unseen:
            path.unlink(missing_ok=True)
    path = root / f"{key}.{uuid.uuid4().hex}{OPEN}"
    mark(path)
    payload["_start_open"] = str(path)
    again = [p.name.split(".")[1] for p in root.glob(f"{key}.*{AGAIN}")][:8]
    return sorted([*prints[:512 - len(again)], *again])


def shown(payload):
    """The agent has this start's text, or there was nothing to show."""
    path = payload.pop("_start_open", None)
    if not path:
        return
    path = Path(path)
    try:
        path.unlink()
    except FileNotFoundError:
        # Another prompt of this session started meanwhile, so either text may
        # have come last. Let the next prompt settle it.
        _once_more(path.parent, path.name.split(".")[0])
