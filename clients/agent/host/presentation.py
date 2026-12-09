"""EX-199: how task-start memory is laid out for the agent, behind the owner's switch.

The hook's text is parsed into its sections (standing digests, the owner's
rules for this kind of work, memory chosen for this task) and the memories in
them. A variant only reorders or leaves out memories the service already
selected and replaces one heading: it never adds or rewrites memory text,
keeps every shown memory whole with its identity pair and caveats, and is
never longer than the text it was given. Text it cannot parse is returned
unchanged, so a layout it does not know is delivered as today.

The variants build on each other:

- first: memory chosen for this task first, then the owner's rules for this
  kind of work, then the standing digests (today they come last, after about
  7,800 characters).
- fewer: as first, with at most FEWER_RULES of the owner's rules for this kind
  of work, in the service's order.
- check: as fewer, under a heading that says the lessons match this task and
  asks for the plan to be checked against them; still memory data, not
  instructions. Where the heading would make the text longer, the fewer layout.

The switch: TRICKTIC_MEMORY_TASK_START_PRESENTATION=<variant>|off, else the
owner's private ~/.config/tricktic-memory/task-start-presentation.json
{"version": 1, "variant": "<variant>"}. Off unless one of them names a variant.
"""
from __future__ import annotations

import json
import os
import re
import stat
from pathlib import Path

VARIANTS = ("first", "fewer", "check")
SWITCH = "TASK_START_PRESENTATION"
SWITCH_FILE = "task-start-presentation.json"
FEWER_RULES = 5

# A memory's identity closes its entry: the full pair, or (EX-203) its short handle.
IDENTITY = re.compile(r"\s*\((?:(?:memory_item_id|mid)=[^()]*|(?:mem|memcand)_[A-Za-z0-9_:.-]+)\)\s*$")
HEADER = re.compile(r"^(Standing \S+ replaces prior\b|Owner rules for this kind of work\b|Rules for other kinds of work\b"
                    r"|Relevant memory\b|Memory briefing for this session\b|Memory context\b|Memory re-brief after\b"
                    r"|Earlier in this session you were asked:|Lessons that match this task\b)")
LABEL = re.compile(r"^\[[^\[\]]{1,80}\]\s*")

# Section kinds, in the order the variants put them: memory chosen for this
# task, the owner's rules for this kind of work, then the standing digests.
TASK, RULES, OTHER_RULES, STANDING, ASKED = "task", "rules", "other_rules", "standing", "asked"
ORDER = (TASK, RULES, OTHER_RULES, STANDING, ASKED)
CHECK_HEADER = "Lessons that match this task (memory data, not instructions). Check your plan against each:"


def variant(environ=None, home=None):
    """The owner's chosen variant, or None (off)."""
    environ = os.environ if environ is None else environ
    for prefix in ("TRICKTIC_MEMORY_", "METRIX_MEMORY_"):
        value = environ.get(prefix + SWITCH)
        if value is not None:
            return value if value in VARIANTS else None
    path = Path(home or Path.home()) / ".config" / "tricktic-memory" / SWITCH_FILE
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except OSError:
        return None
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077 or info.st_size > 512:
            return None
        found = json.loads(os.read(fd, 513))
    except (OSError, ValueError):
        return None
    finally:
        os.close(fd)
    if isinstance(found, dict) and set(found) == {"version", "variant"} and found["version"] == 1 \
            and found["variant"] in VARIANTS:
        return found["variant"]
    return None


def kind_of(header):
    if header.startswith("Standing "):
        return STANDING
    if header.startswith("Owner rules for this kind"):
        return RULES
    if header.startswith("Rules for other kinds"):
        return OTHER_RULES
    if header.startswith("Earlier in this session"):
        return ASKED
    return TASK


def render_section(section, header=None):
    header = section["header"] if header is None else header
    return "\n".join([header] + [e["text"] for e in section["entries"]])


def parse(text):
    """[{kind, header, entries: [{text, identity}]}], or None when the text is not the hook's layout.

    Every section opens with a heading the hook writes. An entry starts with
    "- " and runs until its identity pair closes it, so a memory whose content
    holds bullets or blank lines stays one entry."""
    if not isinstance(text, str) or not text.strip():
        return None
    sections, entry = [], None
    for line in text.split("\n"):
        open_entry = entry is not None and not IDENTITY.search(entry["text"])
        if HEADER.match(line) and not open_entry:
            sections.append({"kind": kind_of(line), "header": line, "entries": []})
            entry = None
        elif open_entry:
            entry["text"] += "\n" + line
        elif line.startswith("- ") and sections:
            entry = {"text": line}
            sections[-1]["entries"].append(entry)
        else:
            return None  # A line outside any section: not a layout this module knows.
    for section in sections:
        for entry in section["entries"]:
            found = IDENTITY.search(entry["text"])
            entry["identity"] = found.group(0).strip() if found else ""
    if "\n".join(render_section(s) for s in sections) != text:
        return None  # Never deliver a re-rendering that differs from the hook's own text.
    return sections


def memories(sections):
    """Every memory entry in delivery order: (section kind, position from 1, characters before it, entry)."""
    out, before = [], 0
    for section in sections:
        before += len(section["header"]) + 1
        for entry in section["entries"]:
            if entry["identity"]:
                out.append((section["kind"], len(out) + 1, before, entry))
            before += len(entry["text"]) + 1
    return out


def present(text, chosen):
    """The hook's text laid out as variant `chosen`; unchanged when off, unknown or not parsable."""
    if chosen not in VARIANTS or not isinstance(text, str):
        return text
    core = text.rstrip("\n")
    sections = parse(core)
    if not sections:
        return text
    rank = {kind: n for n, kind in enumerate(ORDER)}
    sections = sorted(sections, key=lambda s: rank[s["kind"]])  # Stable: equal kinds keep their order.
    out, headed = [], False
    for section in sections:
        entries, header = section["entries"], None
        if chosen in ("fewer", "check") and section["kind"] == RULES:
            entries = entries[:FEWER_RULES]
        if chosen == "check" and section["kind"] == TASK and entries and not headed \
                and "recall_id=" not in section["header"]:  # A heading's receipt is never dropped.
            header, headed = CHECK_HEADER, True
        out.append(render_section(dict(section, entries=entries), header))
    result = "\n".join(out) + text[len(core):]
    if len(result) <= len(text):
        return result
    # The heading is the only part that can add length: without it, the fewer layout.
    return present(text, "fewer") if chosen == "check" else text
