"""Disposable real-client fixture driver; never accepts a live home or URL."""
import json
import os
from pathlib import Path
import pwd
import shutil
import subprocess
import sys
import urllib.parse
import uuid

PHASE = "start"
COMPONENTS = {}


def executable_environment(root):
    """This fixture tests installed memory clients, not host vendor CLIs.

    A runner's Codex app-server has its own short installer deadlines and can
    fail under the concurrent Rust suite. Keep that native-client qualification
    in integrated_client_journey; this fixture explicitly observes it absent.
    Memory CLI/MCP subprocesses and workspace discovery still run real tools.
    """
    binaries = root / "bin"
    binaries.mkdir(mode=0o700, exist_ok=True)
    required = {"python3": sys.executable, "git": shutil.which("git")}
    assert all(required.values())
    for name, executable in required.items():
        link = binaries / name
        if not link.exists():
            link.symlink_to(Path(executable).resolve())
    os.environ["PATH"] = str(binaries)
    assert shutil.which("codex") is None


def save(path, value):
    path.write_text(json.dumps(value))
    path.chmod(0o600)


def setup(root):
    home = root / "home"
    home.mkdir(mode=0o700)
    repos = []
    transcripts = home / "transcripts"
    transcripts.mkdir(mode=0o700)
    for label in ("a", "b"):
        repo = home / ("repo-" + label)
        repo.mkdir(mode=0o700)
        subprocess.run(["git", "init", "-q", str(repo)], check=True, capture_output=True)
        subprocess.run(["git", "-C", str(repo), "-c", "user.email=fixture@example.invalid",
                        "-c", "user.name=Fixture", "commit", "--allow-empty", "-qm", "fixture"],
                       check=True, capture_output=True)
        commit = subprocess.check_output(["git", "-C", str(repo), "rev-parse", "HEAD"], text=True).strip()
        info = repo.stat()
        transcript = transcripts / (label + ".jsonl")
        transcript.touch(mode=0o600)
        repos.append(dict(root=str(repo), file_id=f"{info.st_dev}:{info.st_ino}", commit=commit,
                          session="installed-fixture-" + label, transcript=str(transcript)))
    save(root / "attestation.json", dict(home=dict(path=str(home), account=pwd.getpwuid(os.getuid()).pw_name,
                                                  uid=os.getuid()), repos=repos, transcript_root=str(transcripts)))


def config(command):
    credential = command["credential"]
    return dict(version=1, url=credential["origin"], token=credential["token"],
                credential_id=credential["id"], binding_id=command["binding_id"],
                client_id=command["client_id"], expires_at=credential["expires_at"],
                policy=command["fence"], workspaces=command["workspaces"],
                transcript_roots=command["transcript_roots"])


def denied(call):
    from capture.transport import ClientError
    try:
        call()
    except ClientError:
        return
    raise AssertionError("fixture expected scoped denial")


