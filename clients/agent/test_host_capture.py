"""EX-197: the host collector sends a session branch's written work as its own handoffs."""
import json
import os
from pathlib import Path
import shutil
import time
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


class ReclaimedCodexRollouts(test_host.Fixture):
    """EX-270: the ADE runs Codex in a per-session home and moves the rollout
    into the owner's sessions directory at teardown; capture follows it."""
    THREAD = "0b6f3c1e-4a2d-4f7b-9c1e-2d3f4a5b6c7d"
    RELATIVE = Path("2026/12/10") / f"rollout-2026-12-10T10-00-00-{THREAD}.jsonl"

    def setUp(self):
        super().setUp()
        self.runtime = self.home / ".example-project-codex-runtime/codex-home/daemon/ade-session"
        self.live = self.runtime / "sessions" / self.RELATIVE
        self.live.parent.mkdir(parents=True)
        self.write(self.live, "Synthetic first Codex request")

    def write(self, path, *prompts):
        with path.open("a") as f:
            if not path.stat().st_size if path.exists() else True:
                f.write(json.dumps({"type": "session_meta", "payload": {"id": self.THREAD, "cwd": str(self.repo)}}) + "\n")
            for prompt in prompts:
                f.write(json.dumps({"type": "event_msg", "payload": {"type": "user_message", "message": prompt}}) + "\n")

    def reclaim(self, *under):
        moved = self.home.joinpath(".codex/sessions", *under) / self.RELATIVE
        moved.parent.mkdir(parents=True)
        shutil.copyfile(self.live, moved)  # A copy: a new inode, as the daemon writes it.
        shutil.rmtree(self.runtime)
        return moved

    def payload(self, event, path=None):
        payload = {"session_id": self.THREAD, "cwd": str(self.repo), "hook_event_name": event}
        if path is not None:
            payload["transcript_path"] = str(path)
        return payload

    def handoffs(self):
        return [c[1] for c in self.server.requests if c[0].endswith("/host/handoff")]

    def drain(self):
        state = capture.HostState(self.home / "state/capture")
        try:
            with state.locked():
                state.drain()
        finally:
            state.close()

    def test_lookup_prefers_the_largest_durable_copy_and_refuses_lookalikes(self):
        from capture.collector import durable_codex_rollout
        self.assertIsNone(durable_codex_rollout(self.THREAD, str(self.live)))  # Still in the runtime home only.
        moved = self.reclaim("recovered/remote-session-reclaim", "ade-session")
        self.assertEqual(durable_codex_rollout(self.THREAD, str(self.live)), moved)
        self.assertEqual(durable_codex_rollout(self.THREAD), moved)
        longer = self.home / ".codex/sessions/recovered/remote-session-reclaim" / self.RELATIVE
        longer.parent.mkdir(parents=True)
        longer.write_bytes(moved.read_bytes() + b"{}\n")
        self.assertEqual(durable_codex_rollout(self.THREAD, str(self.live)), longer)
        link = self.home / ".codex/sessions" / self.RELATIVE
        link.parent.mkdir(parents=True)
        link.symlink_to(self.home / "plain")
        self.assertEqual(durable_codex_rollout(self.THREAD, str(self.live)), longer)
        with self.assertRaises(ValueError):
            durable_codex_rollout("../../etc/passwd")

    def test_larger_impostor_and_subagent_are_never_captured(self):
        from capture.collector import durable_codex_rollout
        moved = self.reclaim("recovered/remote-session-reclaim")
        wrong = self.home / ".codex/sessions" / self.RELATIVE
        wrong.parent.mkdir(parents=True)
        for meta in [{"id": "another-thread"}, {"id": self.THREAD, "source": {"subagent": {}}}]:
            wrong.write_bytes(json.dumps({"type": "session_meta", "payload": meta}).encode() + b"\n" + moved.read_bytes())
            self.assertEqual(durable_codex_rollout(self.THREAD, self.live), moved)
            self.assertEqual(capture.capture(self.payload("SessionEnd", wrong), "codex"), "source_unavailable")
        with patch("os.getuid", return_value=os.getuid() + 1):
            self.assertIsNone(durable_codex_rollout(self.THREAD))
        self.assertFalse(self.handoffs())

    def test_process_exit_and_a_copy_after_final_do_not_duplicate_it(self):
        self.assertEqual(capture.capture(self.payload("SessionEnd", self.live), "codex"), "captured")
        moved = self.reclaim()
        self.assertEqual(capture.capture(self.payload("ProcessExit", self.live), "codex"), "unchanged")
        self.assertEqual(capture.capture(self.payload("SessionEnd", moved), "codex"), "unchanged")
        self.assertEqual(len(self.handoffs()), 1)
        with moved.open("a") as f:
            f.write('{"type":"event_msg","payload":{"type":"task_complete"}}\n')
        self.assertEqual(capture.capture(self.payload("ProcessExit", moved), "codex"), "unchanged")
        self.assertEqual(len(self.handoffs()), 1)
        self.write(moved, "A new user turn after resuming")
        self.assertEqual(capture.capture(self.payload("SessionEnd", moved), "codex"), "captured")
        self.assertEqual(len(self.handoffs()), 2)

    def test_sweep_orders_both_roots_and_counts_failed_attempts_against_one_limit(self):
        for n in range(capture.SWEEP_LIMIT + 2):
            scope = capture.GLOBAL if n < 2 else "project:my-repo"
            session = f"s-{n}"
            state = capture.HostState(capture._root(scope))
            try:
                with state.locked():
                    state.save(capture.source_id("claude", session), dict(agent="claude", session_id=session,
                               scope=scope, cwd=str(self.repo), path=str(self.live), updated=n))
            finally:
                state.close()
        with patch.object(capture, "capture", return_value="malformed") as attempt:
            capture.sweep(now=time.time() + 2 * capture.IDLE_SECONDS)
        self.assertEqual([call.args[0]["session_id"] for call in attempt.call_args_list],
                         [f"s-{n}" for n in range(capture.SWEEP_LIMIT)])

    def test_sweep_can_follow_a_rollout_noted_before_its_header(self):
        self.live.write_bytes(b"")
        capture.note_session(self.payload("SessionStart", self.live), "codex")
        self.write(self.live, "Only user prompt")
        self.reclaim()
        self.assertEqual(capture.sweep(now=time.time() + 2 * capture.IDLE_SECONDS), 1)
        self.drain()
        self.assertEqual(len(self.handoffs()), 1)

    def test_default_lookup_uses_the_largest_verified_copy_across_all_locations(self):
        with patch.dict(os.environ, {"CODEX_HOME": str(self.home / ".codex")}):
            smaller = self.home / ".codex/sessions" / self.RELATIVE
            smaller.parent.mkdir(parents=True)
            shutil.copyfile(self.live, smaller)
            self.write(self.live, "A later prompt")
            moved = self.reclaim("recovered/remote-session-reclaim")
            self.assertEqual(capture.transcript(self.payload("ProcessExit"), "codex")[0], moved)

    def test_teardown_capture_finds_the_rollout_after_the_runtime_home_is_gone(self):
        self.reclaim("recovered/remote-session-reclaim")
        with patch.dict(os.environ, {"CODEX_HOME": str(self.runtime)}):
            self.assertEqual(capture.capture(self.payload("ProcessExit"), "codex"), "captured")
        self.assertEqual(self.handoffs()[-1]["phase"], "final")

    def test_sweep_closes_a_session_whose_rollout_was_moved_and_keeps_its_cursor(self):
        self.assertEqual(capture.capture(self.payload("UserPromptSubmit", self.live), "codex", "checkpoint"), "captured")
        self.write(self.live, "Synthetic second Codex request")
        moved = self.reclaim("recovered/remote-session-reclaim", "ade-session")
        old = time.time() - 2 * capture.IDLE_SECONDS
        os.utime(moved, (old, old))
        before = len(self.handoffs())
        self.assertEqual(capture.sweep(now=time.time() + 2 * capture.IDLE_SECONDS), 1)
        self.drain()
        final = self.handoffs()[before:]
        self.assertEqual([h["phase"] for h in final], ["final"])
        self.assertTrue(final[0]["effort"]["complete"])  # The cursor survived the move.
        self.assertEqual(capture.sweep(now=time.time() + 4 * capture.IDLE_SECONDS), 0)

    def test_a_session_whose_close_keeps_failing_stops_holding_sweep_slots(self):
        self.assertEqual(capture.capture(self.payload("UserPromptSubmit", self.live), "codex", "checkpoint"), "captured")
        old = time.time() - 2 * capture.IDLE_SECONDS
        os.utime(self.live, (old, old))
        with patch.object(capture, "capture", return_value="malformed") as attempt:
            for _ in range(capture.SWEEP_ATTEMPTS + 2):
                capture.sweep(now=time.time() + 2 * capture.IDLE_SECONDS)
        self.assertEqual(attempt.call_count, capture.SWEEP_ATTEMPTS)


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


