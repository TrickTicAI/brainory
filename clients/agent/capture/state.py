"""Bounded owner-private spool. Revoked content is scrubbed, never redrained."""
from __future__ import annotations
from contextlib import contextmanager
import fcntl
import json
import os
from pathlib import Path
import sqlite3
import stat
import time
import uuid
from .transport import ClientError
from .redaction import redact_structure_for_handoff, scan_structure_for_secret

MAX_ENTRIES=128
MAX_BYTES=4*1024*1024
MAX_RECORD=128*1024
MAX_AGE=7*86400
MAX_QUARANTINE=32

class State:
    def __init__(self, root=None):
        self.root=Path(root or os.environ.get("REMOTE_SESSION_MEMORY_STATE", str(Path.home()/".local/state/remote-session/memory-capture")))
        self.root.mkdir(mode=0o700, parents=True, exist_ok=True)
        st=self.root.lstat()
        if not stat.S_ISDIR(st.st_mode) or st.st_uid!=os.getuid() or st.st_mode&0o077:
            raise ClientError("unsafe_state")
        self.lock_fd=self._open("lock")
        fd=self._open("state.sqlite3")
        os.close(fd)
        self.db=sqlite3.connect(self.root/"state.sqlite3", timeout=1)
        self.db.execute("PRAGMA secure_delete=ON")
        self.db.executescript("""
        CREATE TABLE IF NOT EXISTS boundaries(source TEXT PRIMARY KEY, state TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS outbox(id TEXT PRIMARY KEY, source TEXT NOT NULL, payload TEXT,
          created REAL NOT NULL, due REAL NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
          quarantine INTEGER NOT NULL DEFAULT 0, redrains INTEGER NOT NULL DEFAULT 0);
        """)

    def _open(self,name):
        fd=os.open(self.root/name,os.O_CREAT|os.O_RDWR|os.O_NOFOLLOW|os.O_NONBLOCK,0o600)
        s=os.fstat(fd)
        if not stat.S_ISREG(s.st_mode) or s.st_uid!=os.getuid() or s.st_mode&0o077 or s.st_nlink!=1:
            os.close(fd)
            raise ClientError("unsafe_state")
        return fd

    @contextmanager
    def locked(self):
        fcntl.flock(self.lock_fd,fcntl.LOCK_EX)
        try:
            yield
            self.db.commit()
        except BaseException:
            self.db.rollback()
            raise
        finally:
            fcntl.flock(self.lock_fd,fcntl.LOCK_UN)

    def get(self,source):
        r=self.db.execute("SELECT state FROM boundaries WHERE source=?",(source,)).fetchone()
        return json.loads(r[0]) if r else {}

    def save(self,source,state):
        # Only IDs, byte boundaries, keyed file guards and policy epochs here.
        self.db.execute("DELETE FROM boundaries WHERE rowid NOT IN (SELECT rowid FROM boundaries ORDER BY rowid DESC LIMIT 1023)")
        self.db.execute("INSERT INTO boundaries VALUES(?,?) ON CONFLICT(source) DO UPDATE SET state=excluded.state",
                        (source,json.dumps(state)))

    def scrub(self,source):
        self.db.execute("DELETE FROM outbox WHERE source=?",(source,))

    def enqueue(self,source,payload):
        payload,_=redact_structure_for_handoff(payload)
        if scan_structure_for_secret(payload):
            raise ClientError("secret_prohibited")
        raw=json.dumps(payload,separators=(",",":"))
        if len(raw.encode())>MAX_RECORD:
            raise ClientError("payload_too_large")
        self.prune()
        count,size=self.db.execute("SELECT count(*),coalesce(sum(length(payload)),0) FROM outbox").fetchone()
        if count>=MAX_ENTRIES or size+len(raw.encode())>MAX_BYTES:
            raise ClientError("outbox_full")
        # Stable identity is opaque and shared by teardown and native hooks.
        key=str(uuid.uuid5(uuid.UUID(source), ":".join(str(payload[k]) for k in ("generation","start","end","phase"))))
        old=self.db.execute("SELECT payload FROM outbox WHERE id=?",(key,)).fetchone()
        if old and old[0]!=raw:
            raise ClientError("idempotency_conflict")
        self.db.execute("INSERT OR IGNORE INTO outbox(id,source,payload,created,due) VALUES(?,?,?,?,?)",
                        (key,source,raw,time.time(),time.time()))
        return key

    def prune(self):
        now=time.time()
        self.db.execute("DELETE FROM outbox WHERE created<?",(now-MAX_AGE,))
        self.db.execute("DELETE FROM outbox WHERE quarantine=1 AND id NOT IN (SELECT id FROM outbox WHERE quarantine=1 ORDER BY created DESC LIMIT ?)",(MAX_QUARANTINE,))

    def drain(self,client,redrain=False):
        self.prune()
        rows=self.db.execute("SELECT id,source,payload,attempts,redrains FROM outbox WHERE due<=? AND (quarantine=0 OR (? AND redrains<3)) ORDER BY created LIMIT 3",(time.time(),redrain)).fetchall()
        done=0
        for key,source,raw,attempts,redrains in rows:
            try:
                h=json.loads(raw)
                if scan_structure_for_secret(h):
                    raise ClientError("secret_prohibited")
                receipt=client.request("/working-set-handoff",h,key)
                if receipt.get("source_id")!=source or receipt.get("start")!=h["start"] or receipt.get("end")!=h["end"] or not receipt.get("id"):
                    raise ClientError("invalid_response",True)
                self.db.execute("DELETE FROM outbox WHERE id=?",(key,))
                done+=1
            except ClientError as e:
                if not e.retryable:
                    self.scrub(source)  # policy/erasure/invalid material cannot resurrect
                else:
                    attempts+=1
                    self.db.execute("UPDATE outbox SET attempts=?,quarantine=?,redrains=?,due=? WHERE id=?",
                                    (attempts,int(attempts>=8),redrains+int(redrain),time.time()+min(21600,30*2**min(attempts,10)),key))
        return done

    def close(self):
        self.db.close()
        os.close(self.lock_fd)