def exercise(root):
    global PHASE, COMPONENTS
    from installer.main import apply, CONFIG
    from capture.transport import Client, private_file
    from capture.collector import process
    from capture.state import State
    data = json.loads((root / "input.json").read_text())
    home = root / "home"
    assert os.environ["HOME"] == str(home)
    for command in data["commands"]:
        origin = urllib.parse.urlsplit(command["credential"]["origin"])
        assert origin.scheme == "http" and origin.hostname == "127.0.0.1" and origin.port
        assert command["home"]["path"] == str(home)
    PHASE = "install"
    executable_environment(root)
    reports = []
    for command in data["commands"]:
        report = apply(home, command, data["files"])
        # Only allowlisted state values, never tokens, paths or config bodies.
        COMPONENTS = {name: value.get("state") for name, value in report["components"].items()
                      if name in {"claude", "codex", "muse", "agy", "agents", "instructions", "credential"}
                      and value.get("state") in {"healthy", "unsupported", "misconfigured", "failed", "not_installed"}}
        assert report["credential_id"] == command["credential"]["id"]
        assert report["binding_id"] == command["binding_id"]
        assert report["overall_state"] == "healthy"
        assert report["components"]["codex"]["state"] == "unsupported"
        reports.append(report)
    envelope = private_file(home / CONFIG)
    assert envelope["version"] == 2 and len(envelope["profiles"]) == 3
    # Exercise code resolved through the installed content-addressed bundle.
    installed = home / ".local/share/tricktic-memory/memory-client"
    assert installed.is_symlink()
    for name in list(sys.modules):
        if name == "capture" or name.startswith("capture."):
            del sys.modules[name]
    sys.path.insert(0, str(installed))
    from capture.transport import Client, private_file
    from capture.collector import process
    from capture.state import State
    attested = json.loads((root / "attestation.json").read_text())
    clients = [Client(cwd=repo["root"]) for repo in attested["repos"]]
    PHASE = "recall"
    receipts = []
    for index, client in enumerate(clients):
        reply = client.rpc("recall", {"query": "fixture operating preference", "budget": {"max_items": 4}})
        aggregate = reply["result"]["structuredContent"]
        assert aggregate["contract"] == "tricktic.memory.client-recall.v2"
        legs = aggregate["results"]
        assert len(legs) == 2
        assert {leg["binding_id"] for leg in legs} == {data["bindings"][0], data["bindings"][index + 1]}
        ids = []
        for leg in legs:
            recalled = leg["result"]["structuredContent"]["recall"]
            ids.extend(recalled["memory_item_ids"])
            assert recalled["recall_id"] == recalled["event_id"]
            for item in recalled["items"]:
                assert item["sources"] and item["scope"]["type"] == leg["scope"]["scope_type"]
                assert item["applicability"]["kind"] in ("owner_preference", "project")
            receipts.append(dict(binding_id=leg["binding_id"], id=recalled["recall_id"],
                                 items=recalled["memory_item_ids"]))
        assert set(ids) == {data["items"][0], data["items"][index + 1]}
        assert data["items"][2 - index] not in ids
    # The command and stdio MCP use the installed same profile
    # selector, original provenance and per-binding receipt transport.
    for index, repo in enumerate(attested["repos"]):
        arguments = {"query": "fixture operating preference", "budget": {"max_items": 4}}
        cli = subprocess.run([str(home / ".local/bin/tricktic-mem"), "recall"],
            input=json.dumps(arguments), text=True, capture_output=True, cwd=repo["root"], timeout=20)
        assert cli.returncode == 0
        frame = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                 "params": {"name": "recall", "arguments": dict(arguments, format="json")}}
        mcp = subprocess.run([sys.executable, str(installed / "tricktic_memory_mcp.py")],
            input=json.dumps(frame) + "\n", text=True, capture_output=True, cwd=repo["root"], timeout=20)
        assert mcp.returncode == 0
        for output in (cli.stdout, mcp.stdout):
            reply = json.loads(output)
            aggregate = reply["result"]["structuredContent"]
            assert aggregate["contract"] == "tricktic.memory.client-recall.v2"
            assert {item for leg in aggregate["results"] for item in leg["result"]["structuredContent"]["recall"]["memory_item_ids"]} == {data["items"][0], data["items"][index + 1]}
    PHASE = "capture"
    roots = [client.state_root() for client in clients]
    assert roots[0] != roots[1]
    for index, (client, repo) in enumerate(zip(clients, attested["repos"])):
        payload = dict(cwd=repo["root"], session_id=repo["session"], transcript_path=repo["transcript"], hook_event_name="Stop")
        assert process(payload, "claude", client) in {"excluded", "admitted", "uncertain"}
        with Path(repo["transcript"]).open("a") as out:
            out.write(json.dumps({"type": "user", "message": {"content": "Synthetic installed capture checkpoint " + str(index)}}) + "\n")
        assert process(payload, "claude", client) == "captured"
        state = State(roots[index])
        try:
            rows = state.db.execute("SELECT source FROM boundaries").fetchall()
            assert rows == [(data["sources"][index],)]
            assert state.db.execute("SELECT count(*) FROM outbox").fetchone()[0] == 0
        finally:
            state.close()
    PHASE = "denials"
    # Explicit wrong binding headers are denied by real service authentication.
    wrong = config(data["commands"][1])
    wrong["binding_id"] = data["bindings"][2]
    denied(lambda: Client(wrong).request("/binding"))
    # A's valid grant cannot capture B's source, even when IDs are known.
    denied(lambda: clients[0].request("/capture/boundary", dict(version=1, source_id=data["sources"][1],
        observation_id=data["observations"][1], generation=str(uuid.uuid4()), end=0, uncertain=True)))
    forged = json.loads(json.dumps(envelope))
    forged["profiles"][data["bindings"][1]]["workspaces"] = config(data["commands"][2])["workspaces"]
    del forged["profiles"][data["bindings"][2]]
    denied(lambda: Client(forged, cwd=attested["repos"][1]["root"]))
    foreign = json.loads(json.dumps(envelope))
    del foreign["profiles"][data["bindings"][0]]
    other = config(data["foreign_global"])
    foreign["profiles"][other["binding_id"]] = other
    denied(lambda: Client(foreign, cwd=attested["repos"][0]["root"]))
    # Global recall grants never become a fallback writer for project mutations.
    denied(lambda: clients[0].global_profiles[0].rpc("remember", {"idempotency_key": "no-global-writer"}))
    mismatched = json.loads(json.dumps(envelope))
    entry = mismatched["profiles"][data["bindings"][1]]["workspaces"][attested["repos"][0]["root"]]
    entry["file_id"] = "wrong-incarnation"
    only_global = Client(mismatched, cwd=attested["repos"][0]["root"])
    assert only_global.config["binding_id"] == data["bindings"][0]
    denied(lambda: only_global.rpc("remember", {"idempotency_key": "no-unattested-writer"}))
    save(root / "result.json", dict(receipts=receipts, reports=reports, captures=2, denied=6,
                                    contract="tricktic.memory.installed-home-fixture.v1"))


def main():
    global PHASE
    root = Path(sys.argv[2]).resolve()
    assert root.name.startswith("memory-installed-home-") and root.parent == Path("/tmp")
    if sys.argv[1] == "setup":
        PHASE = "setup"
        setup(root)
    elif sys.argv[1] == "exercise":
        exercise(root)
    else:
        raise AssertionError("unsupported fixture phase")


if __name__ == "__main__":
    try:
        main()
        print(json.dumps({"ok": True, "phase": PHASE}))
    except Exception as error:
        line = 0
        trace = error.__traceback__
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        # No bearer, memory payload, URL or private path enters test output.
        print(json.dumps({"ok": False, "phase": PHASE, "line": line, "components": COMPONENTS}))
        raise SystemExit(1)
