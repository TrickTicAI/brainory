"""EX-296: a finished recall is not thrown away because others use the receipt store."""
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time
import types
import unittest
from unittest.mock import patch
import uuid

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))
from capture import state as store  # noqa: E402
from host import memory  # noqa: E402

PROCESSES = int(os.environ.get("MEMORY_TEST_PROCESSES", "8"))
EACH = 40
# One process of a computer: it waits for the start, then saves without a pause.
CALLER = """
import json, sys, uuid
sys.path.insert(0, sys.argv[1])
from host import memory
# They wait 600 seconds: longer than any computer needs. How long 5 seconds are for 8 processes depends on the
# computer (measured with scripts/dev/speed/receipts.py); that nothing is lost does not.
print("ready", flush=True)
sys.stdin.readline()
lost = []
for n in range(int(sys.argv[3])):
    receipt = str(uuid.UUID(int=int(sys.argv[2]) * 1000 + n + 1))
    try:
        memory.remember_receipt("global_user", {"recall_id": receipt, "memory_item_ids": ["mem_fixture"]}, 600)
    except Exception as problem:
        lost.append(f"{type(problem).__name__}: {problem}")
print(json.dumps(lost), flush=True)
"""
# A process that is killed with a receipt written, but not yet confirmed.
KILLED = """
import sys
sys.path.insert(0, sys.argv[1])
from host import memory
state = memory._receipts()
with state.locked():
    state.db.execute("INSERT INTO recall_routes VALUES('half','global_user','[]',1)")
    print("inside", flush=True)
    sys.stdin.readline()
"""


class ReceiptStoreTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name).resolve()
        change = patch.dict(os.environ, {"HOME": str(self.home), "TRICKTIC_MEMORY_HOST_STATE": str(self.home / "state")})
        change.start()
        self.addCleanup(change.stop)

    def save(self, number=1):
        receipt = str(uuid.UUID(int=number))
        memory.remember_receipt("global_user", {"recall_id": receipt, "memory_item_ids": ["mem_fixture"]})
        return receipt

    def saved(self):
        with sqlite3.connect(self.home / "state/receipts/state.sqlite3") as db:
            return {row for row, in db.execute("SELECT receipt FROM recall_routes")}

    def start(self, script, *arguments):
        process = subprocess.Popen([sys.executable, "-B", "-c", script, str(ROOT), *map(str, arguments)],
                                   stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        self.addCleanup(process.stdout.close)
        self.addCleanup(process.stdin.close)
        self.addCleanup(process.wait)
        self.addCleanup(process.kill)
        return process

    def test_a_receipt_waits_for_a_store_that_is_busy_for_longer_than_a_second(self):
        first = self.save()
        holder = memory._receipts()
        self.addCleanup(holder.close)
        held = holder.locked()
        held.__enter__()
        holder.db.execute("BEGIN EXCLUSIVE")
        # Time passes only while the client waits for the lock. Before EX-296 it
        # gave up inside the database, one second of real time after it began.
        clock, open_again = [0.0], []

        def sleep(seconds):
            clock[0] += seconds
            if clock[0] >= 3 and not open_again:
                open_again.append(True)
                held.__exit__(None, None, None)
        waiting = types.SimpleNamespace(monotonic=lambda: clock[0], time=time.time, sleep=sleep)
        with patch.object(store, "time", waiting):
            second = self.save(2)
        self.assertTrue(open_again)
        self.assertEqual(self.saved(), {first, second})

    def test_a_store_that_stays_busy_ends_the_wait_and_confirms_nothing(self):
        first = self.save()
        holder = memory._receipts()
        self.addCleanup(holder.close)
        clock = [0.0]

        def sleep(seconds):
            clock[0] += seconds
        waiting = types.SimpleNamespace(monotonic=lambda: clock[0], time=time.time, sleep=sleep)
        with holder.locked(), patch.object(store, "time", waiting), self.assertRaises(store.Busy):
            self.save(2)
        self.assertLessEqual(clock[0], memory.RECEIPT_WAIT + 0.05)
        self.assertEqual(self.saved(), {first})

    def recalled(self, arguments, held, deadline=None, pack=False):
        """How long a recall waited for a store that others hold for `held` seconds, and what
        it ended with. Time passes only while it waits. Through `recall` itself, so that the
        test sees which wait each caller gets. `pack`: the same for a context pack."""
        first, clock, open_again = self.save(), [0.0], []
        holder = memory._receipts()
        self.addCleanup(holder.close)
        lock = holder.locked()
        lock.__enter__()

        def release():
            if not open_again:
                open_again.append(True)
                lock.__exit__(None, None, None)

        def sleep(seconds):
            clock[0] += seconds
            if clock[0] >= held:
                release()
        receipt = str(uuid.UUID(int=2))
        reply = {"result": {"content": [{"type": "text", "text": "one"}],
                            "structuredContent": {"recall": {"recall_id": receipt, "memory_item_ids": ["mem_fixture"]}}}}
        entry = {"memory_item_id": "mem_fixture", "provenance": [{"source_kind": "memory_recall_receipt_v1", "source_ref": receipt}]}
        packed = {"sections": {"experiential_gotchas": {"entries": [entry]}}}
        client = types.SimpleNamespace(scope="global_user", _rpc=lambda *_: reply, request=lambda *_: packed)
        waiting = types.SimpleNamespace(monotonic=lambda: clock[0], time=time.time, sleep=sleep)
        token = store.DEADLINE.set(deadline)
        try:
            with patch.object(store, "time", waiting), patch.object(memory, "legs", lambda *_, **__: [client]), \
                 patch.object(memory, "write_scope", lambda *_: client), \
                 patch("capture.profiles.begin_event", return_value=None), patch("capture.profiles.pending_output"):
                try:
                    (memory.context_pack if pack else memory.recall)(
                        {"text" if pack else "query": "one", **arguments}, session=("claude", "fixture"))
                    ended = "shown"
                except memory.ClientError as problem:
                    ended = problem.reason
        finally:
            store.DEADLINE.reset(token)
            release()
        self.assertEqual(self.saved(), {first, receipt} if ended == "shown" else {first})
        return clock[0], ended

    def test_an_asked_recall_outwaits_a_store_that_is_busy_for_seven_seconds(self):
        """In a slow moment of the disk eight receipts in a row can take longer than 5 seconds."""
        self.assertEqual(self.recalled({}, 7)[1], "shown")

    def test_a_context_pack_waits_as_long_as_an_asked_recall(self):
        self.assertEqual(self.recalled({}, 7, pack=True)[1], "shown")

    def test_an_asked_recall_gives_up_after_nine_seconds(self):
        """Longer, and the host could end the tool call itself."""
        waited, ended = self.recalled({}, 20)
        self.assertEqual(ended, "receipt_unsaved")
        self.assertLessEqual(waited, 9.05)

    def test_a_hook_waits_no_longer_than_before(self):
        """Its host stops it, and then the answer is lost too."""
        waited, ended = self.recalled({"automatic": True}, 7)
        self.assertEqual(ended, "receipt_unsaved")
        self.assertLessEqual(waited, 5.05)

    def test_no_receipt_waits_past_a_deadline(self):
        for arguments in ({}, {"automatic": True}):
            with self.subTest(arguments):
                waited, ended = self.recalled(arguments, 7, deadline=2.0)
                self.assertEqual(ended, "receipt_unsaved")
                self.assertLessEqual(waited, 2.05)

    def test_the_database_waits_no_longer_than_the_caller_may(self):
        self.save()
        waiting = types.SimpleNamespace(monotonic=lambda: 100.0, time=time.time, sleep=time.sleep)
        with patch.object(store, "time", waiting):
            for wait, deadline, patience in ((None, None, 5), (5, None, 5), (3, None, 3), (None, 102.5, 2.5),
                                             (None, 90.0, 1), (0, None, 1)):
                with self.subTest(wait=wait, deadline=deadline):
                    token = store.DEADLINE.set(deadline)
                    state = memory._receipts()
                    try:
                        for _ in range(2):  # The first use opens the database.
                            with state.locked(wait):
                                self.assertEqual(state.db.execute("PRAGMA busy_timeout").fetchone(), (patience * 1000,))
                    finally:
                        state.close()
                        store.DEADLINE.reset(token)

    def test_no_receipt_is_lost_when_many_processes_save_at_once(self):
        callers = [self.start(CALLER, n, EACH) for n in range(PROCESSES)]
        for caller in callers:
            self.assertEqual(caller.stdout.readline(), "ready\n")
        for caller in callers:
            caller.stdin.write("go\n")
            caller.stdin.flush()
        self.assertEqual([json.loads(caller.stdout.readline()) for caller in callers], [[]] * PROCESSES)
        self.assertEqual(len(self.saved()), PROCESSES * EACH)

    def test_a_killed_process_leaves_the_store_usable_and_its_receipt_unsaved(self):
        first = self.save()
        killed = self.start(KILLED)
        self.assertEqual(killed.stdout.readline(), "inside\n")
        killed.send_signal(signal.SIGKILL)
        killed.wait()
        second = self.save(2)
        self.assertEqual(self.saved(), {first, second})

    def test_a_damaged_store_refuses_the_receipt_and_frees_the_lock(self):
        self.save()
        path = self.home / "state/receipts/state.sqlite3"
        damaged = b"not a database " * 400
        path.write_bytes(damaged)
        for _ in range(2):  # The second one would find a lock that was left behind.
            with self.assertRaises(sqlite3.DatabaseError):
                self.save(2)
        self.assertEqual(path.read_bytes(), damaged)


if __name__ == "__main__":
    unittest.main()
