#!/usr/bin/env python3
"""Drive the native client in host mode against a disposable serving process.

Runs only inside a temporary HOME with synthetic repositories and transcripts.
Every agent surface runs as its installed entrypoint: the MCP bridge, the
`tricktic-mem` command and the Claude Code, Codex and Muse hooks. AGY runs the
hook and MCP commands its installer step registered, the way AGY does: from its
config directory, with AGY's own (Snap app-data) HOME. Prints one JSON object
with results, never the credential.

usage: driver.py write|read WORK_DIR PROJECT
env:   TRICKTIC_TEST_URL, TRICKTIC_TEST_TOKEN, HOME (temporary)
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import uuid

CLIENT = Path(__file__).resolve().parents[2]
HOME = Path.home()


def env():
    return {"HOME": str(HOME), "PATH": os.environ.get("PATH", ""), "PYTHONDONTWRITEBYTECODE": "1"}


def config(url, token):
    path = HOME / ".config/tricktic-memory/host-client.json"
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        json.dump({"version": 1, "url": url, "token": token, "credential_id": str(uuid.uuid4()),
                   "expires_at": 4102444800}, f)


def mcp(cwd, *requests, session=None, agent="codex", extra=None):
    """The MCP bridge as each agent runs it. Codex names the calling thread in
    every call's `_meta`; Claude Code names its session in the server's env."""
    clients = {"codex": "codex-mcp-client", "claude": "claude-code"}
    if session:
        requests = ({"method": "initialize", "params": {"clientInfo": {"name": clients[agent]}}},) + tuple(
            dict(r, params=dict(r["params"], _meta={"threadId": session})) if agent == "codex" and r.get("method") == "tools/call" else r
            for r in requests)
        extra = {"TRICKTIC_MEMORY_CLIENT_AGENT": agent, **({"CLAUDE_CODE_SESSION_ID": session} if agent == "claude" else {}), **(extra or {})}
    lines = "".join(json.dumps(dict(r, jsonrpc="2.0", id=i + 1)) + "\n" for i, r in enumerate(requests))
    out = subprocess.run([sys.executable, str(CLIENT / "tricktic_memory_mcp.py")], input=lines.encode(),
                         capture_output=True, cwd=cwd, env={**env(), **(extra or {})}, timeout=60)
    replies = [json.loads(line) for line in out.stdout.decode().splitlines() if line.strip()]
    return replies[1:] if session else replies


def call(name, arguments):
    # The driver checks the machine result; agents get plain text by default.
    if name in {"recall", "context_pack"}:
        arguments = {"format": "json", **arguments}
    return {"method": "tools/call", "params": {"name": name, "arguments": arguments}}


def cli(cwd, *args, extra=None):
    out = subprocess.run([sys.executable, str(CLIENT / "tricktic-mem"), *args], capture_output=True,
                         cwd=cwd, env={**env(), **(extra or {})}, timeout=60, stdin=subprocess.DEVNULL)
    try:
        value = json.loads(out.stdout)
    except ValueError:
        value = out.stdout.decode()
    return {"code": out.returncode, "out": value, "err": out.stderr.decode()[-400:]}


def hook(script, payload, cwd):
    out = subprocess.run([sys.executable, str(CLIENT / script)], input=json.dumps(payload).encode(),
                         capture_output=True, cwd=cwd, env=env(), timeout=60)
    text = out.stdout.decode()
    context = json.loads(text)["hookSpecificOutput"]["additionalContext"] if text.strip() else ""
    return {"code": out.returncode, "context": context, "stderr": out.stderr.decode()}


def claude_transcript(name, *turns):
    path = HOME / ".claude/projects/synthetic" / f"{name}.jsonl"
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a") as f:
        for prompt, answer in turns:
            f.write(json.dumps({"type": "user", "message": {"content": prompt}}) + "\n")
            f.write(json.dumps({"type": "assistant", "message": {"content": [{"type": "text", "text": answer}]}}) + "\n")
    return str(path)


def codex_rollout(session, prompt):
    path = HOME / ".codex/sessions/2026/10/08" / f"rollout-2026-10-08T00-00-00-{session}.jsonl"
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a") as f:
        f.write(json.dumps({"type": "session_meta", "payload": {"id": session, "source": "cli"}}) + "\n")
        f.write(json.dumps({"type": "response_item", "payload": {"type": "message", "role": "user",
                            "content": [{"type": "input_text", "text": prompt}]}}) + "\n")
    return str(path)


AGY_HOME = HOME / "snap/antigravity-cli/common"


def agy_install():
    """The installer step in a synthetic AGY home (AGY has run: its state exists)."""
    old = os.umask(0o022)  # The installer refuses group-writable directories.
    try:
        (AGY_HOME / ".gemini/antigravity-cli").mkdir(parents=True, exist_ok=True)
    finally:
        os.umask(old)
    sys.path.insert(0, str(CLIENT))
    from installer import agy
    report = agy.configure(HOME, CLIENT, "add")
    config = AGY_HOME / ".gemini/config"
    return report, json.loads((config / "hooks.json").read_text()), json.loads((config / "mcp_config.json").read_text())


def agy_transcript(conversation, *turns):
    """AGY's transcript_full.jsonl: user requests wrapped in AGY metadata."""
    path = AGY_HOME / ".gemini/antigravity-cli/brain" / conversation / ".system_generated/logs/transcript_full.jsonl"
    path.parent.mkdir(parents=True, exist_ok=True)
    step = len(path.read_text().splitlines()) if path.exists() else 0
    with path.open("a") as f:
        for prompt, answer in turns:
            f.write(json.dumps({"step_index": step, "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE",
                                "content": f"<USER_REQUEST>\n{prompt}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-10-08T00:00:00Z.\n</ADDITIONAL_METADATA>"}) + "\n")
            if answer:
                f.write(json.dumps({"step_index": step + 1, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
                                    "tool_calls": [{"name": "run_command", "args": {"CommandLine": "cargo test -p synthetic"}}]}) + "\n")
                f.write(json.dumps({"step_index": step + 2, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "content": answer}) + "\n")
            step += 3
    return str(path), step


