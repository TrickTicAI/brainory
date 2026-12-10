"""Render the service's task-start contribution: standing digests, the owner's
rules for this kind of work, and the memories chosen for the task."""
VERSION = "tricktic.memory.standing.v1"
# EX-184: owner rules chosen by theme for a task start; shown apart from task memory.
RULES_VERSION = "tricktic.memory.rules.v1"
# EX-203: twelve rules shown whole need about 8,000 bytes.
RULES_MAX_BYTES = 8000
RULEBOOK_VERSION = "tricktic.memory.project-rulebook/v1"
RULEBOOK_CHARS = 3600
# EX-203: Claude Code shows a hook's text only up to 10,000 characters (above
# that, a 2,000-character preview and a file path); Codex about 2,500 tokens.
# Everything a task start shows stays under this, whole lines only.
HOOK_MAX_CHARS = 9500
# EX-203: memories admitted by similarity alone while the ranking model gave
# no scores; at most this many per task start, across both lookups.
FALLBACK_ITEMS = 2
FALLBACK = "similarity-fallback-top-items/v1"


def with_receipts(header, receipts):
    """The block heading naming its recall receipts once: [(scope label, recall_id)]."""
    if not receipts:
        return header
    if len(receipts) == 1:
        named = "recall_id=" + receipts[0][1]
    else:
        named = "recall_id=" + ", ".join(f"{r} for [{label}]" for label, r in receipts)
    base = header.rstrip()
    if base.endswith("):"):
        return base[:-2] + "; " + named + "):"
    if base.endswith(":"):
        return base[:-1] + " (" + named + "):"
    return (base + " " if base else "") + "(" + named + "):"


def task_block(found, header):
    """Task memories as lines with a heading naming their receipts. At most
    FALLBACK_ITEMS similarity-only memories, the most similar first."""
    fallback = sorted((i for i in found if i.get("admission") == FALLBACK),
                      key=lambda i: -(i.get("semantic_similarity_score") or 0))[:FALLBACK_ITEMS]
    kept = [i for i in found if i.get("admission") != FALLBACK or i in fallback]
    lines, shown, seen = [], [], set()
    for item in kept:
        line = item["injection_text"]
        if line in seen:
            continue
        seen.add(line)
        lines.append(line)
        shown.append(item)
    return lines, shown


def receipts_of(shown):
    out = []
    for item in shown:
        label = "global" if item.get("_scope") == "global_user" or str(item.get("_scope", "")).startswith("global") \
            else "project"
        receipt = item.get("recall_id")
        if receipt and all(r != receipt for _, r in out):
            out.append((label, str(receipt)))
    return out


def fit(standing, rules, task, header):
    """Whole lines within HOOK_MAX_CHARS: first the hint to other themes, then
    the lowest-ranked rules, then the lowest-ranked task memories go."""
    rule_head, rule_lines, hint = (rules[0], rules[1:], None) if rules else (None, [], None)
    if rule_lines and not rule_lines[-1].startswith("- "):
        hint, rule_lines = rule_lines[-1], rule_lines[:-1]
    lines, shown = task

    def text():
        rule_part = ([rule_head] + rule_lines + ([hint] if hint else [])) if rule_lines else []
        task_part = ([with_receipts(header, receipts_of(shown))] + lines) if lines else []
        return "\n".join(part for part in [*standing, *rule_part, *task_part] if part)
    while len(text()) > HOOK_MAX_CHARS:
        if hint:
            hint = None
        elif rule_lines:
            rule_lines.pop()
        elif lines:
            lines.pop()
            shown.pop()
        else:
            break
    return text()


def recalls(reply):
    data = reply.get("result", {}).get("structuredContent", {})
    legs = data.get("results", []) if "results" in data else [{"result": {"structuredContent": data}}]
    for leg in legs:
        recall = leg.get("result", {}).get("structuredContent", {}).get("recall")
        if isinstance(recall, dict):
            yield recall


def project_book(recall):
    candidate = recall.get("project_rulebook")
    if isinstance(candidate, dict) and candidate.get("version") == RULEBOOK_VERSION:
        text = candidate.get("text")
        if isinstance(text, str) and len(text) <= RULEBOOK_CHARS and (text or candidate.get("total") == 0 or (type(candidate.get("standing_count")) is int and candidate["standing_count"] > 0)):
            return text
    return None


