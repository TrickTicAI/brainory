#!/usr/bin/env python3
"""Stable installed capture entrypoint; no live configuration is installed here."""
import json
import os
import sys
from capture.transport import internal_execution


def ade_owned(payload, agent):
    """The ADE registered this exact session (even after the checkout changed)."""
    try:
        from capture.collector import workspace
        from capture.transport import Client
        client = Client(cwd=payload.get("cwd", os.getcwd()))
        entry = workspace(client.config, payload.get("cwd", os.getcwd()), verify_revision=False)
    except Exception:
        return False
    return entry.get("agent") == agent and entry.get("session_id") == payload.get("session_id")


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
        if ade_owned(payload, agent):
            from capture.collector import process
            process(payload,agent)
        else:
            from host.client import available
            if available():
                from host.capture import capture
                capture(payload, agent)
    except Exception:
        pass  # Hooks never print content, credentials, private paths or errors.
    return 0

if __name__=="__main__":
    raise SystemExit(main())