def agy_hook(hooks, event, conversation, path, workspace, steps):
    """Run the registered handler as AGY does: `sh -c`, config dir, AGY's HOME."""
    command = hooks["tricktic-memory"][event][0]["command"]
    payload = {"conversationId": conversation, "workspacePaths": [str(workspace)], "transcriptPath": path,
               "modelName": "gemini-synthetic", "invocationNum": 0, "initialNumSteps": steps}
    if event == "Stop":
        payload.update({"executionNum": 1, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True})
    out = subprocess.run(["sh", "-c", command], input=json.dumps(payload).encode(), capture_output=True,
                         cwd=AGY_HOME / ".gemini/config", env=dict(env(), HOME=str(AGY_HOME)), timeout=60)
    reply = json.loads(out.stdout) if out.stdout.strip() else None
    steps_out = (reply or {}).get("injectSteps") or []
    return {"code": out.returncode, "reply": reply,
            "context": steps_out[0].get("ephemeralMessage", "") if steps_out else "", "stderr": out.stderr.decode()[-400:]}


def agy_mcp(servers, cwd, *requests, conversation=None):
    """Start the registered MCP server as AGY does: launch dir, AGY HOME + config
    env, and the conversation named in each call's `_meta`."""
    server = servers["mcpServers"]["tricktic-memory"]
    if conversation:
        requests = tuple(dict(r, params=dict(r["params"], _meta={"antigravity.google/conversation_id": conversation}))
                         if r.get("method") == "tools/call" else r for r in requests)
    lines = "".join(json.dumps(dict(r, jsonrpc="2.0", id=i + 1)) + "\n" for i, r in enumerate(requests))
    out = subprocess.run([server["command"], *server["args"]], input=lines.encode(), capture_output=True, cwd=cwd,
                         env={**env(), "HOME": str(AGY_HOME), **server["env"]}, timeout=60)
    return [json.loads(line) for line in out.stdout.decode().splitlines() if line.strip()]


