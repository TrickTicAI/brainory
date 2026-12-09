"""Discovery, dry-run, deliberate resync and automatic ingress use the same gates."""
import hashlib
import hmac
import json
import os
from pathlib import Path
from capture.transport import ClientError
from .files import discover, guard, read


def prepare(client, root, path, review=False, include_user=False, expected=None, admission=None):
    file_guard = guard(root, path)
    if expected is not None and expected != file_guard:
        raise ClientError("source_changed")
    request = {"root_id": root["id"], "path": str(path), "review": review}
    current = client.request("/local-sync/admission", request)
    if current.get("disposition") != "admitted":
        raise ClientError(current.get("disposition", "invalid_response"))
    admitted = admission or current
    if admitted.get("policy_epochs") != current.get("policy_epochs") or admitted.get("deletion_watermark") != current.get("deletion_watermark"):
        raise ClientError("policy_changed")
    body = read(root, path, file_guard)
    if body is not None and body["memory_type"] == "user" and not current.get("user_opt_in", False) and not (review and include_user):
        raise ClientError("skip_user")
    latest = client.request("/local-sync/admission", request)
    if latest.get("disposition") != "admitted" or latest.get("policy_epochs") != admitted.get("policy_epochs") or latest.get("deletion_watermark") != admitted.get("deletion_watermark"):
        raise ClientError("policy_changed")
    client.epochs = admitted["policy_epochs"]
    return {"admission_id": admitted["admission_id"], "file": body, "include_user": include_user}, (file_guard, admitted)


def apply(client, body, confirmation=None):
    payload = {"input": body, "confirmation": confirmation}
    key = hmac.new(client.config["token"].encode(), json.dumps(payload, sort_keys=True, separators=(",", ":")).encode(), hashlib.sha256).hexdigest()
    return client.request("/local-sync/apply", payload, key)


def sync(client, state, directory=None, all_projects=False, dry_run=False, review=False, include_user=False, confirm=None, cwd=None):
    roots = discover(client.request("/local-sync/roots")["roots"], directory, all_projects, cwd)
    results = []
    for root in roots:
        paths = set(client.request("/local-sync/paths", {"root_id": root["id"]})["paths"])
        paths.update(str(path) for path in Path(root["directory"]).glob("*.md") if path.name.upper() != "MEMORY.MD")
        if len(paths) > 1024:
            raise ClientError("too_many_sources")
        for path in sorted(paths):
            try:
                body, receipt = prepare(client, root, path, review or dry_run, include_user)
                if review or dry_run:
                    preview = client.request("/local-sync/preview", body)
                    action = preview["impact"]["disposition"]
                    if dry_run:
                        results.append({"path": path, "disposition": action, "dry_run": True})
                        continue
                    if confirm is None or not confirm(path, body["file"], action):
                        results.append({"path": path, "disposition": "not_confirmed"})
                        continue
                    # Reopen and compare complete bytes. The original admission
                    # and server digest must still describe this exact preview.
                    again, _ = prepare(client, root, path, True, include_user, expected=receipt[0], admission=receipt[1])
                    if again != body:
                        raise ClientError("source_changed")
                    result = apply(client, body, {"preview_id": preview["id"], "digest": preview["digest"]})
                else:
                    try:
                        result = apply(client, body)
                    except ClientError as error:
                        if error.retryable:
                            state.enqueue(client, root, path, receipt[0], receipt[1])
                            results.append({"path": path, "disposition": "queued"})
                            continue
                        raise
                results.append({"path": path, "disposition": result["disposition"], "source_id": result["source_id"]})
            except ClientError as error:
                hints = {
                    "review_required": "Run --dry-run, then --review to inspect and confirm the current whole file.",
                    "policy_denied": "Check inherited capture mode, pause and source exclusions. Resume still requires reviewed resync.",
                    "skip_user": "User-type files require an explicit owner --review --include-user opt-in.",
                    "secret_prohibited": "Remove possible credentials from the complete source before review.",
                    "source_changed": "The source identity or bytes changed. Run a fresh owner preview.",
                    "unsafe_file": "Use an owner-owned regular Markdown file without writable group permissions or links.",
                }
                results.append({"path": path, "disposition": error.reason, "next_step": hints.get(error.reason, "Verify the selected scoped client and attested source; retry a fresh preview.")})
    return results
