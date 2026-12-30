"""Bounded private path-only retries, separate from transcript body outboxes."""
import hashlib
import hmac
import json
import os
from pathlib import Path
import time
import uuid
from capture.state import State as PrivateState
from capture.transport import ClientError

MAX_ENTRIES = 128
MAX_BYTES = 256 * 1024
MAX_AGE = 7 * 86400
MAX_ATTEMPTS = 8


def host_guard(client):
    # A copied home/receipt is not evidence for a different host or credential.
    host = Path("/etc/machine-id").read_bytes()
    return hmac.new(client.config["token"].encode(), host, hashlib.sha256).hexdigest()


class State(PrivateState):
    def __init__(self, root=None):
        directory = Path(root or os.environ.get("REMOTE_SESSION_LOCAL_MEMORY_STATE", str(Path.home()/".local/state/remote-session/local-memory")))
        for part in [directory, *directory.parents]:
            if part.is_symlink():
                raise ClientError("unsafe_state")
        super().__init__(directory)

    def _tables(self, db):
        super()._tables(db)
        db.executescript("""
        CREATE TABLE IF NOT EXISTS local_retries(id TEXT PRIMARY KEY, root_id TEXT, path TEXT,
            metadata TEXT NOT NULL, created REAL NOT NULL, due REAL NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
            UNIQUE(root_id,path));
        CREATE TABLE IF NOT EXISTS local_dispositions(id TEXT PRIMARY KEY, disposition TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS local_imported(directory TEXT PRIMARY KEY, directory_file_id TEXT NOT NULL,
            imported_at REAL NOT NULL, files INTEGER NOT NULL);
        """)

    def mark_imported(self, directory, files):
        """EX-79: this memory folder's notes are imported; it is no longer a
        live source. A replaced folder (new identity) is live again."""
        from .files import file_id
        self.db.execute("INSERT OR REPLACE INTO local_imported VALUES(?,?,?,?)",
                        (str(directory), file_id(os.stat(directory, follow_symlinks=False)), time.time(), files))

    def imported(self, directory):
        from .files import file_id
        row = self.db.execute("SELECT directory_file_id FROM local_imported WHERE directory=?", (str(directory),)).fetchone()
        try:
            return row is not None and row[0] == file_id(os.stat(directory, follow_symlinks=False))
        except OSError:
            return False

    def enqueue(self, client, root, path, file_guard, admission):
        client.assert_current()
        now = time.time()
        for expired, in self.db.execute("SELECT id FROM local_retries WHERE created<?", (now-MAX_AGE,)).fetchall():
            self.cancel(expired)
        metadata = {"version": 1, "binding_id": client.config["binding_id"],
                    "credential_id": client.config.get("credential_id"), "host_guard": host_guard(client),
                    "directory_file_id": root["directory_file_id"], "file_guard": file_guard,
                    "admission": {name: admission[name] for name in ("admission_id", "policy_epochs", "deletion_watermark")}}
        uuid.UUID(metadata["admission"]["admission_id"])
        epochs = metadata["admission"]["policy_epochs"]
        if not isinstance(epochs, list) or not 1 <= len(epochs) <= 32 or any(type(v) is not int or v < 0 for v in epochs):
            raise ClientError("invalid_response")
        if type(metadata["admission"]["deletion_watermark"]) is not int or metadata["admission"]["deletion_watermark"] < 0:
            raise ClientError("invalid_response")
        raw = json.dumps(metadata, separators=(",", ":"))
        count, size = self.db.execute("SELECT count(*),coalesce(sum(length(CAST(metadata AS BLOB))+length(CAST(path AS BLOB))),0) FROM local_retries").fetchone()
        previous = self.db.execute("SELECT length(CAST(metadata AS BLOB))+length(CAST(path AS BLOB)) FROM local_retries WHERE root_id=? AND path=?", (root["id"], path)).fetchone()
        if count >= MAX_ENTRIES and previous is None or size-(previous[0] if previous else 0)+len(raw.encode())+len(path.encode()) > MAX_BYTES:
            raise ClientError("outbox_full")
        key = str(uuid.uuid4())
        self.db.execute("INSERT INTO local_retries(id,root_id,path,metadata,created,due) VALUES(?,?,?,?,?,?) ON CONFLICT(root_id,path) DO UPDATE SET id=excluded.id,metadata=excluded.metadata,created=excluded.created,due=excluded.due,attempts=0",
                        (key, root["id"], path, raw, now, now))

    def cancel(self, key, disposition="review_required"):
        self.db.execute("DELETE FROM local_retries WHERE id=?", (key,))
        self.db.execute("INSERT OR REPLACE INTO local_dispositions VALUES(?,?)", (key, disposition))
        self.db.execute("DELETE FROM local_dispositions WHERE rowid NOT IN (SELECT rowid FROM local_dispositions ORDER BY rowid DESC LIMIT 128)")

    def drain(self, client, roots):
        from .client import prepare, apply
        now = time.time()
        rows = self.db.execute("SELECT id,root_id,path,metadata,attempts,created FROM local_retries WHERE due<=? ORDER BY created LIMIT 128", (now,)).fetchall()
        delivered = attempted = 0
        for key, root_id, path, raw, attempts, created in rows:
            if attempted >= 3:
                break
            try:
                client.assert_current()
                meta = json.loads(raw)
                # A host client serves one scope; other scopes' retries wait
                # for their own client instead of counting as a changed binding.
                if getattr(client, "multi_scope", False) and meta.get("binding_id") != client.config["binding_id"]:
                    continue
                attempted += 1
                root = next((r for r in roots if r["id"] == root_id), None)
                if (root is None or meta["version"] != 1 or now-created > MAX_AGE
                        or meta["binding_id"] != client.config["binding_id"]
                        or meta["credential_id"] != client.config.get("credential_id")
                        or meta["host_guard"] != host_guard(client)
                        or meta["directory_file_id"] != root["directory_file_id"]):
                    raise ClientError("source_changed")
                body, _ = prepare(client, root, path, expected=meta["file_guard"], admission=meta["admission"])
                apply(client, body)
                self.cancel(key, "delivered")
                delivered += 1
            except ClientError as error:
                if not error.retryable or attempts+1 >= MAX_ATTEMPTS:
                    self.cancel(key)
                else:
                    self.db.execute("UPDATE local_retries SET attempts=?,due=? WHERE id=?", (attempts+1, now+min(21600, 30*2**attempts), key))
            except (KeyError, ValueError, OSError, TypeError):
                self.cancel(key)
        return delivered

    def status(self):
        return {"queued": self.db.execute("SELECT count(*) FROM local_retries").fetchone()[0],
                "dispositions": dict(self.db.execute("SELECT disposition,count(*) FROM local_dispositions GROUP BY disposition")),
                "imported_folders": self.db.execute("SELECT count(*) FROM local_imported").fetchone()[0]}