def write(work, project):
    repo, other, plain = work / project, work / "never-provisioned", work / "plain"
    out = {}
    out["mcp_list"] = mcp(repo, {"method": "initialize"}, {"method": "tools/list"})[1]
    out["mcp_remember_project"] = mcp(repo, call("remember", {"content": "Native project fact alpha: deploy/native uses the host route.", "title": "Native project fact alpha"}))[0]
    out["mcp_remember_global"] = mcp(repo, call("remember", {"content": "Native global fact beta: the owner prefers plain English.", "title": "Native global fact beta", "scope": {"type": "global_user"}}))[0]
    out["cli_remember_project"] = cli(repo, "remember", "CLI project fact gamma: hosts install a verified bundle.", "--title", "CLI project fact gamma", "--json")
    out["cli_remember_global"] = cli(repo, "remember", "CLI global fact delta: memory is shared across repositories.", "--title", "CLI global fact delta", "--global", "--json")
    out["cli_remember_unprovisioned"] = cli(other, "remember", "Should not land anywhere.")
    out["retired_pin"] = cli(repo, "pin", "x")
    out["candidates"] = cli(repo, "candidates")

    # Claude Code: a turn ends (Stop), more work, then the session ends.
    sid = str(uuid.uuid4())
    path = claude_transcript(sid, ("Please wire the native host capture.", "Wired the host capture route."))
    base = {"session_id": sid, "transcript_path": path, "cwd": str(repo)}
    out["claude_stop"] = hook("memory_capture_hook.py", dict(base, hook_event_name="Stop"), repo)
    claude_transcript(sid, ("Now add the idle sweep.", "Added the idle sweep."))
    out["claude_end"] = hook("memory_capture_hook.py", dict(base, hook_event_name="SessionEnd"), repo)
    # A Muse session started outside the ADE: end-of-turn capture.
    msid = str(uuid.uuid4())
    mpath = claude_transcript("muse-" + msid, ("Muse: summarise the release notes.", "Summarised them."))
    out["muse_stop"] = hook("muse_capture_hook.py", {"session_id": msid, "transcript_path": mpath, "cwd": str(repo), "hook_event_name": "Stop"}, repo)
    # Codex: no Stop hook installed; the next prompt checkpoints the previous span.
    csid = str(uuid.uuid4())
    codex_rollout(csid, "Codex: rename the capture outbox.")
    out["codex_prompt"] = hook("codex_session_hook.py", {"session_id": csid, "cwd": str(repo), "hook_event_name": "UserPromptSubmit", "prompt": "Codex: what changed in the capture outbox?"}, repo)
    # A session outside any repository belongs to global memory.
    gsid = str(uuid.uuid4())
    gpath = claude_transcript("global-" + gsid, ("Draft my weekly plan.", "Drafted it."))
    sys.path.insert(0, str(CLIENT))
    from host.capture import capture
    out["global_capture"] = capture({"session_id": gsid, "transcript_path": gpath, "cwd": str(plain), "hook_event_name": "SessionEnd"}, "claude")
    # AGY, started outside the ADE: the installer registers hooks and tools in
    # AGY's own configuration; a project turn and a global turn each stop.
    out["agy_install"], hooks, servers = agy_install()
    out["agy_mcp_remember_project"] = agy_mcp(servers, repo, call("remember", {"content": "AGY project fact epsilon: AGY sessions recall before each model call.", "title": "AGY project fact epsilon"}))[0]
    out["agy_mcp_remember_global"] = agy_mcp(servers, repo, call("remember", {"content": "AGY global fact zeta: AGY reads the owner's home from its hook command.", "title": "AGY global fact zeta", "scope": {"type": "global_user"}}))[0]
    asid = str(uuid.uuid4())
    apath, steps = agy_transcript(asid, ("AGY: wire the AGY memory adapter.", None))
    out["agy_pre"] = agy_hook(hooks, "PreInvocation", asid, apath, repo, steps)
    _, steps = agy_transcript(asid, ("AGY: and add its installer step.", "Added the installer step."))
    out["agy_stop"] = agy_hook(hooks, "Stop", asid, apath, repo, steps)
    gasid = str(uuid.uuid4())
    gapath, gsteps = agy_transcript(gasid, ("AGY: plan my week outside any repository.", "Planned it."))
    out["agy_global_stop"] = agy_hook(hooks, "Stop", gasid, gapath, plain, gsteps)
    out["doctor"] = cli(repo, "doctor")
    return out


