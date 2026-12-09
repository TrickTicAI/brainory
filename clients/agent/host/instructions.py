"""Content-free fingerprints of locally identifiable loaded instructions.

Only instruction roots and explicit relative Markdown/@ includes are followed;
no directory crawl, network fetch, or text leaves this process.
"""
import hashlib
from pathlib import Path
import re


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


def context(cwd, payload=None):
    from .client import detect_project
    payload = payload or {}
    loaded = payload.get('loaded_instruction_files', [])
    return {'project_context': detect_project(cwd),
            'instruction_fingerprints': fingerprints(cwd, loaded if isinstance(loaded, list) else [])}
