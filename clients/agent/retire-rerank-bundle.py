#!/usr/bin/env python3
"""Apply an authority retirement fence to a manifest-owned offline bundle.

The reviewed --fence JSON must identify export_id and state invalidated,
quarantined or retired. Only listed, hash-matching regular files are removed;
symlinks, changed files and unrelated files fail closed. This does not untrain
weights on another serving replica or attest deletion at an external provider.
"""
import argparse
import sys
from pathlib import Path
from rerank_tools import canonical, private_write, read_json, sha


def retire(bundle, fence):
    if bundle.is_symlink() or fence.get("state") not in ("invalidated", "quarantined", "retired"):
        raise ValueError("A matching authority retirement fence is required")
    marker = bundle / "retired.json"
    resumed = marker.exists()
    if resumed:
        disposition = read_json(marker)
        if disposition["export_id"] != fence["export_id"] or disposition["state"] != "retired":
            raise ValueError("Wrong retirement lineage")
        files = disposition["files"]
    else:
        manifest_name = "artifact-manifest.json" if (bundle / "artifact-manifest.json").exists() else "manifest.json"
        manifest = read_json(bundle / manifest_name)
        if fence["export_id"] != manifest["export_id"]:
            raise ValueError("Wrong bundle lineage")
        files = dict(manifest.get("files", {"training.jsonl": manifest.get("dataset_sha256")}))
        files[manifest_name] = sha((bundle / manifest_name).read_bytes())
    checked = []
    for name, expected in files.items():
        path = Path(name)
        if path.is_absolute() or not name or any(part in ("", ".", "..") for part in name.split("/")):
            raise ValueError("Unsafe owned file path")
        current = bundle
        for part in path.parts:
            current = current / part
            if current.is_symlink():
                raise ValueError("Owned paths cannot traverse symlinks")
        if resumed and not current.exists():
            continue
        if not current.is_file() or sha(current.read_bytes()) != expected:
            raise ValueError("Owned file changed; review cleanup manually")
        checked.append(current)
    # The marker precedes deletion so an interrupted cleanup cannot retrain or
    # serve a partly deleted bundle. A receipt is issued only after deletion.
    if not resumed:
        private_write(marker, canonical({"export_id": fence["export_id"], "state": "retired", "files": files}) + b"\n")
    for path in checked:
        path.unlink()
    receipt = {"export_id": fence["export_id"], "state": "retired", "deleted_files": len(files),
               "unlearning": False, "external_replicas": "separate cleanup required"}
    receipt_path = bundle / "cleanup-receipt.json"
    if receipt_path.exists():
        if read_json(receipt_path) != receipt:
            raise ValueError("Cleanup receipt mismatch")
    else:
        private_write(receipt_path, canonical(receipt) + b"\n")
    return receipt


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bundle", type=Path, required=True)
    p.add_argument("--fence", type=Path, required=True)
    args = p.parse_args()
    try:
        print(canonical(retire(args.bundle, read_json(args.fence))).decode())
        return 0
    except (OSError, ValueError, KeyError, TypeError):
        print("Cleanup refused: review the authority fence and exact owned files.", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