def render(reply, header, source, standing_only=False):
    from .memory import items, format_items
    standing = []
    rules = []
    book = None
    passages = []
    legs = list(recalls(reply))
    task_start = source in {"task_start", "session_task_start", "task_change"}
    show_passages = task_start and not standing_only and not any(r.get("causal_ab_holdout") is True for r in legs)
    for recall in legs:
        if show_passages:
            rows = recall.get("task_repo_passages")
            if isinstance(rows, list):
                passages.extend(row for row in rows[:3] if isinstance(row, dict)
                                and isinstance(row.get("line"), str) and 0 < len(row["line"]) <= 460
                                and type(row.get("score")) in (float, int))
        candidate = project_book(recall)
        if candidate is not None:
            book = candidate
        found = recall.get("rules_brief")
        if (isinstance(found, dict) and found.get("version") == RULES_VERSION and found.get("state") == "delivered"
                and isinstance(found.get("text"), str) and 0 < len(found["text"].encode()) <= RULES_MAX_BYTES):
            rules.extend(found["text"].split("\n"))
        brief = recall.get("standing_brief")
        if not isinstance(brief, dict) or brief.get("version") != VERSION:
            continue
        text = brief.get("text")
        if brief.get("state") == "updated" and isinstance(text, str) and len(text.encode()) <= 4000:
            standing.append(text)
    if source.startswith("skip_"):
        # No old-server fallback results can leak through a refresh callback.
        return "\n".join(standing) if source == "skip_task_unchanged" else ""
    if standing_only:
        return "\n".join(standing)
    # Source links are complete lines. Keep certified standing replacements and
    # the project rulebook's exact omission count intact even on crowded starts.
    room = HOOK_MAX_CHARS - sum(len(part) + 1 for part in standing) - len(book or "") - 1
    from memory_search_hint import NUDGE, HEADER
    nudge = show_passages and any(isinstance(r.get("task_repo_passages"), list) for r in legs) and len(NUDGE) + 1 <= room
    if nudge:
        room -= len(NUDGE) + 1
    repo_lines = []
    for row in sorted(passages, key=lambda r: -r["score"]):
        line = row["line"]
        if line not in repo_lines and len(repo_lines) < 3:
            chunk = "\n".join([HEADER, *repo_lines, line])
            if len(chunk) + 1 <= room:
                repo_lines.append(line)
    repo_part = [HEADER, *repo_lines] if repo_lines else []
    if nudge:
        repo_part.insert(0, NUDGE)
    if repo_lines and rules:
        # The theme lookup already ranked these owner rules for the task.
        # Give the links space previously used by the lower-ranked theme rows.
        theme_rows = [line for line in rules[1:] if line.startswith("- ")]
        if len(theme_rows) > 3:
            rules = [rules[0], *theme_rows[:3],
                     f'{len(theme_rows) - 3} more owner rules. Use recall with theme "?" to list the kinds of work.']
    if book is not None and task_start:
        # Certified standing instructions keep their original scope, conflict
        # grouping and replacement notices. Fit whole sections before theme rules.
        parts = repo_part + ([book] if book else [])
        for section in standing:
            if sum(map(len, parts)) + len(parts) + len(section) <= HOOK_MAX_CHARS:
                parts.append(section)
            else:
                # A standing replacement must never be lost after its digest advanced.
                break
        else:
            selected_rules = [line for line in rules if not line.startswith("Rules for other kinds")]
            return fit(parts, selected_rules, ([], []), header)
    normal = [item for item in items(reply) if "standing" not in item]
    if all(isinstance(item.get("injection_text"), str) for item in normal):
        return fit(repo_part + standing, rules, task_block(normal, header), header)
    if repo_part:
        prefix = fit(repo_part + standing, rules, ([], []), header)
        legacy_rows = format_items(normal, header, HOOK_MAX_CHARS - len(prefix) - 1)
        return "\n".join(part for part in (prefix, legacy_rows) if part)
    # An older service gives no task-start lines: every row carries its own ids.
    return "\n".join(part for part in [*standing, "\n".join(rules), format_items(normal, header, 131072)] if part)
