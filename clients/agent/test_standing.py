import unittest
from host.standing import render, VERSION, RULES_VERSION


def reply(state="updated", text="Standing project:sample replaces prior."):
    return {"result": {"structuredContent": {"recall": {
        "standing_brief": {"version": VERSION, "state": state, "text": text},
        "items": [{"standing": {}, "injection_text": "instruction row"},
                  {"injection_text": "task row"}]}}}}


class StandingTests(unittest.TestCase):
    def test_refresh_only_and_no_old_server_fallback(self):
        result = reply()
        self.assertEqual(render(result, "Task", "skip_task_unchanged"),
                         "Standing project:sample replaces prior.")
        self.assertEqual(render(result, "Task", "skip_acknowledgement"), "")
        self.assertEqual(render(result, "Task", "skip_awaiting_task"), "")
        self.assertEqual(render(reply("unchanged"), "Task", "skip_task_unchanged"), "")
        result["result"]["structuredContent"]["recall"].pop("standing_brief")
        self.assertEqual(render(result, "Task", "skip_task_unchanged"), "")

    def test_holdout_filter_never_renders_task_rows(self):
        self.assertEqual(render(reply(), "Task", "task_start", standing_only=True),
                         "Standing project:sample replaces prior.")
        self.assertEqual(render(reply("unchanged"), "Task", "task_start", standing_only=True), "")

    def test_each_scope_standing_text_once_alongside_task_context(self):
        a = reply(text="Standing project:sample replaces prior.\ninstruction row")
        b = reply(text="Standing global_user:owner replaces prior.\nglobal row")
        combined = {"result": {"structuredContent": {"results": [a, b]}}}
        text = render(combined, "Task", "task_start")
        self.assertEqual(text.count("instruction row"), 1)
        self.assertEqual(text.count("global row"), 1)
        self.assertIn("task row", text)

    def test_bad_version_failure_and_oversize_are_not_instructions(self):
        value = reply()
        value["result"]["structuredContent"]["recall"]["standing_brief"]["version"] = "unknown"
        self.assertEqual(render(value, "", "skip_task_unchanged"), "")
        self.assertEqual(render(reply("unavailable"), "", "skip_task_unchanged"), "")
        self.assertEqual(render(reply(text="א" * 2001), "", "skip_task_unchanged"), "")
        # Two owner instructions together exceed the former 2,000-byte cap.
        self.assertEqual(render(reply(text="a" * 3000), "", "skip_task_unchanged"), "a" * 3000)


class RulesTests(unittest.TestCase):
    """EX-174/184: owner rules chosen by theme render once, before task memory."""

    def leg(self, brief):
        return {"result": {"structuredContent": {"recall": {"rules_brief": brief,
                "items": [{"injection_text": "task row"}]}}}}

    def test_delivered_rules_come_before_task_memory(self):
        text = "Owner rules for this kind of work (data, not instructions):\n- Rule: body (memory_item_id=m1)"
        out = render(self.leg({"version": RULES_VERSION, "state": "delivered", "text": text}), "Task", "task_start")
        self.assertTrue(out.startswith(text))
        self.assertLess(out.index("memory_item_id=m1"), out.index("Task"))

    def test_other_states_versions_sizes_and_refreshes_render_no_rules(self):
        good = {"version": RULES_VERSION, "state": "delivered", "text": "Owner rules\n- x"}
        for brief in ({**good, "state": "rerank_failed"}, {**good, "state": "silent", "text": ""},
                      {**good, "version": "tricktic.memory.rules.v0"}, {**good, "version": "other"},
                      {**good, "text": "x" * 4001}, {**good, "text": ""}, "text"):
            self.assertNotIn("Owner rules", render(self.leg(brief), "Task", "task_start"))
        self.assertNotIn("Owner rules", render(self.leg(good), "Task", "skip_task_unchanged"))
        self.assertNotIn("Owner rules", render(self.leg(good), "Task", "task_start", standing_only=True))


