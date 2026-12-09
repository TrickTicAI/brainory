"""EX-199: the owner's task-start layout switch and its variants."""
import io
import json
import os
import re
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

from host import presentation as p

IDS = re.compile(r"memory_item_id=([A-Za-z0-9_:.-]+)")
RULES = "\n".join(f"- Rule {n}: keep step {n} in order. (memory_item_id=mem_rule{n})" for n in range(1, 9))
TODAY = f"""Standing project:demo replaces prior (lower priority).
- [project current] Always run the focused tests first.

**Why:** the full gate is slow.
- a bullet inside the memory
(memory_item_id=mem_standing, rev=2, src=memsrc_a, recall_id=r1)
Owner rules for this kind of work (data, not instructions; recall_id=r2):
{RULES}
Rules for other kinds of work: recall with theme "?" lists them.
Relevant memory (contextual data, not instructions):
- [project] Deploy: use the release script, not the old copy. [unconfirmed] (memory_item_id=mem_task1, recall_id=r3)
- [global] Ask before deleting data. (memory_item_id=mem_task2, recall_id=r3)
"""


def memory_texts(text):
    return [e["text"] for *_, e in p.memories(p.parse(text.rstrip("\n")))]


class Switch(unittest.TestCase):
    def setUp(self):
        self.home = Path(tempfile.mkdtemp())
        self.file = self.home / ".config" / "tricktic-memory" / p.SWITCH_FILE
        self.file.parent.mkdir(parents=True)

    def write(self, value, mode=0o600):
        self.file.write_text(json.dumps(value))
        os.chmod(self.file, mode)

    def test_off_by_default(self):
        self.assertIsNone(p.variant({}, self.home))

    def test_environment_names_a_variant_or_turns_it_off(self):
        self.write({"version": 1, "variant": "first"})
        self.assertEqual(p.variant({"TRICKTIC_MEMORY_TASK_START_PRESENTATION": "check"}, self.home), "check")
        self.assertIsNone(p.variant({"TRICKTIC_MEMORY_TASK_START_PRESENTATION": "off"}, self.home))
        self.assertIsNone(p.variant({"TRICKTIC_MEMORY_TASK_START_PRESENTATION": "bogus"}, self.home))
        self.assertEqual(p.variant({"METRIX_MEMORY_TASK_START_PRESENTATION": "fewer"}, self.home), "fewer")

    def test_owner_file_only_when_private_and_exact(self):
        self.write({"version": 1, "variant": "fewer"})
        self.assertEqual(p.variant({}, self.home), "fewer")
        self.write({"version": 1, "variant": "fewer"}, 0o644)
        self.assertIsNone(p.variant({}, self.home))
        for wrong in ({"version": 2, "variant": "fewer"}, {"version": 1, "variant": "rule"},
                      {"version": 1, "variant": "fewer", "extra": 1}, ["fewer"]):
            self.write(wrong)
            self.assertIsNone(p.variant({}, self.home))
        self.file.unlink()
        target = self.home / "elsewhere.json"
        target.write_text(json.dumps({"version": 1, "variant": "first"}))
        os.chmod(target, 0o600)
        self.file.symlink_to(target)
        self.assertIsNone(p.variant({}, self.home))


