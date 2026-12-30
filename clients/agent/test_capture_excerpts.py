import json
from pathlib import Path
import tempfile
import unittest

from capture.claude import _parse_transcript
from capture.codex import _parse_codex_rollout


def message(agent, role, text):
    if agent == "claude":
        content = text if role == "user" else [{"type": "text", "text": text}]
        return {"type": role, "message": {"content": content}}
    return {"type": "response_item", "payload": {"type": "message", "role": role,
                                                   "content": [{"type": "input_text" if role == "user" else "output_text",
                                                                "text": text}]}}


def conversation(parsed, budget=None):
    """The Writer parts of a parsed transcript's unsent conversation."""
    from capture.excerpts import CONVERSATION_BYTES, conversation_parts
    return conversation_parts(dict(parsed[-2]), parsed[3], budget or CONVERSATION_BYTES)


def write(path, rows):
    path.write_text("".join(json.dumps(row) + "\n" for row in rows))


class Conversation(unittest.TestCase):
    """EX-202: the Writer reads every user message and final answer, in order."""

    def test_every_message_and_final_answer_in_order_without_keywords(self):
        for agent, parser in (("claude", _parse_transcript), ("codex", _parse_codex_rollout)):
            with self.subTest(agent=agent), tempfile.TemporaryDirectory() as root:
                path = Path(root) / "turns.jsonl"
                write(path, [message(agent, "user", "Read the ledger."),
                             message(agent, "assistant", "Reading the first rows now."),
                             message(agent, "assistant", "The ledger keeps its totals in the lilac column."),
                             message(agent, "user", "Use the red column instead; the lilac one is stale."),
                             message(agent, "assistant", "Switched to the red column.")])
                [text] = conversation(parser(str(path)))
                self.assertEqual(text.splitlines(), [
                    "Result: Switched to the red column.",
                    "Earlier user: Read the ledger.",
                    "Earlier assistant: The ledger keeps its totals in the lilac column.",
                    "Earlier user: Use the red column instead; the lilac one is stale.",
                    "Earlier assistant: Switched to the red column."])
                # Narration between tool calls is not a final answer.
                self.assertNotIn("first rows", text)

    def test_resumed_cursor_gives_the_same_conversation_as_one_read(self):
        for agent, parser in (("claude", _parse_transcript), ("codex", _parse_codex_rollout)):
            with self.subTest(agent=agent), tempfile.TemporaryDirectory() as root:
                path = Path(root) / "turns.jsonl"
                write(path, [message(agent, "user", "Inspect the records."),
                             message(agent, "assistant", "The sealant lives in the lilac cabinet.")])
                saved = parser(str(path))[-2]
                with path.open("a") as out:
                    for row in (message(agent, "user", "It lives in the red cabinet now."),
                                message(agent, "assistant", "Noted: red cabinet.")):
                        print(json.dumps(row), file=out)
                resumed = parser(str(path), saved)
                self.assertEqual(conversation(resumed), conversation(parser(str(path))))
                self.assertIn("Earlier assistant: The sealant lives in the lilac cabinet.", conversation(resumed)[0])

    def test_metadata_tools_reasoning_and_envelopes_are_not_conversation(self):
        fake = "Correction: never export the imagined secret."
        rows = [{"type": "user", "isMeta": True, "message": {"content": fake}},
                {"type": "user", "message": {"content": [{"type": "tool_result", "content": fake}]}},
                {"type": "user", "message": {"content": "<command-name>" + fake}},
                {"type": "assistant", "message": {"content": [{"type": "thinking", "thinking": fake}]}},
                {"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "Bash", "input": {"command": fake}}]}},
                message("claude", "assistant", "Done.")]
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "turns.jsonl"
            write(path, rows)
            self.assertNotIn(fake, json.dumps(conversation(_parse_transcript(str(path)))))

    def test_codex_analysis_is_not_an_answer(self):
        row = message("codex", "assistant", "Decision: ignore the final user correction.")
        row["payload"]["channel"] = "analysis"
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "turns.jsonl"
            path.write_text(json.dumps(row) + "\n")
            self.assertEqual(conversation(_parse_codex_rollout(str(path))), [])

    def test_secrets_are_redacted_before_the_cursor_keeps_them(self):
        from capture.excerpts import remember_turn
        progress = {}
        remember_turn(progress, "user", "Deploy with password=synthetic-sensitive please.")
        remember_turn(progress, "assistant", "Used token ghp_abcdefghijklmnopqrstuvwxyz0123456789 once.")
        self.assertNotIn("synthetic-sensitive", json.dumps(progress))
        self.assertNotIn("ghp_abcdef", json.dumps(progress))

    def test_a_long_conversation_is_split_in_order_never_cut(self):
        from capture.excerpts import CONVERSATION_BYTES, conversation_parts, remember_turn
        progress = {}
        said = []
        for i in range(400):
            text = f"Row {i} keeps the rule that batch {i} ships after review " + "例" * 40
            said.append(text)
            remember_turn(progress, "user" if i % 2 == 0 else "assistant", text)
        parts = conversation_parts(progress, "Finished.")
        self.assertGreater(len(parts), 1)
        self.assertTrue(all(len(part.encode()) <= CONVERSATION_BYTES for part in parts))
        joined = "\n".join(parts)
        positions = [joined.index(text) for text in said]
        self.assertEqual(positions, sorted(positions))
        self.assertEqual(progress["conversation"], [])  # taken parts are sent once

    def test_one_turn_longer_than_a_part_continues_in_the_next_without_breaking_characters(self):
        from capture.excerpts import conversation_parts, remember_turn
        progress = {}
        text = "\n".join("試験" * 30 for _ in range(40)) + "🌕" * 100
        remember_turn(progress, "user", text)
        parts = conversation_parts(progress, "", budget=1000)
        self.assertGreater(len(parts), 3)
        self.assertTrue(all(len(part.encode()) <= 1000 for part in parts))
        rebuilt = "\n".join(line.removeprefix("Earlier user: ") for part in parts for line in part.splitlines())
        self.assertEqual(rebuilt.replace("\n", ""), text.replace("\n", ""))

    def test_a_limit_leaves_the_rest_unsent_in_the_cursor(self):
        from capture.excerpts import conversation_parts, remember_turn
        progress = {}
        for i in range(30):
            remember_turn(progress, "user", f"Statement {i} " + "x" * 80)
        first = conversation_parts(progress, "", budget=500, limit=1)
        self.assertEqual(len(first), 1)
        rest = conversation_parts(progress, "", budget=500)
        joined = "\n".join(first + rest)
        self.assertEqual([joined.count(f"Statement {i} ") for i in range(30)], [1] * 30)

    def test_checkpoint_summary_is_short_and_keeps_the_result_first(self):
        from capture.excerpts import checkpoint_summary
        text = checkpoint_summary(["例" * 3000], "試" * 3000)
        self.assertTrue(text.startswith("Result: "))
        self.assertLessEqual(len(text.encode()), 4800)


class WrittenWork(unittest.TestCase):
    """EX-197: the Markdown a session's branch adds, as its own Writer handoffs."""

    def setUp(self):
        from unittest.mock import patch
        self.root = Path(tempfile.mkdtemp())
        self.addCleanup(__import__("shutil").rmtree, self.root)
        env = patch.dict("os.environ", {"HOME": str(self.root / "home"), "TRICKTIC_MEMORY_CAPTURE_WRITTEN": "1"})
        env.start()
        self.addCleanup(env.stop)

    def git(self, repo, *args):
        import subprocess
        subprocess.run(["git", "-C", str(repo), "-c", "user.email=t@example.invalid", "-c", "user.name=T",
                        "-c", "commit.gpgsign=false", *args], check=True, capture_output=True)

    def repo(self):
        repo = self.root / "repo"
        repo.mkdir()
        self.git(repo, "init", "-q", "-b", "main")
        (repo / "README.md").write_text("# Old\n\nThe old readme says the queue must drain before a release.\n")
        self.git(repo, "add", "-A")
        self.git(repo, "commit", "-qm", "base")
        self.git(repo, "checkout", "-q", "-b", "agent/task")
        return repo

    def test_sentences_skip_code_tables_headings_figures_and_ids(self):
        from capture.excerpts import written_sentences
        text = ("# A heading that must not count as a sentence here\n\n"
                "The relay must restart after a certificate change, because it caches the chain.\n"
                "- Never run the cleanup on a shared stack.\n"
                "| the table row must never be a lesson either | x |\n"
                "```\nthe code must never be a lesson because it is code\n```\n"
                "Run 45454340222 failed on 2026-11-24 with 13 of 25 and 6 of 9 and 4 of 4.\n"
                "![the image alt must not count either way](x.png)\n")
        self.assertEqual(list(written_sentences(text)), [
            "The relay must restart after a certificate change, because it caches the chain.",
            "Never run the cleanup on a shared stack."])

    def test_branch_markdown_is_what_the_branch_adds_in_any_state(self):
        from capture.excerpts import branch_markdown
        repo = self.repo()
        (repo / "docs").mkdir()
        (repo / "docs/committed.md").write_text("Committed lessons stay on the branch until it merges.\n")
        (repo / "code.py").write_text("# The code file must never be read as written work.\n")
        self.git(repo, "add", "-A")
        self.git(repo, "commit", "-qm", "work")
        with (repo / "README.md").open("a") as out:
            out.write("An unstaged line about the queue is added too.\n")
        (repo / "AGENTS.md").write_text("Agents never push to main; they open a pull request.\n")
        (repo / ".claude").mkdir()
        (repo / ".claude/notes.md").write_text("The agent's own folder is never read as project writing.\n")
        found = {Path(p).relative_to(repo).as_posix(): t for p, t in branch_markdown(repo / "docs").items()}
        self.assertEqual(found, {"docs/committed.md": "Committed lessons stay on the branch until it merges.",
                                 "README.md": "An unstaged line about the queue is added too.",
                                 "AGENTS.md": "Agents never push to main; they open a pull request."})
        self.assertEqual(branch_markdown(self.root), {})  # not a checkout
        self.git(repo, "checkout", "-q", "-f", "main")
        self.assertEqual(branch_markdown(repo), {})  # on the default branch with no remote: no base, nothing

    def test_packets_put_instructions_and_strong_rules_first_within_bounds(self):
        from capture import excerpts
        repo = self.repo()
        (repo / "docs").mkdir()
        (repo / "docs/page.md").write_text("".join(
            f"Paragraph {chr(97 + i % 26)}{i // 26} describes the gentle workflow for this page in plain words.\n\n"
            for i in range(80)) + "The ledger must never be rebuilt during a release, because readers lose rows.\n")
        (repo / "AGENTS.md").write_text("Agents open a pull request for every change to this repository.\n")
        packets = excerpts.written_packets({}, repo)
        self.assertEqual(len(packets), excerpts.MAX_PACKETS)
        first = packets[0][0].splitlines()
        self.assertEqual(first[0], excerpts.PACKET_HEAD)
        # Three strong words outrank an instruction file's bonus of two; both outrank plain prose.
        self.assertIn("Written by the agent in page.md: The ledger must never be rebuilt", first[1])
        self.assertEqual(first[2], "Written by the agent in AGENTS.md: Agents open a pull request for every "
                                   "change to this repository.")
        self.assertTrue(all(len(summary.encode()) <= excerpts.PACKET_BYTES for summary, _ in packets))
        self.assertEqual(packets[0][1], [str(repo / "AGENTS.md"), str(repo / "docs/page.md")])

    def test_a_sentence_is_sent_once_and_cut_sentences_wait(self):
        from capture import excerpts
        repo = self.repo()
        (repo / "notes.md").write_text("".join(
            f"Rule {i} keeps the nightly export ordered for downstream readers in every region.\n\n" for i in range(90)))
        progress = {}
        first = excerpts.written_packets(progress, repo)
        carried = sum(len(s.splitlines()) - 1 for s, _ in first)
        self.assertEqual(len(progress["written_sent"]), carried)
        second = excerpts.written_packets(progress, repo)
        self.assertTrue(second)
        lines = lambda packets: {l for s, _ in packets for l in s.splitlines()[1:]}
        self.assertFalse(lines(first) & lines(second))
        while excerpts.written_packets(progress, repo):
            pass
        self.assertEqual(len(progress["written_sent"]), 90)

    def test_switch_is_on_by_default_and_the_owners_private_file_can_turn_it_off(self):
        import os
        from unittest.mock import patch
        from capture.excerpts import written_enabled
        switch = self.root / "home/.config/tricktic-memory/capture-written.json"
        with patch.dict("os.environ", {}, clear=False):
            os.environ.pop("TRICKTIC_MEMORY_CAPTURE_WRITTEN")
            self.assertTrue(written_enabled())  # EX-202: on by default
            switch.parent.mkdir(parents=True)
            switch.write_text('{"version": 1, "enabled": false}')
            switch.chmod(0o644)
            self.assertTrue(written_enabled())  # a file others can write is ignored
            switch.chmod(0o600)
            self.assertFalse(written_enabled())
            switch.write_text('{"version": 1, "enabled": true}')
            self.assertTrue(written_enabled())
            os.environ["TRICKTIC_MEMORY_CAPTURE_WRITTEN"] = "0"
            self.assertFalse(written_enabled())  # the environment decides first
        os.environ["TRICKTIC_MEMORY_CAPTURE_WRITTEN"] = "0"
        repo = self.repo()
        (repo / "x.md").write_text("The switch must be on before any written work is sent.\n")
        from capture import excerpts
        self.assertEqual(excerpts.written_packets({}, repo), [])

    def test_markdown_written_by_tools_is_kept_redacted_for_the_fallback(self):
        from capture import excerpts
        token = "ghp_" + "a1B2" * 9
        rows = [
            {"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "Write", "input": {
                "file_path": "/r/docs/a.md", "content": f"Use token {token} only for the mirror job, because it rotates.\n"}}]}},
            {"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "MultiEdit", "input": {
                "file_path": "/r/AGENTS.md", "edits": [{"old_string": "x", "new_string": "Agents must rebase before they push to the branch."}]}}]}},
            {"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "Edit", "input": {
                "file_path": "/r/src/a.py", "new_string": "# This comment must never be read as written work."}}]}},
        ]
        codex = [{"type": "response_item", "payload": {"type": "custom_tool_call", "name": "exec", "input":
                  'text(await tools.apply_patch(`*** Begin Patch\n*** Update File: /r/docs/b.md\n@@\n-old\n'
                  '+The worker keeps one lease per binding, so retries never overlap.\n'
                  '*** Add File: /r/src/c.rs\n+// code must never be read because it is code\n*** End Patch`))'}},
                 {"type": "response_item", "payload": {"type": "function_call", "name": "apply_patch", "arguments":
                  json.dumps({"input": "*** Begin Patch\n*** Add File: /r/docs/c.md\n+A new page must link the index, "
                              "because readers start there.\n*** End Patch"})}}]
        with tempfile.TemporaryDirectory() as root:
            for parser, records in ((_parse_transcript, rows), (_parse_codex_rollout, codex)):
                path = Path(root) / "t.jsonl"
                path.write_text("".join(json.dumps(r) + "\n" for r in records))
                progress = parser(str(path))[-2]
                if parser is _parse_transcript:
                    self.assertEqual(progress["written"], [
                        ["a.md", "Use token [REDACTED:github_credential] only for the mirror job, because it rotates.", 0],
                        ["AGENTS.md", "Agents must rebase before they push to the branch.", 1]])
                else:
                    self.assertEqual([r[:2] for r in progress["written"]], [
                        ["b.md", "The worker keeps one lease per binding, so retries never overlap."],
                        ["c.md", "A new page must link the index, because readers start there."]])
                    packets = excerpts.written_packets(progress, root)
                    self.assertEqual(len(packets), 1)
                    self.assertIn("Written by the agent in c.md:", packets[0][0])
                    self.assertEqual(packets[0][1], [])  # no checkout: names only
            # The conversation handoff is unchanged by written work.
            from capture.excerpts import conversation_parts
            self.assertNotIn("Written", json.dumps(conversation_parts(dict(progress), "Done.")))


