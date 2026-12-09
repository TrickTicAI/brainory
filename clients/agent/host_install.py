#!/usr/bin/env python3
"""Fetch, verify and install the TrickTic memory client bundle in this home.

usage: host_install.py --url URL --credential FILE [--expect-digest SHA256]
                       [--replace-metrix] [--verify-only]
       host_install.py --url URL --code CODE

Standard library only, so it runs before any client is installed. The bundle
is checked before anything is written or run: its canonical SHA-256 (and the
digest the operator expects, when given), the exact file allowlist with each
file's digest and size, and the total size bound. FILE is the private (0600)
host credential issued by `memory-provision.py issue-host`. Prints one JSON
report; never prints the credential.

With --code (the copyable step of the settings site's first-run guide, or of
Connect a computer on its Connected agents page) the one-time code is exchanged
for this home's host credential, the client is installed, and the outcome is
reported back with this computer's name and client version so the page can
show it. A code from Connected agents gives a credential that works once the
owner approves this computer on that page; the installer waits for that. It
then prints plain sentences instead of JSON.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import stat
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request

HARD_MAX_BYTES = 4 * 1024 * 1024
MANIFEST_MAX_BYTES = 256 * 1024
ALLOWED = re.compile(r"^(?:[a-z_]+/)?[a-z_]+\.py$|^tricktic-mem$|^capture/secret-syntax\.json$")
REQUIRED = {"installer/host.py", "installer/main.py", "installer/native.py", "tricktic-mem",
            "memory_session_hook.py", "memory_capture_hook.py", "tricktic_memory_mcp.py"}


class Refused(Exception):
    pass


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        raise Refused("redirect_denied")


def private_json(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077 or info.st_size > 65536:
            raise Refused("unsafe_credential_file")
        with os.fdopen(fd, "r", closefd=False) as f:
            return json.load(f)
    finally:
        os.close(fd)


def safe_url(value):
    url = urllib.parse.urlsplit(value)
    if url.username or url.password or url.query or url.fragment or url.path not in ("", "/") or not (
            url.scheme == "https" or url.scheme == "http" and url.hostname in ("localhost", "127.0.0.1", "::1")):
        raise Refused("unsafe_authority")
    return value.rstrip("/")


def fetch(url, token, path, limit):
    opener = urllib.request.build_opener(NoRedirect(), urllib.request.ProxyHandler({}))
    req = urllib.request.Request(url + "/api/memory/v1/host/client-bundle" + path, headers={
        "Authorization": "Bearer " + token, "X-Memory-Scope": "global_user"})
    try:
        with opener.open(req, timeout=20) as response:
            raw = response.read(limit + 1)
    except urllib.error.HTTPError as exc:
        raise Refused(f"http_{exc.code}") from None
    except (OSError, ValueError):
        raise Refused("service_unavailable") from None
    if len(raw) > limit:
        raise Refused("bundle_too_large")
    return json.loads(raw)


def post(url, path, body, token=None):
    opener = urllib.request.build_opener(NoRedirect(), urllib.request.ProxyHandler({}))
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = "Bearer " + token
    req = urllib.request.Request(url + path, data=json.dumps(body).encode(), headers=headers, method="POST")
    try:
        with opener.open(req, timeout=20) as response:
            raw = response.read(65537)
    except urllib.error.HTTPError as exc:
        raise Refused(f"http_{exc.code}") from None
    except (OSError, ValueError):
        raise Refused("service_unavailable") from None
    return json.loads(raw) if raw else {}


AGENTS = {"claude": "Claude Code", "codex": "Codex", "muse": "Muse", "agy": "Antigravity"}
# What to do next, in the words of someone who has never seen this service.
WHY = {
    "http_403": "The code was not accepted. Codes work once and for 30 minutes; create a new step on the page.",
    "service_unavailable": "Memory did not answer at that address. Check that it is running and reachable from this computer.",
    "unsafe_authority": "The address must start with https://, or be this computer (http://127.0.0.1).",
}


# How long the installer waits for the owner to approve this computer.
APPROVAL_WAIT_SECONDS = 15 * 60
APPROVAL_POLL_SECONDS = 3


def computer_name():
    """This computer's name as the page shows it, or nothing usable."""
    name = re.sub(r"[^A-Za-z0-9._-]", "", socket.gethostname())[:255]
    return name or None


def tell(url, token, overall, components, about=None):
    """Report the outcome to the page; a lost report never fails the install.
    Returns the service's answer ({} from an older service), None when lost."""
    try:
        return post(url, "/api/memory/v1/host/install-report",
                    {"overall_state": overall, "components": components, **(about or {})}, token)
    except Refused:
        return None


def approved(url, token):
    """Whether the owner approved this computer yet; None when unknown."""
    opener = urllib.request.build_opener(NoRedirect(), urllib.request.ProxyHandler({}))
    req = urllib.request.Request(url + "/api/memory/v1/host/approval", headers={"Authorization": "Bearer " + token})
    try:
        with opener.open(req, timeout=20) as response:
            return json.loads(response.read(4097)).get("approved") is True
    except urllib.error.HTTPError as exc:
        return False if exc.code in (401, 403) else None
    except (OSError, ValueError):
        return None


def await_approval(url, token, name):
    print(f"Approve {name or 'this computer'} on the Connected agents page to finish. Waiting for approval...",
          flush=True)
    deadline = time.monotonic() + APPROVAL_WAIT_SECONDS
    while time.monotonic() < deadline:
        if approved(url, token):
            return True
        time.sleep(APPROVAL_POLL_SECONDS)
    return False


