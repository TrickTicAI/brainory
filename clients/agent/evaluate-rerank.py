#!/usr/bin/env python3
"""Evaluate recorded incumbent/challenger scores on a frozen, disjoint fixture.

This tool makes no provider calls. Score recordings must include measured serving
latencies; a local training loss or connection test cannot substitute for A/B.
The output is the reviewed POST /rerank/evaluations payload plus recomputed evidence.
"""
import argparse
import sys
from pathlib import Path
from rerank_tools import calibrate, canonical, fixture_cases, load_bundle, private_write, read_json, sha


def evaluate(fixture, recordings, training, artifact_id, incumbent):
    rows, _ = load_bundle(training)
    queries = {r["query"].strip().casefold() for r in rows if r.get("query")}
    cases = fixture_cases(fixture)
    if any(c["query"].strip().casefold() in queries for c in cases):
        raise ValueError("Evaluation query overlaps the training corpus")
    observed = {r["case_id"]: r for r in recordings}
    if len(observed) != len(recordings) or set(observed) != {c["case_id"] for c in cases}:
        raise ValueError("Score recordings must cover the exact frozen fixture")
    observations = []
    for case in cases:
        score = observed[case["case_id"]]
        observations.append({"case_id": case["case_id"], "expected": case["expected"],
                             **{k: score[k] for k in ("incumbent", "challenger", "incumbent_ms", "challenger_ms")}})
    metrics = {side: calibrate([(o["expected"], o[side], o[f"{side}_ms"]) for o in observations]) for side in ("incumbent", "challenger")}
    a, b = metrics["incumbent"], metrics["challenger"]
    promotable = b["f1"] > a["f1"] and b["p95_ms"] <= min(a["p95_ms"], 750)
    payload = {"artifact_id": artifact_id, "fixture_revision": fixture["revision"], "fixture_sha256": sha(canonical(fixture)),
               "incumbent": incumbent, "observations": observations}
    return {"payload": payload, "metrics": metrics, "promotable": promotable,
            "evidence_source": "recorded_frozen_fixture", "claim": "This fixture only; no hypothetical or live trained-model gain"}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for option in ("fixture", "scores", "train", "incumbent", "out"):
        p.add_argument(f"--{option}", type=Path, required=True)
    p.add_argument("--artifact-id", required=True)
    args = p.parse_args()
    try:
        result = evaluate(read_json(args.fixture), read_json(args.scores), args.train, args.artifact_id, read_json(args.incumbent))
        private_write(args.out, canonical(result) + b"\n")
        print(canonical({"promotable": result["promotable"], "pairs": len(result["payload"]["observations"])}).decode())
        return 0
    except (OSError, ValueError, KeyError, TypeError):
        print("Evaluation refused: verify fixture coverage, score bounds, measured latency and disjoint queries.", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
