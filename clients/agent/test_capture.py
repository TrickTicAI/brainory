"""Temporary homes, synthetic worktrees and fake HTTP only; never live hooks."""
import contextlib
import io
import json
import os
from pathlib import Path
import socketserver
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch
import uuid
from http.server import BaseHTTPRequestHandler

from capture.collector import process, workspace
from capture.state import State, MAX_ENTRIES
from capture.transport import Client, ClientError, private_file

class Server(BaseHTTPRequestHandler):
    def log_message(self,*args): pass
    def do_GET(self):
        if '/recall-policy/' in self.path:
            self.send_error(404); return  # This fixture models an older service.
        self.server.requests.append((self.path,None,dict(self.headers)))
        raw=json.dumps({"state":"verified","recall_allowed":True,"fence":{"policy_epochs":[self.server.epoch]}}).encode()
        self.send_response(200);self.send_header("Content-Length",str(len(raw)));self.end_headers();self.wfile.write(raw)
    def do_POST(self):
        s=self.server
        body=json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        s.requests.append((self.path,body,dict(self.headers)))
        if self.path.endswith("/capture/boundary"):
            if s.offline:
                self.send_error(503);return
            old=s.cursor
            eligible=s.mode=="learn" and s.epoch==s.previous_epoch and not body["uncertain"]
            start=old if eligible else body["end"]
            s.cursor=body["end"];s.previous_epoch=s.epoch
            result={"version":1,"source_id":body["source_id"],"generation":body["generation"],"start":start,"end":body["end"],
                    "admission_id":str(uuid.uuid4()) if eligible and start<body["end"] else None,
                    "policy_epochs":[s.epoch],"deletion_watermark":s.watermark,"expires_at":int(time.time())+60,
                    "reason":"excluded" if s.mode!="learn" else "admitted" if eligible else "uncertain"}
        elif self.path.endswith("/working-set-handoff"):
            if s.fail_delivery:
                self.send_error(503);return
            if s.mode!="learn" or s.erased:
                self.send_error(403);return
            key=self.headers["Idempotency-Key"]
            s.delivered.setdefault(key,body)
            result={"id":key,"source_id":body["source_id"],"start":body["start"],"end":body["end"]}
        elif self.path.endswith("/mcp") and body.get("method")=="tools/list":
            result={"jsonrpc":"2.0","id":body["id"],"result":{"tools":[{"name":"recall"},{"name":"remember"},{"name":"memory.execute_promotion"}]}}
        elif self.path.endswith("/mcp"):
            result={"jsonrpc":"2.0","id":body["id"],"result":{"content":[{"type":"text","text":"Synthetic owner recall"}]}}
        else:
            result={"id":str(uuid.uuid4())}
        raw=json.dumps(result).encode()
        self.send_response(200);self.send_header("Content-Length",str(len(raw)));self.end_headers();self.wfile.write(raw)