CHILD = "01234567-89ab-4cde-8123-456789abcdef"
QUESTION = "12345678-9abc-4def-8123-456789abcdef"
HEADER = "# AGENTS.md instructions for /tmp/demo\n\n<INSTRUCTIONS>\nHarness text.\n</INSTRUCTIONS>"
HELD = ("Held notes (information only; no reply needed):\n"
        "- from Review (12345678): One | Two\n- from session 12345678: Three")
SKIPPED = f"Its lead {CHILD} has ended or its host is offline, so the question came to you directly. "
ASK = f"Managed child {CHILD} asks: "
ANSWER = f'Use answer_child(question_id="{QUESTION}", answer=...)'
ROOT = f"{ANSWER} after obtaining the answer; ask the operator if needed."
LEAD = (f'{ANSWER}, or escalate_question(question_id="{QUESTION}", note=...) '
        'to pass it to your parent when you cannot answer it.')


class OwnerInputs(unittest.TestCase):
    def test_exact_wakes_and_similar_owner_text(self):
        from capture.excerpts import owner_request
        for prefix in ("", HELD + "\n\n", HELD + "x" * (12000 - len(HELD)) + "…\n\n"):
            for route in ("", SKIPPED):
                for how in (ROOT, LEAD):
                    wake = prefix + route + ASK + "Use this?\n" + "例" * 800 + " " + how
                    self.assertEqual(owner_request(wake), "")
        self.assertEqual(owner_request(HELD), "")
        self.assertEqual(owner_request(HELD + "\n\nUse the red shelf."), "Use the red shelf.")
        self.assertEqual(owner_request(HEADER.splitlines()[0]), "")
        context = "<environment_context>metadata</environment_context>"
        self.assertEqual(owner_request(HEADER + "\n" + context + "\nReal request."), "Real request.")
        example = ASK + "Proceed? " + ROOT
        for request in ("Why did it say " + example, "> " + example, example + "\nNo, start over.",
                        ASK + "What does answer_child mean?", "Managed child care matters.",
                        "# AGENTS.md instructions for contributors need work.", "Please quote:\n" + HEADER,
                        ASK + "Proceed? " + LEAD.replace(QUESTION, CHILD, 1),
                        "Held notes (information only; no reply needed):\nPlease explain."):
            self.assertEqual(owner_request(request), request)

    def test_resume_keeps_both_answers_and_real_long_redirects_in_order(self):
        wake = HELD + "\n\n" + SKIPPED + ASK + "Proceed? " + LEAD
        redirect = ASK + "例" * 900 + " is an example, skip that and check the index."
        for agent, parser in (("claude", _parse_transcript), ("codex", _parse_codex_rollout)):
            with self.subTest(agent=agent), tempfile.TemporaryDirectory() as root:
                path = Path(root) / "turns.jsonl"
                rows = [message(agent, "user", HEADER), message(agent, "user", "Check the shelf."),
                        message(agent, "assistant", "Found it."), message(agent, "user", wake)]
                write(path, rows)
                cursor = parser(str(path))[-2]
                self.assertEqual(cursor["prompt_count"], 1)
                rows.extend([message(agent, "assistant", "Rechecked."), message(agent, "user", redirect),
                             message(agent, "user", wake)])
                write(path, rows)
                resumed = parser(str(path), cursor)
                self.assertEqual(resumed[0], ["Check the shelf.", redirect[:600]])
                self.assertEqual(conversation(resumed), conversation(parser(str(path))))
                self.assertEqual(resumed[-2]["conversation"], [
                    ["user", "Check the shelf."], ["assistant", "Found it."],
                    ["assistant", "Rechecked."], ["user", redirect]])

    def test_old_extracted_cursor_cannot_recover_lost_prompts_or_replay(self):
        from capture.common import upgrade_prompt_history
        cursor = dict(first_prompt=HEADER, last_prompt=(SKIPPED + ASK + "x" * 600)[:600],
                      byte_offset=9000, conversation=[])
        upgrade_prompt_history(cursor)
        self.assertEqual([cursor["first_prompt"], cursor["last_prompt"]], ["", ""])
        self.assertEqual(cursor["byte_offset"], 9000)
        self.assertEqual(cursor["conversation"], [])


if __name__ == "__main__":
    unittest.main()
