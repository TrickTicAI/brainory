#!/usr/bin/env python3
"""Isolated, standard-library conformance for the optional offline workflow."""
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import rerank_tools as tools

ROOT = Path(__file__).resolve().parent


def module(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), ROOT / f"{name}.py")
    loaded = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(loaded)
    return loaded


EXPORT = module("export-rerank-training")
TRAIN = module("train-rerank-distill")
EVALUATE = module("evaluate-rerank")
CALIBRATE = module("calibrate-rerank")
RETIRE = module("retire-rerank-bundle")


def rows(count=200):
    return [{"candidate_id": f"candidate-{i % 2}", "candidate_text": "Synthetic evidence",
             "candidate_revision": 1, "query": f"Synthetic query {i}", "query_available": True,
             "recall_id": f"recall-{i}", "signal": "positive" if i % 2 == 0 else "negative",
             "label": 1.0 if i % 2 == 0 else 0.0, "weight": 1.0, "label_origin": "owner.explicit.v1", "purpose": "recall",
             "sources": [{"id": f"candidate-{i % 2}", "lineage": "synthetic-lineage", "incarnation": "synthetic-incarnation"}]} for i in range(count)]


def envelope(data):
    return {"rows": data, "manifest": {"schema": tools.SCHEMA, "export_id": "synthetic-export",
                                     "rows": len(data), "dataset_sha256": tools.sha(tools.dataset(data)),
                                     "training_ready": not tools.readiness(data)[1]}}


