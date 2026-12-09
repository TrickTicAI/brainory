import json
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts/ops/public"))
import licenses  # noqa: E402

POLICY = json.loads(licenses.POLICY.read_text())
ALLOWED = set(POLICY["allowed"])


class Expressions(unittest.TestCase):
    def test_choices_and_combinations(self):
        cases = {
            "MIT": True,
            "MIT OR Apache-2.0": True,
            "MIT/Apache-2.0": True,
            "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT": True,
            "(MIT OR Apache-2.0) AND Unicode-3.0": True,
            "MIT OR Apache-2.0 OR LGPL-2.1-or-later": True,
            "MIT AND BSD-3-Clause": True,
            "GPL-3.0-only": False,
            "MIT AND GPL-2.0-only": False,
            "AGPL-3.0-or-later OR SSPL-1.0": False,
            "(GPL-2.0-only OR LGPL-2.1-only) AND MIT": False,
            "": False,
        }
        for expression, expected in cases.items():
            with self.subTest(expression=expression):
                self.assertIs(licenses.satisfiable(expression, ALLOWED), expected)

    def test_malformed_expressions_are_errors(self):
        for expression in ("(MIT OR Apache-2.0", "MIT OR", "MIT Apache-2.0"):
            with self.subTest(expression=expression), self.assertRaises(ValueError):
                licenses.satisfiable(expression, ALLOWED)


class Policy(unittest.TestCase):
    def test_copyleft_is_refused_for_shipped_code_and_build_only_needs_its_own_list(self):
        packages = [
            {"name": "ok", "version": "1", "license": "MIT", "use": "build or runtime"},
            {"name": "gpl", "version": "1", "license": "GPL-3.0-only", "use": "build or runtime"},
            {"name": "mpl-tool", "version": "1", "license": "MPL-2.0", "use": "build only"},
            {"name": "mpl-shipped", "version": "1", "license": "MPL-2.0", "use": "shipped"},
            {"name": "unknown", "version": "1", "license": "", "use": "shipped"},
        ]
        refused = {p["name"] for p in licenses.judge(packages, POLICY)}
        self.assertEqual(refused, {"gpl", "mpl-shipped", "unknown"})

    def test_settings_lock_marks_build_tools(self):
        with tempfile.TemporaryDirectory() as root:
            lock = Path(root, licenses.SETTINGS_LOCK)
            lock.parent.mkdir(parents=True)
            lock.write_text(json.dumps({"packages": {
                "": {"name": "site", "license": "Apache-2.0"},
                "node_modules/react": {"version": "19.0.0", "license": "MIT"},
                "node_modules/@scope/tool": {"version": "1.0.0", "license": "MPL-2.0", "dev": True},
            }}))
            found = {p["name"]: p for p in licenses.npm_packages(root)}
        self.assertEqual(set(found), {"react", "@scope/tool"})
        self.assertEqual(found["react"]["use"], "shipped")
        self.assertEqual(found["@scope/tool"]["use"], "build only")

    def test_report_refuses_a_disallowed_dependency(self):
        with tempfile.TemporaryDirectory() as root:
            lock = Path(root, licenses.SETTINGS_LOCK)
            lock.parent.mkdir(parents=True)
            lock.write_text(json.dumps({"packages": {"node_modules/bad": {"version": "1.0.0", "license": "GPL-3.0-only"}}}))
            original = licenses.rust_packages
            licenses.rust_packages = lambda root, offline=False: []
            try:
                with self.assertRaises(licenses.Disallowed) as refused:
                    licenses.report(root)
            finally:
                licenses.rust_packages = original
        self.assertIn("bad 1.0.0", str(refused.exception))


if __name__ == "__main__":
    unittest.main()
