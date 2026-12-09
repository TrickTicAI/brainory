"""Offline rerank bundle validation; no network, credentials or live DB access."""
from __future__ import annotations
import hashlib
import json
import math
import os
from pathlib import Path

SCHEMA = "ade.rerank.training.v1"
SIGNALS = {"positive": 1.0, "mixed": 0.5, "negative": 0.0, "unknown": 0.0}


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()


def sha(data):
    return hashlib.sha256(data).hexdigest()


def read_json(path, maximum=4 * 1024 * 1024):
    if path.is_symlink() or not path.is_file() or path.stat().st_size > maximum:
        raise ValueError("Expected a bounded regular input file")
    return json.loads(path.read_bytes())


def private_write(path, data):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "wb") as stream:
        stream.write(data)


def dataset(rows):
    return b"".join(canonical(row) + b"\n" for row in rows)


def validate_rows(rows):
    if not isinstance(rows, list) or not 1 <= len(rows) <= 500:
        raise ValueError("Training exports contain 1..500 pairs, without silent clipping")
    seen = set()
    for row in rows:
        if row.get("label_origin") != "owner.explicit.v1" or row.get("purpose") != "recall":
            raise ValueError("Retired, internal, probe and setup labels cannot enter training")
        pair = (row["recall_id"], row["candidate_id"])
        if pair in seen or not all(pair) or not row.get("sources"):
            raise ValueError("Duplicate pair or missing source lineage")
        seen.add(pair)
        signal = row["signal"]
        weight = row["weight"]
        if signal not in SIGNALS or row["label"] != SIGNALS[signal]:
            raise ValueError("Unknown or inconsistent usefulness label")
        if isinstance(weight, bool) or not math.isfinite(weight) or not 0 <= weight <= 1:
            raise ValueError("Invalid label weight")
        if signal == "unknown" and weight != 0:
            raise ValueError("Unknown labels must be excluded by zero weight")
        query = row.get("query")
        if row.get("query_available") != (query is not None):
            raise ValueError("Missing queries must remain explicitly missing")
        if query is not None and (not query.strip() or len(query.encode()) > 4000):
            raise ValueError("Invalid query")
        if not row.get("candidate_text") or len(row["candidate_text"].encode()) > 4000:
            raise ValueError("Invalid candidate text")


def readiness(rows, minimum=200):
    usable = [r for r in rows if r.get("query") and r["weight"] > 0 and r["signal"] != "unknown"]
    positive = sum(r["label"] >= 0.5 for r in usable)
    blockers = []
    if len(usable) < minimum:
        blockers.append(f"Only {len(usable)} usable query pairs; need {minimum}")
    if positive < 2 or len(usable) - positive < 2:
        blockers.append("Both relevance classes need at least two query-bearing examples")
    return usable, blockers


def load_bundle(directory):
    if directory.is_symlink() or (directory / "retired.json").exists():
        raise ValueError("The bundle is retired or unavailable")
    manifest = read_json(directory / "manifest.json")
    data_path = directory / "training.jsonl"
    if data_path.is_symlink() or data_path.stat().st_size > 2 * 1024 * 1024:
        raise ValueError("Invalid dataset file")
    data = data_path.read_bytes()
    if manifest["schema"] != SCHEMA or sha(data) != manifest["dataset_sha256"]:
        raise ValueError("The training manifest does not match the dataset")
    rows = [json.loads(line) for line in data.splitlines()]
    validate_rows(rows)
    if len(rows) != manifest["rows"]:
        raise ValueError("Training row count mismatch")
    return rows, manifest


def split(rows, fraction=0.2):
    """Freeze query groups rather than leaking the same query across partitions."""
    train, validation = [], []
    for row in rows:
        bucket = int(sha(row["query"].strip().casefold().encode())[:8], 16) % 10000
        (validation if bucket < fraction * 10000 else train).append(row)
    for part in (train, validation):
        classes = {row["label"] >= 0.5 for row in part}
        if classes != {True, False}:
            raise ValueError("Collect more distinct queries: each partition needs both classes")
    return train, validation


def calibrate(observations):
    if any(type(expected) is not bool or isinstance(score, bool) or not isinstance(score, (int, float))
           or type(latency) is not int for expected, score, latency in observations):
        raise ValueError("Use explicit boolean relevance, numeric scores and integer measured latency")
    if not 4 <= len(observations) <= 5000 or min(sum(o[0] for o in observations), sum(not o[0] for o in observations)) < 2:
        raise ValueError("Calibration needs both classes with at least two examples")
    if any(not math.isfinite(s) or not 0 <= s <= 1 or not 0 <= latency <= 30000 for _, s, latency in observations):
        raise ValueError("Invalid normalized score or latency")
    latency = sorted(o[2] for o in observations)
    best = None
    for threshold in sorted({o[1] for o in observations}):
        tp = sum(expected and score >= threshold for expected, score, _ in observations)
        fp = sum(not expected and score >= threshold for expected, score, _ in observations)
        if not tp or fp:
            continue
        recall = tp / sum(o[0] for o in observations)
        result = {"threshold": threshold, "precision": 1.0, "recall": recall, "f1": 2 * recall / (1 + recall),
                  "false_injections": fp, "abstentions": sum(o[1] < threshold for o in observations),
                  "p50_ms": latency[math.ceil(len(latency) * 0.5) - 1], "p95_ms": latency[math.ceil(len(latency) * 0.95) - 1]}
        if best is None or result["f1"] > best["f1"]:
            best = result
    if best is None:
        raise ValueError("No useful operating point avoids false injections on this fixture")
    return best


def fixture_cases(fixture):
    cases = fixture["cases"]
    revision = fixture["revision"]
    if not isinstance(revision, str) or not revision or len(revision) > 128 or not 4 <= len(cases) <= 50:
        raise ValueError("Frozen replay is bounded to 4..50 distinct pairs and a named revision")
    seen = set()
    for case in cases:
        name = case["case_id"]
        if not isinstance(name, str) or not name or len(name) > 128 or name in seen or type(case["expected"]) is not bool:
            raise ValueError("Invalid frozen case identity or relevance")
        seen.add(name)
        if "query" in case and (not isinstance(case["query"], str) or not case["query"].strip() or len(case["query"].encode()) > 4000):
            raise ValueError("Invalid frozen query")
    return cases
