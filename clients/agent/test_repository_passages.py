"""Repository passages share the client answer budget with ordinary memories."""
import unittest

from context.repository import compose, distinct_passages


class RepositoryPassageTests(unittest.TestCase):
    def test_mix_preserves_memory_receipt_and_shared_character_budget(self):
        row = {"repo":"tricktic-memory","section":"Build","path":"docs/build.md","url":"https://github.com/org/repo/blob/abc/docs/build.md#L2",
               "text":"run the build","source_kind":"repository_passage","score":1.0}
        recall = {"recall_id":"receipt","items":[{"id":"mem_a","title":"An ordinary memory"}],"repo_passages":[row]}
        data = {"recall":recall}
        answer = compose(data, {"budget":{"max_chars":500}})
        self.assertLessEqual(len(answer["text"]),500)
        self.assertIn("recall_id=receipt",answer["text"])
        self.assertIn(row["url"],answer["text"])
        self.assertEqual(sum(item.get("source_kind")=="repository_passage" for item in answer["items"]),1)
        self.assertEqual(compose(data, {"budget":{"max_chars":2}})["text"],"")

    def test_adjacent_source_fills_spare_room_after_five_results(self):
        hits = [{"repo": "tricktic-memory", "path": "runbook.md", "section": f"Step {i}",
                 "url": f"https://example.invalid/runbook.md#L{i}", "text": f"Begin action {i}.",
                 "source_kind": "repository_passage", "score": 10 - i} for i in range(1, 7)]
        state = {"recall": {"items": [], "repo_passages": hits}}
        baseline = compose(state, {"budget": {"max_items": 5}})
        extra = "Wait for the receipt."
        hits[0]["continuation"] = extra + " " + "Long explanation " * 20
        limit = len(baseline["text"]) + 1 + len(extra)
        using_room = compose(state, {"budget": {"max_items": 5, "max_chars": limit}})
        self.assertEqual([r["url"] for r in baseline["items"]], [r["url"] for r in using_room["items"]])
        self.assertEqual(using_room["text"], baseline["text"].replace("Begin action 1.", "Begin action 1. " + extra))
        self.assertEqual(len(using_room["text"]), limit)
        tight = compose(state, {"budget": {"max_items": 5, "max_chars": limit - 1}})
        self.assertEqual(tight["text"], baseline["text"])

    def test_adjacent_context_uses_the_question_and_links_back_to_its_source(self):
        hit = {"repo":"tricktic-memory", "path":"guide.md", "section":"Import", "line":12,
               "preceding_line":9, "url":"https://example.invalid/guide.md#L12", "text":"Start the process.",
               "source_kind":"repository_passage", "score":1,
               "preceding":"Check the archive checksum. Verify its signature.",
               "continuation":"Discard the temporary file."}
        data = {"recall":{"repo_passages":[hit]}}
        full = compose(data, {"query":"archive checksum"})
        self.assertIn("Check the archive checksum. Verify its signature. Start the process.",full["text"])
        self.assertIn("guide.md#L9-L12",full["text"])
        tight = compose(data, {"query":"archive checksum","budget":{"max_chars":len(full["text"])-20}})
        self.assertIn("Check the archive checksum.",tight["text"])
        self.assertNotIn("Discard the temporary file.",tight["text"])

    def test_closely_ranked_files_and_sections_get_a_slot_before_duplicate_chunks(self):
        rows = [dict(repo="lib", path=path, section=heading, score=score)
                for path,heading,score in [("a","One",1),("a","One",.99),("a","Two",.95),("b","One",.9)]]
        self.assertEqual(distinct_passages(rows),[rows[i] for i in [0,3,2,1]])
