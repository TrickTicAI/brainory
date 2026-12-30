#!/usr/bin/env python3
"""Stable installed capture entrypoint; no live configuration is installed here."""
import json
import os
from pathlib import Path
import sys
from capture.transport import Client, ClientError, internal_execution, private_file


def registered(payload, agent):
    """Find even a stale registration before v2 selection filters it out."""
    from capture.profiles import profiles
    from capture.collector import workspace
    path = Path(os.environ.get("REMOTE_SESSION_MEMORY_CONFIG", str(Path.home()/".config/remote-session/memory-client.json")))
    try:
        root = private_file(path)
    except FileNotFoundError:
        return None
    configs = profiles(root).values() if root.get("version") == 2 else [root]
    matches = [(cfg, entry) for cfg in configs for entry in cfg.get("workspaces", {}).values()
               if entry.get("agent") == agent and entry.get("session_id") == payload.get("session_id")]
    if not matches:
        return None
    (config, entry), = matches  # An ambiguous registration cannot select a binding.
    if workspace(config, payload.get("cwd", os.getcwd()), verify_revision=False) != entry:
        raise ClientError("unverified_workspace")
    client = Client(config)
    client.config_path = path
    if root.get("version") == 2:
        client.profile_root = root
    return client, entry


def stale_final(payload, agent, client, entry):
    """Only an unstarted ADE capture may close via the same host binding."""
    from capture.collector import transcript
    from capture.state import State
    from host.capture import capture
    from host.client import HostClient, detect_project, state_path
    if payload.get("hook_event_name") not in {"SessionEnd", "ProcessExit"}:
        return
    project = detect_project(payload.get("cwd"))
    if not project:
        return
    binding = client.config["binding_id"]
    authority = client.request("/binding").get("scope", {})
    if (authority.get("binding_id") != binding or authority.get("scope_type") != "project"
            or authority.get("upstream_project_id") != project):
        return
    policy = client.request("/capture/capabilities/" + entry["source_id"])
    if policy.get("capture_allowed") is not True:
        return
    scope = "project:" + project
    host = HostClient(scope)
    if not binding or host.base != client.base or host.binding().get("binding_id") != binding:
        return
    path, _ = transcript(payload, agent, client.config)
    if client.state_root().resolve() == (state_path() / "capture").resolve():
        return  # Never take the same outbox lock twice.
    state = State(client.state_root())
    try:
        with state.locked():
            client.assert_current()
            if state.get(entry["source_id"]).get("end", 0):
                return  # No replay of previously admitted, paused or uncertain bytes.
            capture(dict(payload, transcript_path=str(path)), agent, scope=scope, binding=binding)
    finally:
        state.close()


def main(agent="claude"):
    if internal_execution():
        return 0
    try:
        raw=sys.stdin.buffer.read(65537)
        if len(raw)>65536:
            return 0
        payload=json.loads(raw)
        if "--agent" in sys.argv:
            agent=sys.argv[sys.argv.index("--agent")+1]
        if not isinstance(payload, dict):
            return 0
        registration = registered(payload, agent)
        if registration:
            from capture.collector import process, workspace
            client, entry = registration
            try:
                workspace(client.config, payload.get("cwd", os.getcwd()))
            except ClientError as exc:
                if exc.reason == "stale_observation":
                    stale_final(payload, agent, client, entry)
                return 0
            # Preserve normal profile selection and admission. An error here
            # could be a policy refusal or a handoff already committed.
            process(payload, agent)
            return 0
        from host.client import available
        if available():
            from host.capture import capture
            capture(payload, agent)
    except Exception:
        pass  # Hooks never print content, credentials, private paths or errors.
    return 0

if __name__=="__main__":
    raise SystemExit(main())