class OfflineRerank(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="ex-core-26-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.bundle = self.root / "training"
        EXPORT.export(envelope(rows()), self.bundle)

    def test_missing_queries_remain_missing_and_readiness_blocks_training(self):
        data = rows(2)
        data[0]["query"] = None
        data[0]["query_available"] = False
        out = self.root / "incomplete"
        report = EXPORT.export(envelope(data), out)
        self.assertFalse(report["training_ready"])
        actual, _ = tools.load_bundle(out)
        self.assertIsNone(actual[0]["query"])
        base = self.root / "base"
        base.mkdir()
        with self.assertRaises(ValueError):
            TRAIN.plan(out, base)

    def test_retired_probe_unknown_duplicate_and_modified_data_fail_closed(self):
        for field, value in (("label_origin", "implicit.v1"), ("purpose", "setup"), ("signal", "unknown")):
            data = rows(2)
            data[0][field] = value
            with self.assertRaises(ValueError):
                tools.validate_rows(data)
        data = rows(2)
        data.append(data[0].copy())
        with self.assertRaises(ValueError):
            tools.validate_rows(data)
        (self.bundle / "training.jsonl").write_text("changed")
        with self.assertRaises(ValueError):
            tools.load_bundle(self.bundle)

    def test_plan_works_without_gpu_or_training_packages_and_splits_query_groups(self):
        base = self.root / "base"
        base.mkdir()
        out = self.root / "plan.json"
        result = subprocess.run([sys.executable, str(ROOT / "train-rerank-distill.py"), "--train", str(self.bundle),
                                 "--base", str(base), "--out", str(out), "--plan"], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        train, validation, recipe = TRAIN.plan(self.bundle, base)
        self.assertEqual(recipe["train_pairs"] + recipe["validation_pairs"], 200)
        self.assertFalse({r["query"] for r in train} & {r["query"] for r in validation})
        self.assertEqual(os.stat(out).st_mode & 0o777, 0o600)
        with self.assertRaises(ValueError):
            TRAIN.plan(self.bundle, self.root / "missing")

    def test_model_specific_calibration_and_ab_latency_gate(self):
        fixture = {"revision": "frozen-synthetic-v1", "cases": [
            {"case_id": str(i), "query": f"Disjoint test {i}", "expected": expected}
            for i, expected in enumerate((True, True, False, False))]}
        scores = [{"case_id": str(i), "incumbent": a, "challenger": b, "incumbent_ms": 80, "challenger_ms": 70}
                  for i, (a, b) in enumerate(((0.8, 0.9), (0.3, 0.85), (0.5, 0.1), (0.2, 0.2)))]
        result = EVALUATE.evaluate(fixture, scores, self.bundle, "synthetic-artifact", {"model": "incumbent"})
        self.assertTrue(result["promotable"])
        self.assertAlmostEqual(result["metrics"]["incumbent"]["f1"], 2 / 3)
        self.assertEqual(result["metrics"]["challenger"]["threshold"], 0.85)
        scores[0]["challenger_ms"] = 100
        self.assertFalse(EVALUATE.evaluate(fixture, scores, self.bundle, "synthetic-artifact", {})["promotable"])
        with self.assertRaises(ValueError):
            EVALUATE.evaluate(fixture, scores + [scores[0]], self.bundle, "synthetic-artifact", {})
        fixture["cases"][0]["query"] = "Synthetic query 0"
        with self.assertRaises(ValueError):
            EVALUATE.evaluate(fixture, scores, self.bundle, "synthetic-artifact", {})
        low = tools.calibrate([(True, .21, 10), (True, .23, 20), (False, .09, 10), (False, .1, 20)])
        self.assertEqual(low["threshold"], .21)
        for score in (float("nan"), -0.1, 1.1):
            with self.assertRaises(ValueError):
                tools.calibrate([(True, score, 10), (True, .23, 20), (False, .09, 10), (False, .1, 20)])

    def test_incumbent_calibration_needs_no_training_artifact(self):
        fixture = {"revision": "frozen", "cases": [{"case_id": str(i), "expected": i < 2} for i in range(4)]}
        scores = [{"case_id": str(i), "score": score, "latency_ms": 20}
                  for i, score in enumerate((.21, .23, .09, .1))]
        result = CALIBRATE.evaluate(fixture, scores, {"model": "synthetic-local"})
        self.assertEqual(result["metrics"]["threshold"], .21)
        self.assertNotIn("artifact_id", result["payload"])

    def test_shipped_frozen_corpus_binds_calibration_without_inferred_live_gains(self):
        fixture = tools.read_json(ROOT / "fixtures/rerank/frozen-v1.json")
        scores = [{"case_id": c["case_id"], "score": .9 if c["expected"] else .1, "latency_ms": 20}
                  for c in fixture["cases"]]
        result = CALIBRATE.evaluate(fixture, scores, {"model": "synthetic-conformance"})
        self.assertEqual(len(result["payload"]["observations"]), 8)
        self.assertEqual(result["payload"]["fixture_sha256"], tools.sha(tools.canonical(fixture)))
        self.assertEqual(result["metrics"]["false_injections"], 0)
        self.assertEqual(result["metrics"]["threshold"], .9)

    def test_owned_cleanup_is_idempotent_preserves_unrelated_files_and_blocks_reuse(self):
        unrelated = self.bundle / "unrelated.txt"
        unrelated.write_text("keep")
        fence = {"export_id": "synthetic-export", "state": "invalidated"}
        receipt = RETIRE.retire(self.bundle, fence)
        self.assertFalse(receipt["unlearning"])
        self.assertTrue(unrelated.exists())
        self.assertFalse((self.bundle / "training.jsonl").exists())
        self.assertEqual(RETIRE.retire(self.bundle, fence), receipt)
        with self.assertRaises(ValueError):
            tools.load_bundle(self.bundle)

    def test_interrupted_cleanup_resumes_from_marker_and_mismatched_fences_refuse(self):
        with self.assertRaises(ValueError):
            RETIRE.retire(self.bundle, {"export_id": "foreign", "state": "invalidated"})
        original = Path.unlink
        calls = 0
        def interrupt(path, *args, **kwargs):
            nonlocal calls
            calls += 1
            if calls == 2:
                raise OSError("synthetic interruption")
            return original(path, *args, **kwargs)
        with patch.object(Path, "unlink", interrupt), self.assertRaises(OSError):
            RETIRE.retire(self.bundle, {"export_id": "synthetic-export", "state": "invalidated"})
        self.assertTrue((self.bundle / "retired.json").exists())
        receipt = RETIRE.retire(self.bundle, {"export_id": "synthetic-export", "state": "invalidated"})
        self.assertEqual(receipt["deleted_files"], 2)

    def test_symlinks_and_changed_owned_files_do_not_delete_outside_the_bundle(self):
        target = self.root / "external.txt"
        target.write_text("keep")
        (self.bundle / "training.jsonl").unlink()
        (self.bundle / "training.jsonl").symlink_to(target)
        with self.assertRaises(ValueError):
            RETIRE.retire(self.bundle, {"export_id": "synthetic-export", "state": "invalidated"})
        self.assertEqual(target.read_text(), "keep")
        with self.assertRaises(ValueError):
            tools.load_bundle(self.bundle)


if __name__ == "__main__":
    unittest.main()
