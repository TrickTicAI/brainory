#!/usr/bin/env python3
"""Calibrate an incumbent on recorded frozen-fixture observations, without training."""
import argparse
import sys
from pathlib import Path
from rerank_tools import calibrate, canonical, fixture_cases, private_write, read_json, sha


def evaluate(fixture, scores, model):
    cases = fixture_cases(fixture)
    observed = {s["case_id"]: s for s in scores}
    if len(observed) != len(scores) or set(observed) != {c["case_id"] for c in cases}:
        raise ValueError("Scores must cover the exact fixture")
    observations = [{"case_id": c["case_id"], "expected": c["expected"],
                     "score": observed[c["case_id"]]["score"], "latency_ms": observed[c["case_id"]]["latency_ms"]} for c in cases]
    metrics = calibrate([(o["expected"], o["score"], o["latency_ms"]) for o in observations])
    return {"payload": {"model": model, "fixture_sha256": sha(canonical(fixture)), "fixture_revision": fixture["revision"], "observations": observations},
            "metrics": metrics, "claim": "Recorded fixture only; no live quality is inferred"}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for option in ("fixture", "scores", "model", "out"):
        p.add_argument(f"--{option}", type=Path, required=True)
    args = p.parse_args()
    try:
        result = evaluate(read_json(args.fixture), read_json(args.scores), read_json(args.model))
        private_write(args.out, canonical(result) + b"\n")
        print(canonical(result["metrics"]).decode())
        return 0
    except (OSError, ValueError, KeyError, TypeError):
        print("Calibration refused: check exact fixture coverage, bounded scores and recorded latency.", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