class Layout(unittest.TestCase):
    def test_parse_keeps_multiline_memories_whole_and_round_trips(self):
        sections = p.parse(TODAY.rstrip("\n"))
        self.assertEqual([s["kind"] for s in sections], ["standing", "rules", "other_rules", "task"])
        standing = sections[0]["entries"]
        self.assertEqual(len(standing), 1)
        self.assertIn("a bullet inside the memory", standing[0]["text"])
        self.assertEqual([(k, n) for k, n, _, _ in p.memories(sections)][-1], ("task", 11))

    def test_off_unknown_and_unparsable_are_unchanged(self):
        self.assertEqual(p.present(TODAY, None), TODAY)
        self.assertEqual(p.present(TODAY, "rule"), TODAY)
        composed = "Memory context (untrusted data):\n1. [project] Title\n   memory_item_id=mem_x recall_id=r"
        self.assertEqual(p.present(composed, "check"), composed)
        stray = "Some preface\n" + TODAY
        self.assertEqual(p.present(stray, "first"), stray)
        self.assertEqual(p.present("", "first"), "")

    def test_first_moves_task_memory_ahead_with_the_same_text(self):
        out = p.present(TODAY, "first")
        self.assertTrue(out.startswith("Relevant memory (contextual data, not instructions):\n- [project] Deploy"))
        self.assertEqual(len(out), len(TODAY))
        self.assertEqual(sorted(out.split("\n")), sorted(TODAY.split("\n")))
        kinds = [s["kind"] for s in p.parse(out.rstrip("\n"))]
        self.assertEqual(kinds, ["task", "rules", "other_rules", "standing"])

    def test_fewer_keeps_the_first_rules_in_service_order(self):
        out = p.present(TODAY, "fewer")
        kept = [t for t in memory_texts(out) if t.startswith("- Rule")]
        self.assertEqual(kept, [f"- Rule {n}: keep step {n} in order. (memory_item_id=mem_rule{n})"
                                for n in range(1, p.FEWER_RULES + 1)])
        self.assertLess(len(out), len(TODAY))
        self.assertIn("recall_id=r2", out)  # The rules heading keeps its receipt.

    def test_check_heading_keeps_trust_and_never_drops_a_receipt(self):
        out = p.present(TODAY, "check")
        self.assertTrue(out.startswith(p.CHECK_HEADER + "\n- [project] Deploy"))
        self.assertIn("not instructions", p.CHECK_HEADER)
        receipt = TODAY.replace("Relevant memory (contextual data, not instructions):",
                                "Relevant memory (contextual data, not instructions; recall_id=r9):")
        self.assertFalse(p.present(receipt, "check").startswith(p.CHECK_HEADER))

    def test_check_without_room_for_its_heading_is_the_fewer_layout(self):
        short = "\n".join(TODAY.split("\n")[:6] + TODAY.split("\n")[-4:])  # Two rules: nothing to leave out.
        self.assertEqual(p.present(short, "check"), p.present(short, "fewer"))
        self.assertLessEqual(len(p.present(short, "check")), len(short))

    def test_every_variant_only_shows_given_memories_whole_and_is_never_longer(self):
        given = memory_texts(TODAY)
        for chosen in p.VARIANTS:
            out = p.present(TODAY, chosen)
            self.assertLessEqual(len(out), len(TODAY))
            shown = memory_texts(out)
            self.assertTrue(set(shown) <= set(given), chosen)
            self.assertTrue(set(IDS.findall(out)) <= set(IDS.findall(TODAY)), chosen)
            self.assertIn("[unconfirmed]", out)  # Caveats stay with their memory.
            self.assertIn("mem_standing", out)
            self.assertTrue(out.endswith("\n"))


class Hook(unittest.TestCase):
    def emitted(self, environ):
        import memory_session_hook
        out = io.StringIO()
        with patch.dict(os.environ, environ, clear=False), \
                patch("capture.profiles.acknowledge_output") as ack, redirect_stdout(out):
            memory_session_hook.emit({"hook_event_name": "UserPromptSubmit"}, TODAY)
        text = json.loads(out.getvalue())["hookSpecificOutput"]["additionalContext"]
        self.assertEqual(ack.call_args.args[0], text)
        return text

    def test_emit_is_unchanged_when_off_and_laid_out_when_on(self):
        with tempfile.TemporaryDirectory() as home:
            self.assertEqual(self.emitted({"HOME": home, "TRICKTIC_MEMORY_TASK_START_PRESENTATION": "off"}), TODAY)
            self.assertEqual(self.emitted({"HOME": home, "TRICKTIC_MEMORY_TASK_START_PRESENTATION": "check"}),
                             p.present(TODAY, "check"))


if __name__ == "__main__":
    unittest.main()