class OwnerHistory(test_host.Fixture):
    def test_checkpoint_compact_and_resume_keep_real_requests_in_both_clients(self):
        from host import hook
        from test_capture_excerpts import ASK, HEADER, HELD, LEAD, SKIPPED, message, write
        wake = HELD + "\n\n" + SKIPPED + ASK + "Which shelf?\n" + "例" * 800 + " " + LEAD
        for agent in ("claude", "codex"):
            with self.subTest(agent=agent):
                sid = "01234567-89ab-4cde-8123-456789abcdef"
                path = self.home / f"rollout-2026-12-18T10-00-00-{sid}.jsonl"
                payload = dict(session_id=sid, transcript_path=str(path), cwd=str(self.repo))
                rows = [{"type": "session_meta", "payload": {"id": sid}}] if agent == "codex" else []
                for text in [HEADER, "Check the shelf.", "Use password=synthetic-sensitive here.",
                             "No, check the index.", wake]:
                    rows.append(message(agent, "user", text))
                    if agent == "codex":
                        rows.append({"type": "event_msg", "payload": {"type": "user_message", "message": text}})
                write(path, rows)
                self.assertEqual(capture.capture(payload, agent, "checkpoint"), "captured")
                self.assertEqual(capture.capture(payload, agent, "compact"), "captured")
                checkpoint, compact = [h["summary"] for u, h, _ in self.server.requests
                                       if u.endswith("/host/handoff")][-2:]
                self.assertEqual(checkpoint, "Asked: No, check the index.")
                self.assertEqual(compact.count("Earlier user: "), 3)
                self.assertNotIn("synthetic-sensitive", compact)
                self.assertNotIn("Managed child", compact)
                for source in ("compact", "resume"):
                    brief = hook.session(dict(payload, hook_event_name="SessionStart", source=source), agent)
                    self.assertTrue(brief.endswith("Earlier in this session you were asked:\n"
                                                   "- Check the shelf.\n- No, check the index."))

    def test_pre_upgrade_checkpoint_recovers_unsent_requests_before_the_next_capture(self):
        from test_capture_excerpts import ASK, HEADER, ROOT
        path = self.transcript("old", "Do not replay this already extracted prompt.")
        payload = dict(session_id="old", transcript_path=str(path), cwd=str(self.repo))
        self.assertEqual(capture.capture(payload, "claude", "checkpoint"), "captured")
        state = capture.HostState(self.home / "state/capture")
        try:
            with state.locked():
                source = capture.source_id("claude", "old")
                record = state.get(source)
                progress = record["progress"]
                progress.pop("owner_history")
                wake = ASK + "x " * 400 + ROOT
                progress.update(first_prompt=HEADER, last_prompt=wake[:600], answer="",
                                conversation=[["user", "Original."], ["assistant", wake],
                                              ["user", "Redirect."], ["user", wake]])
                state.save(source, record)
        finally:
            state.close()
        self.assertEqual(capture.recent_prompts(payload, "claude"), ["Original.", "Redirect."])
        self.assertEqual(capture.capture(payload, "claude", "compact"), "captured")
        summary = [h["summary"] for u, h, _ in self.server.requests if u.endswith("/host/handoff")][-1]
        self.assertEqual(summary, f"Earlier user: Original.\nEarlier assistant: {wake}\nEarlier user: Redirect.")


if __name__ == "__main__":
    unittest.main()
