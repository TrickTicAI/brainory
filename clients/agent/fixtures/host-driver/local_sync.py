#!/usr/bin/env python3
"""EX-15: local memory files through the host credential, in a temporary HOME.

Runs the installed entrypoints (the Claude PostToolUse hook and `tricktic-mem`)
against a disposable serving process. Claude's project folders and memory
files are synthetic, created with the umask Claude Code runs under on
memory-host (group-writable). Prints one JSON object; never the credential.

usage: local_sync.py PHASE WORK_DIR PROJECT
env:   TRICKTIC_TEST_URL, TRICKTIC_TEST_TOKEN, HOME (temporary)
"""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import uuid

CLIENT = Path(__file__).resolve().parents[2]
HOME = Path.home()
QUEUE = HOME / ".local/state/metrix/memory-capture/local-memory/queue"


def env():
    return {"HOME": str(HOME), "PATH": os.environ.get("PATH", ""), "PYTHONDONTWRITEBYTECODE": "1"}


def slug(path):
    return re.sub(r"[^A-Za-z0-9]", "-", str(path))


def memory(work, name):
    return HOME / ".claude/projects" / slug(work / name) / "memory"


def write(path, kind, text):
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o775)
    os.chmod(path.parent, 0o775)
    path.write_text(f"---\nname: {path.stem}\ndescription: {kind} note\nmetadata:\n  type: {kind}\n---\n{text}\n")
    os.chmod(path, 0o664)


def git(cwd, *args):
    subprocess.run(["git", *args], cwd=cwd, env=env(), check=True, capture_output=True)


def setup(work, project, url, token):
    path = HOME / ".config/tricktic-memory/host-client.json"
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        json.dump({"version": 1, "url": url, "token": token, "credential_id": str(uuid.uuid4()),
                   "expires_at": 4102444800}, f)
    for name, origin in [(project, project), ("never-provisioned", "never-provisioned"), ("plain", None)]:
        (work / name).mkdir(parents=True, exist_ok=True)
        if origin:
            git(work / name, "init", "-q")
            git(work / name, "remote", "add", "origin", f"https://example.invalid/owner/{origin}.git")
    write(memory(work, project) / "constraints.md", "project", "Host local fact kappa: keep the verified source identity.")
    write(memory(work, project) / "reference.md", "reference", "Host local reference lambda.")
    write(memory(work, project) / "personal.md", "user", "A personal preference that needs review.")
    (memory(work, project) / "MEMORY.md").write_text("- index only\n")
    write(memory(work, "plain") / "preferences.md", "feedback", "Host global fact mu: plain-English reports.")
    write(memory(work, "never-provisioned") / "other.md", "project", "Unprovisioned project fact.")
    write(memory(work, "removed-worktree") / "orphan.md", "project", "A removed worktree's fact.")


def hook(path, cwd):
    payload = {"hook_event_name": "PostToolUse", "tool_name": "Write", "cwd": str(cwd),
               "tool_input": {"file_path": str(path), "content": "x"}}
    out = subprocess.run([sys.executable, str(CLIENT / "memory_local_sync_hook.py")], input=json.dumps(payload).encode(),
                         capture_output=True, cwd=cwd, env=env(), timeout=60)
    return {"code": out.returncode, "out": out.stdout.decode(), "err": out.stderr.decode()[-400:]}


def cli(cwd, *args):
    out = subprocess.run([sys.executable, str(CLIENT / "tricktic-mem"), *args], capture_output=True,
                         cwd=cwd, env=env(), timeout=60, stdin=subprocess.DEVNULL)
    try:
        value = json.loads(out.stdout)
    except ValueError:
        value = out.stdout.decode()
    return {"code": out.returncode, "out": value, "err": out.stderr.decode()[-400:]}


def queue_digest():
    h = hashlib.sha256()
    for p in sorted(QUEUE.iterdir()):
        h.update(p.name.encode() + p.read_bytes())
    return h.hexdigest()


def main():
    phase, work, project = sys.argv[1], Path(sys.argv[2]), sys.argv[3]
    repo = work / project
    constraints = memory(work, project) / "constraints.md"
    result = {}
    if phase == "unauthorized":
        setup(work, project, os.environ["TRICKTIC_TEST_URL"], os.environ["TRICKTIC_TEST_TOKEN"])
        result["hook"] = hook(constraints, repo)
        result["sync"] = cli(repo, "sync-local-memories")
    elif phase == "sync":
        result["hook"] = hook(constraints, repo)
        result["mode"] = oct(constraints.stat().st_mode & 0o777)
        result["dry_run"] = cli(repo, "sync-local-memories", "--all-projects", "--dry-run")
        result["all"] = cli(repo, "sync-local-memories", "--all-projects")
        result["again"] = cli(work / "plain", "sync-local-memories")
    elif phase == "edit":
        write(constraints, "project", "Host local fact kappa, corrected: verify the source identity twice.")
        result["hook"] = hook(constraints, repo)
        (memory(work, project) / "reference.md").unlink()
        result["deleted"] = cli(repo, "sync-local-memories", "--dir", str(repo))
    elif phase == "queue":
        QUEUE.mkdir(parents=True, exist_ok=True, mode=0o700)
        queued = memory(work, project) / "queued.md"
        write(queued, "project", "Host local fact nu, named only by the Metrix queue.")
        named = [queued, memory(work, "plain") / "preferences.md", queued]
        for i, path in enumerate(named):
            key = hashlib.sha256(f"{path}{i}".encode()).hexdigest()
            (QUEUE / f"{key}.json").write_text(json.dumps({
                "version": 1, "attempts": 8, "created_at": "2026-10-06T00:00:00Z", "next_attempt_at": "2026-10-06T00:00:00Z",
                "last_failure": "initial_delivery_failed",
                "handoff": {"idempotency_key": f"local-memory-sync:v1:{key[:24]}", "local_memory_path": str(path)}}))
        (QUEUE / "junk.json").write_text("{not json")
        before = queue_digest()
        result["dry_run"] = cli(repo, "sync-local-memories", "--metrix-queue", "--dry-run")
        result["synced"] = cli(repo, "sync-local-memories", "--metrix-queue")
        result["queue_kept"] = before == queue_digest() and len(list(QUEUE.iterdir())) == 4
    elif phase == "paused":
        write(constraints, "project", "Edited while memory was paused: must not be imported.")
        result["hook"] = hook(constraints, repo)
    elif phase == "resumed":
        result["hook"] = hook(constraints, repo)
        fresh = memory(work, project) / "fresh.md"
        write(fresh, "project", "Host local fact xi, written after the resume.")
        result["fresh"] = hook(fresh, repo)
        result["status"] = cli(repo, "local-sync-status")
    print(json.dumps(result))


if __name__ == "__main__":
    main()
