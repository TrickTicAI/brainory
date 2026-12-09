#!/usr/bin/env python3
"""Run Brainory's checks: formatting, lint, build, the Rust tests against
a disposable Postgres with pgvector, the Python client and tooling tests, the
third-party license report and the settings site build.

Needs Rust 1.96 with rustfmt and clippy, Python 3.10+, Node 20.19+ and Docker
(only to start the disposable test database). Nothing here talks to a real
memory service."""
import argparse
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
PY = sys.executable

STEPS = {
    "rust": [
        ["cargo", "fmt", "--all", "--check"],
        ["cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings"],
        ["cargo", "build", "--workspace", "--locked", "--bins"],
        [PY, "scripts/dev/with-test-database.py", "--", "cargo", "test", "--workspace", "--locked",
         "--", "--test-threads=2"],
    ],
    "python": [
        [PY, "-m", "unittest", "discover", "-s", "clients/agent", "-p", "test_*.py"],
        [PY, "-m", "unittest", "discover", "-s", "scripts/tests", "-p", "test_*.py"],
    ],
    "licenses": [
        [PY, "scripts/ops/public/licenses.py", "--output", "THIRD-PARTY-LICENSES.md", "--check"],
    ],
    "settings": [
        ["npm", "ci", "--no-audit", "--no-fund"],
        ["npm", "run", "typecheck"],
        ["npm", "test"],
        ["npm", "run", "build"],
    ],
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("groups", nargs="*", help=f"any of {', '.join(STEPS)} (default: all)")
    groups = parser.parse_args().groups or list(STEPS)
    unknown = [g for g in groups if g not in STEPS]
    if unknown:
        parser.error(f"unknown check group: {', '.join(unknown)}")
    for group in groups:
        cwd = ROOT / "apps/settings" if group == "settings" else ROOT
        for command in STEPS[group]:
            print(f"==> [{group}] {' '.join(Path(command[0]).name if i == 0 else part for i, part in enumerate(command))}",
                  flush=True)
            if subprocess.run(command, cwd=cwd).returncode:
                print(f"Check failed in {group}.", file=sys.stderr)
                return 1
    print(f"All checks passed ({', '.join(groups)}).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