class Fixture(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory();self.addCleanup(self.temp.cleanup)
        self.home=Path(self.temp.name)
        self.env=patch.dict(os.environ,{"HOME":str(self.home),"REMOTE_SESSION_MEMORY_STATE":str(self.home/"state")},clear=False)
        self.env.start();self.addCleanup(self.env.stop)
        self.repo=self.home/"repo";self.repo.mkdir()
        self.git("init","-q");self.git("-c","user.email=fixture@example.invalid","-c","user.name=Fixture","commit","--allow-empty","-qm","fixture")
        self.transcripts=self.home/"transcripts";self.transcripts.mkdir()
        self.path=self.transcripts/"session.jsonl";self.path.touch()
        self.server=socketserver.TCPServer(("127.0.0.1",0),Server)
        for k,v in dict(requests=[],cursor=0,mode="learn",epoch=1,previous_epoch=None,watermark=0,offline=False,fail_delivery=False,erased=False,delivered={}).items():setattr(self.server,k,v)
        thread=threading.Thread(target=self.server.serve_forever,daemon=True);thread.start()
        self.addCleanup(self.server.server_close);self.addCleanup(self.server.shutdown)
        st=self.repo.stat()
        self.source=str(uuid.uuid4())
        self.entry={"file_id":f"{st.st_dev}:{st.st_ino}","source_id":self.source,"workspace_id":str(uuid.uuid4()),"observation_id":str(uuid.uuid4()),"commit_oid":self.git("rev-parse","HEAD"),"dirty":False,"session_id":"session","agent":"claude"}
        self.config={"version":1,"url":f"http://127.0.0.1:{self.server.server_address[1]}","token":"synthetic-fixture","binding_id":str(uuid.uuid4()),"workspaces":{str(self.repo):self.entry},"transcript_roots":[str(self.transcripts)]}
        self.client=Client(self.config)
        self.state=State();self.addCleanup(self.state.close)
        self.payload={"session_id":"session","cwd":str(self.repo),"transcript_path":str(self.path),"hook_event_name":"Stop"}
    def git(self,*args):
        return subprocess.check_output(["git","-C",str(self.repo),*args],stderr=subprocess.DEVNULL,text=True).strip()
    def append(self,text):
        with self.path.open("a") as f:f.write(json.dumps({"type":"user","message":{"content":text}})+"\n")
    def run_hook(self):return process(self.payload,"claude",self.client,self.state)
    def contents(self):return json.dumps(list(self.server.delivered.values()))
    def due(self):self.state.db.execute("UPDATE outbox SET due=0");self.state.db.commit()

class CaptureTests(Fixture):
    def test_40mb_append_then_restart_resumes_without_rescan(self):
        self.assertEqual(self.run_hook(),"uncertain")
        with self.path.open("ab") as f:
            record=json.dumps({"type":"unknown","padding":"x"*65500}).encode()+b"\n"
            while f.tell()<40*1024*1024:f.write(record)
        self.append("Allowed first large transcript fact")
        self.assertEqual(self.run_hook(),"captured")
        offset=self.path.stat().st_size
        restarted=State();self.addCleanup(restarted.close)
        self.append("Allowed appended fact")
        self.assertEqual(process(self.payload,"claude",self.client,restarted),"captured")
        last=list(self.server.delivered.values())[-1]
        self.assertEqual(last["start"],offset)
        self.assertIn("Allowed appended fact",last["summary"])
        # The earlier span's statement comes once, from the private cursor's
        # unsent conversation (EX-202), not from reading the 40 MiB again.
        self.assertEqual(last["summary"].count("first large"),1)

    def test_checkpoints_carry_the_unsent_conversation_and_overflow_goes_to_a_writer(self):
        # EX-202: a teardown without new bytes finalizes the latest handoff,
        # so an admitted checkpoint carries everything not yet sent.
        from capture.excerpts import CONVERSATION_BYTES
        self.assertEqual(self.run_hook(),"uncertain")
        self.append("Allowed rule one: the lilac shelf holds the ledgers.");self.run_hook()
        self.append("Allowed rule two: the red shelf holds the receipts.");self.run_hook()
        last=list(self.server.delivered.values())[-1]
        self.assertEqual(last["phase"],"checkpoint")
        self.assertLess(last["summary"].index("rule one"),last["summary"].index("rule two"))
        for i in range(12):
            self.append(f"Allowed bulk {i} "+"word "*700)
        self.run_hook()
        sent=list(self.server.delivered.values())
        compact=[h for h in sent if h["phase"]=="compact"]
        self.assertEqual(len(compact),1)
        self.assertIn("rule one",compact[0]["summary"])
        self.assertLessEqual(len(compact[0]["summary"].encode()),CONVERSATION_BYTES)
        self.assertEqual(compact[0]["start"],sent[-1]["start"])
        self.assertNotIn("rule one",sent[-1]["summary"])

    def test_pause_off_offline_resume_never_backfills(self):
        self.run_hook();self.append("Allowed before pause");self.run_hook()
        for mode in ("read_only","off"):
            self.server.mode=mode;self.server.epoch+=1
            self.append("FORBIDDEN disabled interval");self.run_hook()
        self.server.offline=True
        self.append("FORBIDDEN offline interval");self.assertEqual(self.run_hook(),"offline")
        self.server.offline=False;self.server.mode="learn";self.server.epoch+=1
        self.append("FORBIDDEN uncertain resume");self.run_hook()
        self.append("Allowed after resume");self.run_hook()
        self.assertIn("Allowed before",self.contents());self.assertIn("Allowed after",self.contents())
        self.assertNotIn("FORBIDDEN",self.contents())
        # Neither durable boundaries nor local spool contain excluded content.
        self.assertNotIn(b"FORBIDDEN",(self.state.root/"state.sqlite3").read_bytes())

    def test_outage_restart_eventual_delivery_with_same_key(self):
        self.run_hook();self.server.fail_delivery=True;self.append("Previously admitted eligible fact");self.run_hook()
        key=self.state.db.execute("SELECT id FROM outbox").fetchone()[0]
        self.server.fail_delivery=False;self.due()
        restarted=State();self.addCleanup(restarted.close)
        with restarted.locked():self.assertEqual(restarted.drain(self.client),1)
        self.assertIn(key,self.server.delivered)
        with restarted.locked():self.assertEqual(restarted.drain(self.client),0)
        self.assertEqual(len(self.server.delivered),1)

    def test_erased_queued_capture_is_scrubbed_not_replayed(self):
        self.run_hook();self.server.fail_delivery=True;self.append("Erase queued evidence");self.run_hook()
        self.server.fail_delivery=False;self.server.erased=True;self.due()
        with self.state.locked():self.state.drain(self.client,True)
        self.assertFalse(self.server.delivered)
        self.assertEqual(self.state.db.execute("SELECT count(*) FROM outbox").fetchone()[0],0)

    def test_quarantine_and_bounded_redrain(self):
        self.run_hook();self.server.fail_delivery=True;self.append("Retryable evidence");self.run_hook()
        for _ in range(8):
            self.due()
            with self.state.locked():self.state.drain(self.client)
        self.assertEqual(self.state.db.execute("SELECT quarantine FROM outbox").fetchone()[0],1)
        self.server.fail_delivery=False;self.due()
        with self.state.locked():self.assertEqual(self.state.drain(self.client,True),1)

    def test_truncation_rewrite_and_rename_exclude_old_content(self):
        self.run_hook();self.append("Allowed original");self.run_hook()
        self.path.write_text(json.dumps({"type":"user","message":{"content":"FORBIDDEN rewritten"}})+"\n")
        self.run_hook();self.append("Allowed new append");self.run_hook()
        moved=self.path.with_name("renamed.jsonl");self.path.rename(moved)
        self.path=moved;self.payload["transcript_path"]=str(moved)
        self.run_hook()
        self.assertNotIn("FORBIDDEN",self.contents())
        self.assertEqual(len(self.server.delivered),2)

    def test_secret_redaction_malformed_and_oversized_record(self):
        self.run_hook()
        with self.path.open("ab") as f:f.write(b"not-json\n"+b"x"*(8*1024*1024+100)+b"\n")
        self.append("Useful result with password=fixture-should-disappear")
        self.run_hook()
        self.assertIn("REDACTED",self.contents())
        self.assertNotIn("fixture-should-disappear",self.contents())
        self.assertNotIn(b"fixture-should-disappear",(self.state.root/"state.sqlite3").read_bytes())

    def test_open_session_checkpoints_never_fabricate_a_final_outcome(self):
        self.run_hook(); self.append("Allowed observed checkpoint"); self.run_hook()
        self.run_hook()
        self.assertTrue(self.server.delivered)
        self.assertTrue(all(h["phase"] == "checkpoint" for h in self.server.delivered.values()))
        self.assertFalse(any(r[0].endswith("finalize") for r in self.server.requests))

    def test_duplicate_hook_and_teardown_share_source(self):
        self.run_hook();self.append("Allowed checkpoint");self.run_hook();self.run_hook()
        self.payload["hook_event_name"]="ProcessExit";self.run_hook();self.run_hook()
        self.assertEqual(len(self.server.delivered),1)
        calls=[r for r in self.server.requests if r[0].endswith("finalize")]
        self.assertEqual(len(calls),2)
        self.assertEqual(calls[0][2]["Idempotency-Key"],calls[1][2]["Idempotency-Key"])

    def test_scope_uses_actual_worktree_not_canonical_repo_name(self):
        other=self.home/"other";self.git("worktree","add","-q","--detach",str(other))
        with self.assertRaises(ClientError):workspace(self.config,str(other))
        self.entry["commit_oid"]="0"*40
        with self.assertRaises(ClientError):workspace(self.config,str(self.repo))

    def test_symlink_and_unsafe_config_denied(self):
        p=self.home/"config";p.write_text("{}");p.chmod(0o644)
        with self.assertRaises(ClientError):private_file(p)
        p.chmod(0o600);link=self.home/"link";link.symlink_to(p)
        with self.assertRaises(OSError):private_file(link)
        link2=self.transcripts/"linked.jsonl";link2.symlink_to(self.path)
        self.payload["transcript_path"]=str(link2)
        with self.assertRaises(ClientError):self.run_hook()

    def test_outbox_is_bounded_and_private(self):
        self.assertEqual(stat.S_IMODE(self.state.root.stat().st_mode),0o700)
        self.assertEqual(stat.S_IMODE((self.state.root/"state.sqlite3").stat().st_mode),0o600)
        with self.state.locked():
            for i in range(MAX_ENTRIES):
                self.state.enqueue(self.source,{"generation":str(uuid.uuid4()),"start":i,"end":i+1,"phase":"checkpoint","summary":"synthetic"})
            with self.assertRaises(ClientError):self.state.enqueue(self.source,{"generation":str(uuid.uuid4()),"start":1,"end":2,"phase":"final"})

    def test_internal_modes_all_entrypoints_no_output_network_or_state(self):
        root=Path(__file__).parent
        # Functional subprocess checks include interpreter startup and fixture I/O;
        # use the same bounded deadline as other CLI tests, not the HTTP timeout.
        # The positive control must be task-bearing; empty prompts now skip
        # injection even when an old/fake server returns a generic memory.
        self.payload.update(hook_event_name='UserPromptSubmit',prompt='Repair backup restore verification')
        names=("memory_capture_hook.py","memory_session_hook.py","codex_session_hook.py","muse_session_hook.py","tricktic_memory_mcp.py","tricktic-mem")
        config_path=self.home/"hook-config.json"
        config_path.write_text(json.dumps(self.config));config_path.chmod(0o600)
        owner_env={**os.environ,"REMOTE_SESSION_MEMORY_CONFIG":str(config_path)}
        owner=subprocess.run([sys.executable,str(root/"memory_session_hook.py")],input=json.dumps(self.payload).encode(),capture_output=True,env=owner_env,timeout=60)
        self.assertIn(b"Synthetic owner recall",owner.stdout)
        self.server.requests.clear()
        for marker in ("METRIX_INTERNAL_EXECUTION","REMOTE_SESSION_INTERNAL_EXECUTION"):
            for mode in ("distill","reflect","entities","usefulness","quality","promotion_audit","probe","setup","replay"):
                for name in names:
                    env={**owner_env,marker:"1","METRIX_INTERNAL_MODE":mode,"REMOTE_SESSION_MEMORY_STATE":str(self.home/"never-created")}
                    r=subprocess.run([sys.executable,str(root/name)],input=json.dumps(self.payload).encode(),capture_output=True,env=env,timeout=60)
                    self.assertEqual((r.returncode,r.stdout,r.stderr),(0,b"",b""),(name,mode))
        self.assertFalse((self.home/"never-created").exists())
        self.assertFalse(self.server.requests)


class ParserAndTransportTests(Fixture):
    def test_codex_and_muse_current_and_previous_transcript_shapes(self):
        for agent,record in (
            ("codex",{"type":"event_msg","payload":{"type":"user_message","message":"Legacy Codex fact"}}),
            ("codex",{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Current Codex fact"}]}}),
            ("muse",{"type":"user","message":{"content":"Muse fact"}}),
        ):
            self.entry["agent"]=agent
            process(self.payload,agent,self.client,self.state)
            with self.path.open("a") as f:f.write(json.dumps(record)+"\n")
            self.assertEqual(process(self.payload,agent,self.client,self.state),"captured")
        self.assertIn("Legacy Codex fact",self.contents());self.assertIn("Current Codex fact",self.contents());self.assertIn("Muse fact",self.contents())

    def test_parser_rejects_rewind_after_admission_guard_changed(self):
        from capture.claude import _parse_transcript
        from capture.common import _empty_capture_progress
        self.append("FORBIDDEN before boundary")
        progress=_empty_capture_progress();st=self.path.stat()
        progress.update(byte_offset=st.st_size,file_id=f"{st.st_dev}:{st.st_ino}",cursor_guard="wrong")
        self.append("Allowed after boundary")
        self.assertIsNone(_parse_transcript(str(self.path),progress,end_offset=self.path.stat().st_size))

    def test_read_only_mcp_never_dispatches_mutations(self):
        with self.assertRaises(ClientError):self.client.rpc("remember",{"content":"synthetic"},read_only=True)
        with self.assertRaises(ClientError):self.client.rpc("remember",{"content":"synthetic"})
        self.assertFalse(self.server.requests)



class EntrypointTests(Fixture):
    def test_cli_mcp_and_hook_use_only_scoped_config(self):
        root=Path(__file__).parent
        config=self.home/"config.json";config.write_text(json.dumps(self.config));config.chmod(0o600)
        env={**os.environ,"REMOTE_SESSION_MEMORY_CONFIG":str(config)}
        for text in ("", "Synthetic entrypoint fact"):
            if text:self.append(text)
            r=subprocess.run([sys.executable,str(root/"memory_capture_hook.py")],input=json.dumps(self.payload).encode(),capture_output=True,env=env,timeout=60)
            self.assertEqual((r.returncode,r.stdout,r.stderr),(0,b"",b""))
        self.assertIn("Synthetic entrypoint fact",self.contents())
        request={"jsonrpc":"2.0","id":7,"method":"tools/list"}
        r=subprocess.run([sys.executable,str(root/"tricktic_memory_mcp.py"),"--read-only"],input=(json.dumps(request)+"\n").encode(),capture_output=True,env=env,timeout=60)
        result=json.loads(r.stdout);self.assertEqual([t["name"] for t in result["result"]["tools"]],["recall"])
        self.assertEqual(result["result"]["tools"][0]["inputSchema"]["properties"]["format"]["enum"],["text","json"])
        r=subprocess.run([sys.executable,str(root/"tricktic-mem"),"outbox-status"],capture_output=True,env=env,timeout=60)
        self.assertEqual(r.returncode,0);self.assertEqual(json.loads(r.stdout),{})

    def test_off_and_unknown_admission_do_not_read_transcript_guards(self):
        self.run_hook();self.append("Synthetic before disabled state")
        self.server.mode="off";self.server.epoch+=1
        with patch("capture.collector.guard",side_effect=AssertionError("forbidden source read")):
            self.assertEqual(self.run_hook(),"excluded")
        self.server.offline=True
        with patch("capture.collector.guard",side_effect=AssertionError("unknown source read")):
            self.assertEqual(self.run_hook(),"offline")


class OwnerInputBoundary(Fixture):
    def test_ade_checkpoint_and_final_exclude_the_question_without_replaying_the_prefix(self):
        from test_capture_excerpts import ASK, HEADER, ROOT
        self.assertEqual(self.run_hook(), "uncertain")
        self.append(HEADER)
        self.append("Check the index.")
        self.append(ASK + "Proceed? " + ROOT)
        self.assertEqual(self.run_hook(), "captured")
        offset = self.path.stat().st_size
        self.append("Use the second index.")
        self.payload["hook_event_name"] = "SessionEnd"
        self.assertEqual(self.run_hook(), "captured")
        checkpoint, final = self.server.delivered.values()
        self.assertEqual(checkpoint["summary"], "Earlier user: Check the index.")
        self.assertEqual(final["start"], offset)
        self.assertEqual(final["summary"], checkpoint["summary"] + "\nEarlier user: Use the second index.")


if __name__=="__main__":unittest.main()
