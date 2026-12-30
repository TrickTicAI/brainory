"""Match complete, final hook entries to receipt identities. No text goes on the wire."""
from collections import Counter


def reference(item, section):
    if not isinstance(item["id"], str) or type(item["revision"]) is not int:
        raise ValueError("unknown item")
    return {"id": item["id"], "revision": item["revision"], "section": section}


def rule_rows(brief, section):
    """The two rule formats pair their entries with references in rank order."""
    items = brief.get("items") or []
    if not items:
        return
    lines = brief["text"].split("\n")[1:1 + len(items)]
    if len(lines) != len(items) or not all(lines):
        raise ValueError("unknown rule format")
    for item, line in zip(items, lines):
        yield line, reference(item, section)


def standing_section(items, brief, target, receipt):
    """The service joins whole instructions, including lists, below one receipt heading."""
    from host.standing import VERSION
    if brief["version"] != VERSION or brief["state"] != "updated":
        raise ValueError("unknown standing format")
    header, _, body = brief["text"].partition("\n")
    entries = [item["injection_text"] for item in items]
    if not header.startswith("Standing ") or not all(entries) or body != "\n".join(entries):
        raise ValueError("inconsistent standing section")
    if (any(item.get("recall_id", receipt) != receipt for item in items)
            or "recall_id=" in header and not header.endswith(f"recall_id={receipt}).")):
        raise ValueError("inconsistent standing receipt")
    refs = [reference(item, "standing") for item in items]
    if "entries" in brief and [reference(e, "standing") for e in brief["entries"]] != refs:
        raise ValueError("inconsistent standing references")
    return brief["text"].split("\n"), target, refs


def match(rows, text, sections=()):
    # Standing replacements travel whole on both surfaces. Reserve their exact
    # spans first so even a nested bullet cannot also prove a task or rule.
    lines = text.split("\n")
    history = "Earlier in this session you were asked:"
    if history in lines:
        lines = lines[:lines.index(history)]
    remaining = Counter(lines)
    for block, target, refs in sorted(sections, key=lambda s: -len(s[0])):
        # Even an altered section can leave individual bullets intact. Only
        # additional occurrences can independently prove a task or rule.
        remaining.subtract(block)
        for start, line in enumerate(lines):
            end = start + len(block)
            if line == block[0] and lines[start:end] == block:
                lines[start:end] = [None] * len(block)
                target.extend(refs)
                break
    # Consume each remaining whole line once, even when the formatter deduplicates.
    for line, target, ref in rows:
        if not isinstance(line, str) or not line or "\n" in line:
            raise ValueError("unknown entry format")
        if remaining[line] > 0:
            remaining[line] -= 1
            target.append(ref)


def appearances(reply, text):
    from host.standing import recalls
    from host.memory import items
    legs, rows, sections = {}, [], []
    for recall in recalls(reply):
        receipt = recall["recall_id"]
        if receipt in legs or not isinstance(recall["items"], list):
            raise ValueError("unknown receipt")
        leg = {"receipt_id": receipt, "leg": recall["scopes"][0]["type"], "emitted": []}
        legs[receipt] = leg
        standing = [item for item in recall["items"] if "standing" in item]
        if standing:
            sections.append(standing_section(standing, recall["standing_brief"], leg["emitted"], receipt))
        for key, section in (("project_rulebook", "rulebook"), ("rules_brief", "theme")):
            for line, ref in rule_rows(recall.get(key) or {}, section):
                rows.append((line, leg["emitted"], ref))
    # Use the formatter's interleaving for equal entries from different scopes.
    for item in items(reply):
        if "standing" not in item:
            rows.append((item["injection_text"], legs[item["recall_id"]]["emitted"], reference(item, "task")))
    match(rows, text, sections)
    return list(legs.values())


def pack_appearances(pack, text):
    from context.render import entry_line
    emitted, rows, sections = [], [], []
    if pack.get("recall_composition"):
        composition = pack["recall_composition"]
        standing = [item for item in composition["items"] if "standing" in item]
        if standing:
            stages = composition["stages"]
            sections.append(standing_section(standing, stages["standing"], emitted, stages["direct"]["recall_id"]))
        for item in composition["items"]:
            if "standing" not in item and item.get("injection_text"):
                section = "rulebook" if item.get("project_rule") else "task"
                rows.append((item["injection_text"], emitted, reference(item, section)))
    else:
        name = "experiential_gotchas"
        for item in pack["sections"][name]["entries"]:
            if any(v["source_kind"] == "memory_recall_receipt_v1" for v in item["provenance"]):
                rows.append((entry_line(name, item), emitted, {"id": item["memory_item_id"],
                             "revision": int(item["provenance"][0]["revision"]), "section": "task"}))
    match(rows, text, sections)
    return emitted
