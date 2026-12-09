#!/usr/bin/env python3
"""Materialize an explicitly authorized rerank export into a private offline bundle.

--input is the response of GET /api/memory/v1/rerank/training-exports/{id}.
This command does not query a live authority or infer missing recall queries.
"""
import argparse
import sys
from pathlib import Path
from rerank_tools import SCHEMA, canonical, dataset, private_write, read_json, readiness, sha, validate_rows


def export(envelope, out):
    manifest, rows = envelope["manifest"], envelope["rows"]
    validate_rows(rows)
    data = dataset(rows)
    if manifest["schema"] != SCHEMA or manifest["dataset_sha256"] != sha(data) or manifest["rows"] != len(rows):
        raise ValueError("The authority lineage manifest does not match the exported data")
    _, blockers = readiness(rows)
    if manifest["training_ready"] != (not blockers):
        raise ValueError("The authority and offline readiness reports disagree")
    out.mkdir(mode=0o700, parents=False, exist_ok=False)
    private_write(out / "training.jsonl", data)
    private_write(out / "manifest.json", canonical(manifest) + b"\n")
    return {"export_id": manifest["export_id"], "rows": len(rows), "training_ready": not blockers, "blockers": blockers}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--input", type=Path, required=True)
    p.add_argument("--out", type=Path, required=True)
    args = p.parse_args()
    try:
        report = export(read_json(args.input), args.out)
        print(canonical(report).decode())
        return 0
    except (OSError, ValueError, KeyError, TypeError):
        print("Export refused: review the bounded authority export and lineage manifest.", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