def explain(report, reported, waiting=False):
    """The --code outcome as sentences."""
    if "error" in report:
        print("Memory was not connected. " + WHY.get(report["error"], f"Reason: {report['error']}."))
        return
    states = {name: part.get("state") for name, part in report.get("components", {}).items()}
    ready = [AGENTS[name] for name in AGENTS if states.get(name) == "healthy"]
    broken = [AGENTS[name] for name in AGENTS if states.get(name) in ("failed", "misconfigured")]
    if ready:
        print("Memory is connected for: " + ", ".join(ready) + ".")
    else:
        print("Memory was installed, but no coding agent it knows was found on this computer.")
    if broken:
        print("Could not be set up: " + ", ".join(broken) + ".")
    own = report.get("builtin_memory") or {}
    still = [AGENTS[name] for name in ("claude", "codex") if own.get(name) == "on"]
    if still:
        print("Still keeping their own separate memory: " + ", ".join(still) + ". Run this step again.")
    if waiting:
        print("This computer is not approved yet. Approve it on the Connected agents page; "
              "memory starts working for it then, with nothing to run again here.")
    else:
        print("Go back to the page: it shows this computer as connected." if reported
              else "The page could not be told; press Check again there.")


def canonical(files):
    return json.dumps(files, sort_keys=True, separators=(",", ":"))


def verify(manifest, bundle, expect=None):
    """Every check passes before any byte is written or any code runs."""
    listed = manifest.get("files")
    if (not isinstance(listed, list) or manifest.get("file_count") != len(listed)
            or not isinstance(manifest.get("max_bytes"), int) or not 0 < manifest["max_bytes"] <= HARD_MAX_BYTES):
        raise Refused("invalid_manifest")
    paths = [entry.get("path") for entry in listed]
    if len(set(paths)) != len(paths) or not all(isinstance(p, str) and ALLOWED.match(p) for p in paths):
        raise Refused("file_not_allowed")
    if not REQUIRED <= set(paths):
        raise Refused("bundle_incomplete")
    if expect and manifest.get("sha256") != expect:
        raise Refused("digest_mismatch")
    files = bundle.get("files")
    if not isinstance(files, dict) or set(files) != set(paths) or bundle.get("manifest") != manifest:
        raise Refused("file_not_allowed")
    for entry in listed:
        text = files[entry["path"]]
        if not isinstance(text, str):
            raise Refused("invalid_bundle")
        raw = text.encode()
        if len(raw) != entry.get("bytes") or hashlib.sha256(raw).hexdigest() != entry.get("sha256"):
            raise Refused("file_digest_mismatch")
    body = canonical(files).encode()
    if len(body) > manifest["max_bytes"] or len(body) != manifest.get("canonical_bytes"):
        raise Refused("bundle_too_large")
    if hashlib.sha256(body).hexdigest() != manifest.get("sha256"):
        raise Refused("digest_mismatch")
    return files


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    p.add_argument("--url", required=True)
    source = p.add_mutually_exclusive_group(required=True)
    source.add_argument("--credential")
    source.add_argument("--code")
    p.add_argument("--expect-digest")
    # Only for replacing the earlier Metrix client on its hosts: accepted, not listed.
    p.add_argument("--replace-metrix", action="store_true", help=argparse.SUPPRESS)
    p.add_argument("--verify-only", action="store_true")
    args = p.parse_args(argv)
    token = None
    try:
        url = safe_url(args.url)
        if args.code and (args.verify_only or args.replace_metrix or args.expect_digest):
            raise Refused("code_takes_no_option")
        credential = (post(url, "/api/memory/v1/host/install-code", {"code": args.code})
                      if args.code else private_json(args.credential))
        token = credential.get("token")
        if not isinstance(token, str) or not token.startswith("memhost_") or not credential.get("credential_id"):
            raise Refused("invalid_credential")
        manifest = fetch(url, token, "", MANIFEST_MAX_BYTES)
        if not isinstance(manifest, dict) or not isinstance(manifest.get("sha256"), str) or not re.fullmatch(r"[0-9a-f]{64}", manifest["sha256"]):
            raise Refused("invalid_manifest")
        limit = min(int(manifest.get("max_bytes", 0)), HARD_MAX_BYTES) + MANIFEST_MAX_BYTES
        bundle = fetch(url, token, "/" + manifest["sha256"], limit)
        files = verify(manifest, bundle, args.expect_digest)
        report = {"bundle_revision": manifest["sha256"], "files": len(files), "verified": True}
        if not args.verify_only:
            with tempfile.TemporaryDirectory(prefix="tricktic-memory-install-") as directory:
                for name, text in files.items():
                    path = Path(directory) / name
                    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
                    path.write_text(text)
                sys.path.insert(0, directory)
                from installer.host import install
                report.update(install(Path.home(), files, credential, url, args.replace_metrix))
        if args.code:
            states = {name: part.get("state") for name, part in report.get("components", {}).items()}
            name = computer_name()
            about = {"client_version": manifest["sha256"], **({"hostname": name} if name else {}),
                     **({"builtin_memory": report["builtin_memory"]} if "builtin_memory" in report else {})}
            answer = tell(url, token, report.get("overall_state", "misconfigured"), states, about)
            waiting = isinstance(answer, dict) and answer.get("approved") is False
            if waiting and report.get("overall_state") == "healthy":
                waiting = not await_approval(url, token, name)
            explain(report, answer is not None, waiting)
        else:
            print(json.dumps(report))
        return 0 if report.get("overall_state", "healthy") == "healthy" else 1
    except Refused as exc:
        failure = {"error": str(exc)}
    except Exception:
        # Never echo configuration, paths, response bodies or credentials.
        failure = {"error": "install_failed"}
    if args.code:
        # The code is spent once a credential came back: say so on the page too.
        if isinstance(token, str) and token.startswith("memhost_"):
            tell(url, token, "misconfigured", {})
        explain(failure, False)
    else:
        print(json.dumps(failure))
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
