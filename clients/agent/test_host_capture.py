"""EX-197: the host collector sends a session branch's written work as its own handoffs."""
import os
from pathlib import Path
import unittest
from unittest.mock import patch

import test_host
from host import capture


class WrittenWorkHandoffs(test_host.Fixture):
    def setUp(self):
        super().setUp()
        git = lambda *args: self.git(self.repo, "-c", "user.email=t@example.invalid", "-c", "user.name=T",
                                     "-c", "commit.gpgsign=false", *args)
        git("checkout", "-q", "-b", "main")
        (self.repo / "README.md").write_text("# My repo\n")
        git("add", "-A")
        git("commit", "-qm", "base")
        git("checkout", "-q", "-b", "agent/task")
        (self.repo / "docs").mkdir()
        (self.repo / "docs/ledger.md").write_text(
            "# Ledger\n\nThe ledger must be rebuilt before each release, because the old index keeps stale rows.\n")

    def payload(self, path, event):
        return {"session_id": "w-1", "transcript_path": str(path), "cwd": str(self.repo), "hook_event_name": event}

    def handoffs(self):
        return [c[1] for c in self.server.requests if c[0].endswith("/host/handoff")]

    def end(self, path, switch):
        with patch.dict(os.environ, {"TRICKTIC_MEMORY_CAPTURE_WRITTEN": switch}):
            return capture.capture(self.payload(path, "SessionEnd"), "claude")

    def test_session_end_sends_the_branch_markdown_beside_the_session_handoff(self):
        path = self.transcript("w-1", "Tidy the ledger page")
        self.assertEqual(self.end(path, "1"), "captured")
        sent = self.handoffs()
        self.assertEqual([h["phase"] for h in sent], ["final", "compact"])
        self.assertNotIn("Written", sent[0]["summary"])
        self.assertEqual(sent[1]["summary"].splitlines()[1], "Written by the agent in ledger.md: The ledger must be "
                         "rebuilt before each release, because the old index keeps stale rows.")
        self.assertEqual(sent[1]["files_touched"], [str(self.repo / "docs/ledger.md")])
        self.assertEqual((sent[1]["usage"], sent[1]["effort"], sent[1]["commands_run"]), ({}, {}, []))
        self.assertNotEqual(sent[0]["key"], sent[1]["key"])

    def test_nothing_written_is_sent_without_the_switch_or_before_the_end(self):
        path = self.transcript("w-1", "Tidy the ledger page")
        with patch.dict(os.environ, {"TRICKTIC_MEMORY_CAPTURE_WRITTEN": "1"}):
            self.assertEqual(capture.capture(self.payload(path, "Stop"), "claude"), "captured")
        self.transcript("w-1", "And the index")
        self.assertEqual(self.end(path, "0"), "captured")
        self.assertEqual([h["phase"] for h in self.handoffs()], ["checkpoint", "final"])

    def test_a_later_end_sends_only_new_written_sentences(self):
        path = self.transcript("w-1", "Tidy the ledger page")
        self.end(path, "1")
        self.transcript("w-1", "Resume and add one rule")
        with (self.repo / "docs/ledger.md").open("a") as out:
            out.write("\nA reader never writes to the ledger directly; it asks the service.\n")
        self.end(path, "1")
        written = [h["summary"].splitlines()[1:] for h in self.handoffs() if h["phase"] == "compact"]
        self.assertEqual(len(written), 2)
        self.assertEqual(written[1], ["Written by the agent in ledger.md: A reader never writes to the ledger "
                                      "directly; it asks the service."])


if __name__ == "__main__":
    unittest.main()


class ConversationHandoffs(test_host.Fixture):
    """EX-202: the Writer gets the conversation itself, split into parts."""

    def payload(self, path, event):
        return {"session_id": "c-1", "transcript_path": str(path), "cwd": str(self.repo), "hook_event_name": event}

    def handoffs(self):
        return [c[1] for c in self.server.requests if c[0].endswith("/host/handoff")]

    def run_hook(self, path, event):
        with patch.dict(os.environ, {"TRICKTIC_MEMORY_CAPTURE_WRITTEN": "0"}):
            return capture.capture(self.payload(path, event), "claude")

    def test_checkpoints_stay_short_and_the_end_sends_every_message_in_order(self):
        from capture.excerpts import CONVERSATION_BYTES
        said = [f"Message {i}: the batch {i} ships only after the review of batch {i - 1}. " + "detail " * 300
                for i in range(60)]
        path = self.transcript("c-1", *said[:30])
        self.assertEqual(self.run_hook(path, "Stop"), "captured")
        self.transcript("c-1", *said[30:])
        self.assertEqual(self.run_hook(path, "SessionEnd"), "captured")
        for _ in range(10):
            self.run_hook(path, "Stop")  # Each hook drains at most three queued handoffs.
        sent = self.handoffs()
        self.assertEqual(sent[0]["phase"], "checkpoint")
        self.assertLessEqual(len(sent[0]["summary"].encode()), 4800)
        parts = sent[1:]
        self.assertEqual([h["phase"] for h in parts], ["final"] + ["compact"] * (len(parts) - 1))
        self.assertGreater(len(parts), 2)
        self.assertTrue(all(len(h["summary"].encode()) <= CONVERSATION_BYTES for h in parts))
        joined = "\n".join(h["summary"] for h in parts)
        positions = [joined.index(f"Message {i}:") for i in range(60)]
        self.assertEqual(positions, sorted(positions))
        self.assertEqual(len({h["key"] for h in parts}), len(parts))
        # Every part names the session's files, so a never-capture path refuses all of them.
        self.assertEqual({tuple(h["files_touched"]) for h in parts}, {tuple(parts[0]["files_touched"])})
        self.assertEqual([h["usage"] for h in parts[1:]], [{}] * (len(parts) - 1))

    def test_a_later_end_sends_only_what_was_said_since(self):
        path = self.transcript("c-1", "The ledger lives in the lilac cabinet.")
        self.run_hook(path, "SessionEnd")
        self.transcript("c-1", "Move the ledger to the red cabinet from now on.")
        self.run_hook(path, "SessionEnd")
        first, second = self.handoffs()
        self.assertIn("lilac", first["summary"])
        self.assertIn("red cabinet", second["summary"])
        self.assertNotIn("lilac", second["summary"])
