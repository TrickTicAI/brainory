"""Real filesystem client recovery against fake HTTP, not service activation proof.

The PostgreSQL restore drill separately exercises actual Capture/Fleet enforcement.
This fake models only the replies needed to exercise client retry and fencing.
"""
import copy
import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import socketserver
import subprocess
import tempfile
import threading
import time
import unittest
import uuid
from http.server import BaseHTTPRequestHandler

from capture.collector import process
from capture.state import State
from capture.transport import Client, ClientError


class RecoveryServer(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, status, body):
        raw = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def authenticated(self):
        data = self.server.data
        if (self.headers.get("Authorization") != "Bearer " + data["token"]
                or self.headers.get("X-Memory-Binding") != data["binding"]):
            self.reply(401, {"code": "policy_denied"})
            return False
        return True

    def do_GET(self):
        if self.authenticated():
            self.reply(200, {"fence": {"policy_epochs": [self.server.data["epoch"]]}})

    def do_POST(self):
        if not self.authenticated():
            return
        data = self.server.data
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        key = self.headers.get("Idempotency-Key")
        self.server.requests.append((self.path, key, body))
        if self.path.endswith("/capture/boundary"):
            continuous = (data["previous_epoch"] == data["epoch"]
                          and data["generation"] == body["generation"]
                          and not body["uncertain"] and body["end"] >= data["cursor"])
            start = data["cursor"] if continuous else body["end"]
            admission = str(uuid.uuid4()) if continuous and start < body["end"] else None
            if admission:
                data["admissions"][admission] = dict(epoch=data["epoch"], token=data["token"],
                    source_id=body["source_id"], generation=body["generation"], start=start, end=body["end"])
            data.update(cursor=body["end"], generation=body["generation"], previous_epoch=data["epoch"])
            result = dict(version=1, source_id=body["source_id"], generation=body["generation"],
                start=start, end=body["end"], admission_id=admission, policy_epochs=[data["epoch"]],
                deletion_watermark=0, expires_at=int(time.time()) + 60,
                reason="admitted" if continuous else "uncertain")
        elif self.path.endswith("/working-set-handoff"):
            admission = data["admissions"].get(body["admission_id"], {})
            if (admission.get("epoch") != data["epoch"] or admission.get("token") != data["token"]
                    or any(admission.get(k) != body[k] for k in ("source_id", "generation", "start", "end"))
                    or self.headers.get("X-Memory-Policy-Epochs") != json.dumps([data["epoch"]])):
                self.reply(403, {"code": "policy_denied"})
                return
            if self.server.fail_before_commit:
                self.reply(503, {"code": "unavailable"})
                return
            prior = data["receipts"].get(key)
            if prior and prior["body"] != body:
                self.reply(409, {"code": "revision_conflict"})
                return
            if prior is None:
                prior = {"body": body, "receipt": dict(id=str(uuid.uuid4()), source_id=body["source_id"],
                    start=body["start"], end=body["end"])}
                data["receipts"][key] = prior
            result = prior["receipt"]
        else:
            self.reply(404, {"code": "not_found"})
            return
        self.server.persist()
        if self.path.endswith("/working-set-handoff") and self.server.lose_reply:
            self.server.lose_reply = False
            self.connection.shutdown(socket.SHUT_RDWR)
            self.connection.close()
            return
        self.reply(200, result)


class CaptureRecoveryTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home = Path(self.tmp.name)
        self.repo = self.home / "repo"
        self.repo.mkdir()
        self.git("init", "-q")
        self.git("-c", "user.email=fixture@example.invalid", "-c", "user.name=Fixture",
                 "commit", "--allow-empty", "-qm", "fixture")
        self.transcripts = self.home / "transcripts"
        self.transcripts.mkdir()
        self.transcript = self.transcripts / "session.jsonl"
        self.transcript.touch()
        self.source = str(uuid.uuid4())
        self.binding = str(uuid.uuid4())
        self.snapshot = self.home / "fake-authority.json"
        self.server = None
        self.thread = None
        self.states = []
        self.addCleanup(self.close_resources)
        self.start_server(dict(token="synthetic-old", binding=self.binding, epoch=1,
            previous_epoch=None, generation=None, cursor=0, admissions={}, receipts={}))
        st = self.repo.stat()
        entry = dict(file_id=f"{st.st_dev}:{st.st_ino}", source_id=self.source,
            workspace_id=str(uuid.uuid4()), observation_id=str(uuid.uuid4()),
            commit_oid=self.git("rev-parse", "HEAD"), dirty=False, session_id="synthetic", agent="claude")
        self.config = dict(version=1, url=self.url, token="synthetic-old", binding_id=self.binding,
            workspaces={str(self.repo): entry}, transcript_roots=[str(self.transcripts)])
        self.client = Client(self.config)
        self.state = self.open_state(self.home / "state")
        self.payload = dict(session_id="synthetic", cwd=str(self.repo),
            transcript_path=str(self.transcript), hook_event_name="Stop")

    def git(self, *args):
        return subprocess.check_output(["git", "-C", str(self.repo), *args],
                                       stderr=subprocess.DEVNULL, text=True).strip()

    def close_resources(self):
        for state in self.states:
            state.close()
        self.stop_server()

    def stop_server(self):
        if self.server:
            self.server.shutdown()
            self.server.server_close()
            self.thread.join(timeout=2)
            self.server = None

    def start_server(self, data):
        self.server = socketserver.TCPServer(("127.0.0.1", 0), RecoveryServer)
        self.server.data = data
        self.server.requests = []
        self.server.fail_before_commit = False
        self.server.lose_reply = False

        def persist():
            raw = json.dumps(self.server.data, sort_keys=True).encode()
            fd = os.open(self.snapshot, os.O_CREAT | os.O_WRONLY | os.O_TRUNC, 0o600)
            with os.fdopen(fd, "wb") as out:
                out.write(raw)
                out.flush()
                os.fsync(out.fileno())

        self.server.persist = persist
        self.server.persist()
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        self.thread = threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True)
        self.thread.start()

    def open_state(self, path):
        state = State(path)
        self.states.append(state)
        return state

    def close_state(self):
        self.state.close()
        self.states.remove(self.state)

    def append(self, text):
        with self.transcript.open("a") as out:
            out.write(json.dumps({"type": "user", "message": {"content": text}}) + "\n")

    def hook(self):
        return process(self.payload, "claude", self.client, self.state)

    def pending(self):
        return dict(self.state.db.execute("SELECT id,payload FROM outbox ORDER BY id"))

    def drain_due(self, client):
        with self.state.locked():
            self.state.db.execute("UPDATE outbox SET due=0")
            return self.state.drain(client)

    def seed_outcomes(self):
        self.assertEqual(self.hook(), "uncertain")
        self.append("Acknowledged synthetic checkpoint")
        self.assertEqual(self.hook(), "captured")
        self.assertEqual(self.pending(), {})
        self.assertEqual(len(self.server.data["receipts"]), 1)
        self.server.lose_reply = True
        self.append("Committed synthetic checkpoint with lost response")
        self.assertEqual(self.hook(), "captured")
        unknown = self.pending()
        self.assertEqual(len(unknown), 1)
        self.assertEqual(len(self.server.data["receipts"]), 2)
        self.server.fail_before_commit = True
        self.append("Pending synthetic checkpoint without a commit")
        self.assertEqual(self.hook(), "captured")
        pending = self.pending()
        self.assertEqual(len(pending), 2)
        self.assertEqual(len(self.server.data["receipts"]), 2)
        for key, raw in pending.items():
            body = json.loads(raw)
            expected = uuid.uuid5(uuid.UUID(self.source), ":".join(str(body[k])
                for k in ("generation", "start", "end", "phase")))
            self.assertEqual(key, str(expected))
        return unknown, pending

    def test_committed_lost_reply_replays_exact_receipt_after_process_restart(self):
        unknown, pending = self.seed_outcomes()
        receipts = copy.deepcopy(self.server.data["receipts"])
        self.stop_server()
        self.close_state()
        self.start_server(json.loads(self.snapshot.read_bytes()))
        self.state = self.open_state(self.home / "state")
        self.client = Client({**self.config, "url": self.url})
        self.assertEqual(self.pending(), pending)
        self.server.fail_before_commit = True
        self.assertEqual(self.drain_due(self.client), 0)
        self.assertEqual(self.pending(), pending)
        self.server.fail_before_commit = False
        self.assertEqual(self.drain_due(self.client), 2)
        self.assertEqual(self.pending(), {})
        self.assertEqual(len(self.server.data["receipts"]), 3)
        for key, receipt in receipts.items():
            self.assertEqual(self.server.data["receipts"][key], receipt)
        self.assertEqual(len(unknown), 1)
        self.assertEqual(self.drain_due(self.client), 0)

    def test_restored_fence_preserves_receipts_scrubs_old_spans_and_skips_downtime(self):
        unknown, pending = self.seed_outcomes()
        receipts = copy.deepcopy(self.server.data["receipts"])
        self.stop_server()
        self.close_state()
        archived_db = self.home / "state" / "state.sqlite3"
        original_digest = hashlib.sha256(archived_db.read_bytes()).hexdigest()
        restored_root = self.home / "restored-state"
        restored_root.mkdir(mode=0o700)
        shutil.copyfile(archived_db, restored_root / "state.sqlite3")
        (restored_root / "state.sqlite3").chmod(0o600)
        data = json.loads(self.snapshot.read_bytes())
        data.update(token="synthetic-new", epoch=2, previous_epoch=None)
        self.start_server(data)
        self.state = self.open_state(restored_root)
        self.assertEqual(self.pending(), pending)
        old = Client({**self.config, "url": self.url})
        body = json.loads(next(iter(unknown.values())))
        with self.assertRaises(ClientError) as rejected:
            old.request("/working-set-handoff", body, next(iter(unknown)))
        self.assertFalse(rejected.exception.retryable)
        self.assertEqual(self.drain_due(old), 0)
        self.assertEqual(self.pending(), {})
        self.client = Client({**self.config, "url": self.url, "token": "synthetic-new"})
        # A fresh grant does not authorize stale admissions or let an old
        # unknown-outcome request manufacture another receipt.
        for key, raw in pending.items():
            with self.state.locked():
                self.assertEqual(self.state.enqueue(self.source, json.loads(raw)), key)
        self.assertEqual(self.drain_due(self.client), 0)
        self.assertEqual(self.pending(), {})
        self.assertEqual(self.server.data["receipts"], receipts)
        self.append("FORBIDDEN uncertain downtime bytes")
        self.assertEqual(self.hook(), "uncertain")
        boundary = self.transcript.stat().st_size
        self.append("Fresh eligible synthetic checkpoint after restore")
        self.assertEqual(self.hook(), "captured")
        self.assertEqual(self.pending(), {})
        self.assertEqual(len(self.server.data["receipts"]), 3)
        fresh = [v for k, v in self.server.data["receipts"].items() if k not in receipts]
        self.assertEqual(len(fresh), 1)
        self.assertEqual(fresh[0]["body"]["start"], boundary)
        self.assertNotIn("FORBIDDEN", json.dumps(self.server.data["receipts"]))
        self.assertNotIn(b"FORBIDDEN", (restored_root / "state.sqlite3").read_bytes())
        for key, receipt in receipts.items():
            self.assertEqual(self.server.data["receipts"][key], receipt)
        self.assertEqual(hashlib.sha256(archived_db.read_bytes()).hexdigest(), original_digest)


if __name__ == "__main__":
    unittest.main()