def read(work, project):
    repo, other, plain = work / project, work / "never-provisioned", work / "plain"
    out = {}
    session = str(uuid.uuid4())
    out["recall_session"] = session
    # Feedback is Learn-only and requires a source admitted before recall.
    sys.path.insert(0, str(CLIENT))
    from host.client import legs
    for client in legs(repo):
        client.request("/host/handoff", {"agent": "codex", "session_id": session, "key": session,
                                        "phase": "checkpoint", "summary": "Synthetic recall session started."})
    recall = mcp(repo, call("recall", {"query": "fact"}), session=session)[0]
    out["mcp_recall"] = recall
    out["mcp_recall_unprovisioned"] = mcp(other, call("recall", {"query": "fact"}))[0]
    out["cli_recall"] = cli(repo, "recall", "fact", "--all-scopes", "--json", "--provider-session-id", session, "--agent", "codex")
    out["cli_recall_global"] = cli(plain, "recall", "fact", "--json")
    prompt = {"session_id": str(uuid.uuid4()), "cwd": str(repo), "hook_event_name": "UserPromptSubmit",
              "prompt": "What is the native fact?"}
    out["weak_prompt"] = hook("memory_session_hook.py",
                              dict(prompt, session_id=str(uuid.uuid4()), prompt="native giraffe volcano flute weather"), repo)
    out["claude_prompt"] = hook("memory_session_hook.py", prompt, repo)
    out["muse_prompt"] = hook("muse_session_hook.py", prompt, repo)
    out["codex_prompt"] = hook("codex_session_hook.py", dict(prompt, session_id=str(uuid.uuid4())), repo)
    # AGY: the hook reads the prompt from AGY's transcript; the next model call
    # of the same turn gets the same memory again (AGY's message is ephemeral).
    _, hooks, servers = agy_install()
    asid = str(uuid.uuid4())
    apath, steps = agy_transcript(asid, (prompt["prompt"], None))
    out["agy_prompt"] = agy_hook(hooks, "PreInvocation", asid, apath, repo, steps)
    out["agy_prompt_again"] = agy_hook(hooks, "PreInvocation", asid, apath, repo, steps)
    out["agy_mcp_recall"] = agy_mcp(servers, repo, call("recall", {"query": "AGY fact epsilon zeta"}))[0]
    sid = str(uuid.uuid4())
    path = claude_transcript(sid, ("Investigate the flaky capture test.", "Found the race."))
    hook("memory_capture_hook.py", {"session_id": sid, "transcript_path": path, "cwd": str(repo), "hook_event_name": "Stop"}, repo)
    out["rebrief"] = hook("memory_session_hook.py", {"session_id": sid, "transcript_path": path, "cwd": str(repo),
                                                     "hook_event_name": "SessionStart", "source": "compact"}, repo)
    legs = recall["result"]["structuredContent"]["results"]
    found = {leg["scope"]: leg["result"]["structuredContent"]["recall"] for leg in legs}
    glob = found.get("global_user", {})
    beta = next((i["id"] for i in glob.get("items", []) if "beta" in (i.get("title") or "")), None)
    alpha = next((i["id"] for leg in found.values() for i in leg.get("items", []) if "alpha" in (i.get("title") or "")), None)
    out["ids"] = {"alpha": alpha, "beta": beta}
    out["mark_useful_global"] = mcp(repo, call("memory.mark_useful", {"memory_item_id": beta, "recall_id": glob.get("recall_id"), "verdict": "useful"}))[0]
    out["correct_global"] = mcp(repo, call("correct", {"memory_item_id": beta, "content": "Native global fact beta: the owner prefers plain, short English.", "reason": "More precise."}))[0]
    out["forget_project"] = cli(repo, "forget", alpha, "--json")
    out["context_pack"] = mcp(repo, call("context_pack", {"text": "native host capture"}))[0]
    out["cli_context_pack"] = cli(repo, "context-pack", "--text", "native host capture", "--json")
    # A board unit the reference index does not know fails cleanly.
    out["cli_context_pack_unknown_unit"] = cli(repo, "context-pack", "--board-unit", "EX-10")
    # EX-53: deliberate lookups as each agent makes them, after the sessions
    # are registered for capture. Unknown callers stay unlinked.
    sessions = {"codex": session, "claude": str(uuid.uuid4()), "agy": str(uuid.uuid4())}
    out["deliberate_sessions"] = sessions
    from host.client import legs as scope_legs
    for agent in ("claude", "agy"):
        for client in scope_legs(repo):
            client.request("/host/handoff", {"agent": agent, "session_id": sessions[agent], "key": sessions[agent],
                                            "phase": "checkpoint", "summary": "Synthetic deliberate session started."})
    pack = call("context_pack", {"text": "native host capture"})
    out["deliberate"] = {
        "codex_mcp_pack": mcp(repo, pack, session=session)[0],
        "codex_cli_recall": cli(repo, "recall", "fact", "--json", extra={"CODEX_THREAD_ID": session}),
        "codex_cli_pack": cli(repo, "context-pack", "--text", "native host capture", "--json", extra={"CODEX_THREAD_ID": session}),
        "claude_mcp_recall": mcp(repo, call("recall", {"query": "fact"}), session=sessions["claude"], agent="claude")[0],
        "claude_cli_recall": cli(repo, "recall", "fact", "--json", extra={"CLAUDE_CODE_SESSION_ID": sessions["claude"]}),
        "agy_mcp_recall": agy_mcp(servers, repo, call("recall", {"query": "fact"}), conversation=sessions["agy"])[0],
        "agy_mcp_pack": agy_mcp(servers, repo, pack, conversation=sessions["agy"])[0],
        "agy_cli_recall": cli(repo, "recall", "fact", "--json", extra={"ANTIGRAVITY_CONVERSATION_ID": sessions["agy"]}),
    }
    out["unlinked"] = {
        "mcp_recall": mcp(repo, call("recall", {"query": "fact"}))[0],
        "codex_mcp_without_meta": mcp(repo, call("recall", {"query": "fact"}), extra={"TRICKTIC_MEMORY_CLIENT_AGENT": "codex", "CODEX_THREAD_ID": session})[0],
        "agy_mcp_recall": agy_mcp(servers, repo, call("recall", {"query": "fact"}))[0],
        "cli_ambiguous": cli(repo, "recall", "fact", "--json", extra={"CODEX_THREAD_ID": session, "CLAUDE_CODE_SESSION_ID": sessions["claude"]}),
    }
    return out


def main():
    phase, work, project = sys.argv[1], Path(sys.argv[2]), sys.argv[3]
    config(os.environ["TRICKTIC_TEST_URL"], os.environ["TRICKTIC_TEST_TOKEN"])
    result = write(work, project) if phase == "write" else read(work, project)
    print(json.dumps(result))


if __name__ == "__main__":
    main()