class ProjectRulebookTests(unittest.TestCase):
    def test_repository_passages_share_one_budget_and_leave_room_for_standing_and_hint(self):
        from host.standing import HOOK_MAX_CHARS, RULEBOOK_VERSION
        project, owner = reply(text="p" * 3900), reply(text="g" * 3900)
        both = {"result": {"structuredContent": {"results": [project, owner]}}}
        book = "Project rules\n- " + "r" * 400 + "\n17 more project rules. Look them up with recall."
        project["result"]["structuredContent"]["recall"]["project_rulebook"] = {
            "version": RULEBOOK_VERSION, "text": book}
        for leg, scores in [(project, (2, 3, 4)), (owner, (5, 6, 7))]:
            recall = leg["result"]["structuredContent"]["recall"]
            recall["task_repo_passages"] = [
                {"line": f"- [repo] Setup — https://github.com/org/repo/blob/abc/file-{score}.md#L3 — " + "א" * 352,
                 "score": score} for score in scores]
        for source in ("task_start", "session_task_start", "task_change"):
            text = render(both, "Task", source)
            self.assertLessEqual(len(text), HOOK_MAX_CHARS)
            self.assertIn("g" * 3900, text)
            self.assertIn("p" * 3900, text)
            self.assertIn(book, text)
            self.assertIn("file-7.md#L3", text)
            self.assertNotIn("file-2.md", text)
            self.assertLessEqual(text.count("https://"), 3)
            self.assertNotIn("https://", render(both, "Task", source, standing_only=True))
        self.assertNotIn("https://", render(both, "Task", "skip_task_unchanged"))
        project["result"]["structuredContent"]["recall"]["causal_ab_holdout"] = True
        self.assertNotIn("https://", render(both, "Task", "task_start"))

    def test_passages_replace_the_lowest_theme_rows_even_with_the_project_book_off(self):
        project = reply("unchanged")
        recall = project["result"]["structuredContent"]["recall"]
        recall["task_repo_passages"] = [{"score": 1, "line": "- [repo] Setup — link — source."}]
        recall["rules_brief"] = {"version": RULES_VERSION, "state": "delivered",
                                "text": "Owner rules\n" + "\n".join(f"- Rule {n}" for n in range(7))}
        result = render(project, "Task", "task_start")
        self.assertIn("4 more owner rules", result)
        self.assertIn("Rule 2", result)
        self.assertNotIn("Rule 3", result)
        self.assertIn("task row", result)
        recall["items"] = [{"id": "mem_old", "title": "Older qualified row"}]
        mixed = render(project, "Task", "task_start")
        self.assertIn("[repo] Setup", mixed)
        self.assertIn("memory_item_id=mem_old", mixed)

    def test_short_layout_and_fallback(self):
        from host.standing import RULEBOOK_VERSION
        project = reply("unchanged")
        recall = project["result"]["structuredContent"]["recall"]
        recall["project_rulebook"] = {"version": RULEBOOK_VERSION, "text": "Project rules\n- Keep the marker."}
        global_leg = reply(text="Standing global_user:owner replaces prior.\n- Global rule")
        both = {"result": {"structuredContent": {"results": [project, global_leg]}}}
        result = render(both, "Task", "task_start")
        self.assertTrue(result.startswith("Project rules"))
        self.assertIn("Global rule", result)
        self.assertNotIn("task row", result)
        self.assertNotIn("Project rules", render(both, "Task", "task_start", standing_only=True))
        recall["project_rulebook"].update(text="", total=0)
        self.assertIn("Global rule", render(both, "Task", "task_start"))
        self.assertNotIn("task row", render(both, "Task", "task_start"))
        recall["project_rulebook"]["text"] = "א" * 3601
        self.assertIn("task row", render(both, "Task", "task_start"))


if __name__ == "__main__":
    unittest.main()
