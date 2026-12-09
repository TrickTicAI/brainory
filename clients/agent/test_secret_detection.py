"""Shared synthetic corpus: write backstop and capture redactor must agree."""
import json
from pathlib import Path
import unittest

from capture.redaction import redact_secret_spans, scan_for_secret


class SecretDetection(unittest.TestCase):
    def test_shared_corpus(self):
        corpus = Path(__file__).parents[2] / "scripts/tests/fixtures/memory-secret-detection.json"
        for case in json.loads(corpus.read_text()):
            with self.subTest(case=case["name"]):
                self.assertEqual(scan_for_secret(case["text"]) is not None, case["secret"])
                redacted, labels = redact_secret_spans(case["text"])
                if case["secret"]:
                    self.assertTrue(labels)
                    self.assertNotEqual(redacted, case["text"])
                    self.assertIsNone(scan_for_secret(redacted))
                    if "value" in case:
                        self.assertNotIn(case["value"], redacted)
                else:
                    self.assertEqual(redacted, case["text"])
                    self.assertEqual(labels, [])
