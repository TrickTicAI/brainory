"""EX-164: what an agent reads from recall and context packs is plain text."""
import unittest
from context.render import pack_text, recall_text
from host import memory

RECEIPT = "00000000-0000-0000-0000-0000000000a1"
LONG = "Decision: nightly export keeps gzip archives " + "because restore tooling depends on it " * 12


def item(identity, title, summary, **extra):
    # A server item also carries machine fields the reading text must not show.
    return dict({"id": identity, "title": title, "summary": summary, "confidence": "confirmed",
                 "trust_tier": "derived_untrusted", "source_authority": "agent", "instruction_risk": "none",
                 "review_status": "approved", "relevance_score": 0.71, "graph": {"entities": [{"name": "x"}]},
                 "applicability": {"kind": "project", "repository_id": "r"}, "sources": [{"id": "memsrc_1"}]}, **extra)


def recall(scope, items):
    return {"scope": scope, "result": {"content": [], "structuredContent": {"recall": {
        "recall_id": RECEIPT, "items": items, "memory_item_ids": [i["id"] for i in items]}}}}


class ReadableRecall(unittest.TestCase):
    def test_recall_text_has_scope_full_title_summary_and_marking_ids_only(self):
        structured = {"contract": "tricktic.memory.client-recall.v2", "results": [
            recall("project:my-repo", [item("mem_a", LONG, "Restore tooling reads gzip only.")]),
            recall("global_user", [item("mem_b", "Owner prefers short English", "Plain words.\nNo jargon.",
                                        confidence="uncertain", review_status="pending")])]}
        text = recall_text(structured)
        self.assertIn("1. [project my-repo] " + LONG.strip(), text, "the title is never cut")
        self.assertIn("   Restore tooling reads gzip only.", text)
        self.assertIn(f"   memory_item_id=mem_a recall_id={RECEIPT}", text)
        self.assertIn("2. [global] Owner prefers short English", text)
        self.assertIn("   Plain words. No jargon.", text, "recalled text stays on its own line")
        self.assertIn("Note: unconfirmed; awaiting review.", text)
        for machine in ("{", "trust_tier", "derived_untrusted", "relevance_score", "graph", "memsrc_1", "applicability"):
            self.assertNotIn(machine, text)

    def test_empty_and_single_scope_recall(self):
        self.assertEqual(recall_text({"results": [recall("global_user", [])]}), "Memory recall: nothing matched.")
        legacy = recall("global_user", [item("mem_c", "Title", "Summary")])["result"]["structuredContent"]
        self.assertIn("memory_item_id=mem_c recall_id=" + RECEIPT, recall_text(legacy))

    def test_a_theme_recall_names_the_kinds_of_work(self):
        """EX-184: recall with theme "?" lists the kinds; a theme's rules keep their ids."""
        listed = recall("global_user", [])
        listed["result"]["structuredContent"]["recall"]["rule_themes"] = ["Git and worktrees", "Deploys"]
        text = recall_text({"results": [recall("project:my-repo", []), listed]})
        self.assertEqual(text, "Memory recall: nothing matched.\nKinds of work with owner rules "
                               "(recall with theme set to one): Git and worktrees; Deploys.")
        found = recall("global_user", [item("mem_r", "Use one worktree per task", "One per task.")])
        found["result"]["structuredContent"]["recall"]["rule_themes"] = ["Git and worktrees"]
        text = recall_text({"results": [found]})
        self.assertIn(f"memory_item_id=mem_r recall_id={RECEIPT}", text)
        self.assertTrue(text.endswith("(recall with theme set to one): Git and worktrees."), text)

    def test_context_pack_text_is_readable_and_keeps_marking_ids(self):
        pack = {"schema_version": "task-context-pack/v1", "reference_snapshot": {"repository": "my-repo", "freshness_state": "stale"},
                "warnings": ["Workspace unverified."], "budget": {"truncated": False},
                "sections": {
                    "decisions": {"status": "ok", "entries": [{"entry_id": "d1", "decision_id": "ADR-7", "status": "accepted",
                        "path": "docs/decisions/safe.md", "summary": "Use the fixture database.", "relevance_score": 0.5,
                        "provenance": [{"source_ref": "safe", "revision": "a" * 40}]}]},
                    "history": {"status": "unavailable", "status_reason": "no_index", "entries": []},
                    "experiential_gotchas": {"status": "ok", "entries": [dict(item("x", LONG, "Restore reads gzip only."),
                        memory_item_id="mem_p", provenance=[{"source_kind": "memory_recall_receipt_v1", "source_ref": RECEIPT}])]}}}
        text = pack_text(pack)
        self.assertIn("Task context for project my-repo.", text)
        self.assertIn("1. [project my-repo] " + LONG.strip(), text)
        self.assertIn(f"   memory_item_id=mem_p recall_id={RECEIPT}", text)
        self.assertIn("- ADR-7 (accepted) docs/decisions/safe.md: Use the fixture database.", text)
        self.assertIn("Not available: history (no_index).", text)
        self.assertIn("Warning: Workspace unverified.", text)
        self.assertIn("reference index is stale", text)
        for machine in ("{", "relevance_score", "a" * 40, "trust_tier"):
            self.assertNotIn(machine, text)

    def test_hook_and_cli_lines_carry_no_json_block(self):
        found = [dict(item("mem_a", "Title", "Summary", review_status="pending"), _scope="global_user", recall_id=RECEIPT)]
        self.assertEqual(memory.format_items(found, ""),
                         f"- [global] Title: Summary [awaiting review] (memory_item_id=mem_a, recall_id={RECEIPT})")


if __name__ == "__main__":
    unittest.main()
