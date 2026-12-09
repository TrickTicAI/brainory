#!/usr/bin/env python3
"""Third-party license report for Brainory, generated from Cargo.lock
(through cargo metadata) and the settings site's package-lock.json.

Fails when a dependency's SPDX expression cannot be satisfied with the
licenses in license-policy.json, so nothing incompatible with Apache-2.0
reaches a build."""
import argparse
import json
from pathlib import Path
import re
import subprocess
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
POLICY = HERE / "license-policy.json"
SETTINGS_LOCK = "apps/settings/package-lock.json"


class Disallowed(Exception):
    pass


def tokens(expression):
    # Old Cargo manifests write "MIT/Apache-2.0" for "MIT OR Apache-2.0".
    return re.findall(r"\(|\)|[^\s()]+", expression.replace("/", " OR "))


def satisfiable(expression, allowed):
    """True when some choice in the SPDX expression uses only allowed licenses."""
    if not expression or not expression.strip():
        return False
    items, position = tokens(expression), 0

    def peek():
        return items[position] if position < len(items) else None

    def take():
        nonlocal position
        position += 1
        return items[position - 1]

    def leaf():
        if peek() == "(":
            take()
            value = either()
            if take() != ")":
                raise ValueError(f"unbalanced license expression: {expression}")
            return value
        name = take()
        if peek() == "WITH":
            take()
            name = f"{name} WITH {take()}"
        return name in allowed

    def both():
        value = leaf()
        while peek() == "AND":
            take()
            value = leaf() and value
        return value

    def either():
        value = both()
        while peek() == "OR":
            take()
            value = both() or value
        return value

    try:
        result = either()
    except IndexError:
        raise ValueError(f"incomplete license expression: {expression}") from None
    if peek() is not None:
        raise ValueError(f"unexpected token in license expression: {expression}")
    return result


def rust_packages(root, offline=False):
    command = ["cargo", "metadata", "--locked", "--format-version", "1"]
    if offline:
        command.append("--offline")
    metadata = json.loads(subprocess.check_output(command, cwd=root))
    members = set(metadata["workspace_members"])
    return sorted(
        ({"name": p["name"], "version": p["version"], "license": p.get("license") or "", "use": "build or runtime"}
         for p in metadata["packages"] if p["id"] not in members and p.get("source")),
        key=lambda p: (p["name"], p["version"]))


def npm_packages(root):
    lock = json.loads((Path(root) / SETTINGS_LOCK).read_text())
    found = []
    for key, entry in lock.get("packages", {}).items():
        if not key:
            continue
        name = entry.get("name") or key.rsplit("node_modules/", 1)[-1]
        found.append({"name": name, "version": entry.get("version", ""), "license": entry.get("license") or "",
                      "use": "build only" if entry.get("dev") else "shipped"})
    return sorted(found, key=lambda p: (p["name"], p["version"]))


def judge(packages, policy):
    allowed = set(policy["allowed"])
    build_only = allowed | set(policy.get("allowed_build_only", []))
    refused = []
    for package in packages:
        license = policy.get("overrides", {}).get(f"{package['name']}@{package['version']}", package["license"])
        package["license"] = license
        if not satisfiable(license, build_only if package["use"] == "build only" else allowed):
            refused.append(package)
    return refused


def table(packages):
    rows = ["| Package | Version | License | Use |", "| --- | --- | --- | --- |"]
    rows += [f"| {p['name']} | {p['version']} | {p['license'] or 'unknown'} | {p['use']} |" for p in packages]
    return "\n".join(rows)


def report(root, offline=False):
    """The report text; raises Disallowed naming each refused package."""
    policy = json.loads(POLICY.read_text())
    rust, npm = rust_packages(root, offline), npm_packages(root)
    refused = judge(rust, policy) + judge(npm, policy)
    if refused:
        raise Disallowed("; ".join(f"{p['name']} {p['version']} ({p['license'] or 'no license'})" for p in refused))
    return "\n".join([
        "# Third-party licenses",
        "",
        "Brainory is licensed under the Apache License 2.0 (see LICENSE and NOTICE).",
        "It depends on the third-party packages below, each under its own license.",
        "This report is generated from Cargo.lock and apps/settings/package-lock.json",
        "by scripts/ops/public/licenses.py; every license was checked against",
        "scripts/ops/public/license-policy.json.",
        "",
        "Rows marked \"build only\" are tools used to build the settings site; they",
        "are not part of the built site or the release package.",
        "",
        f"## Rust crates ({len(rust)})",
        "",
        table(rust),
        "",
        f"## Settings site packages ({len(npm)})",
        "",
        table(npm),
        "",
    ])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=ROOT, help="repository root (default: this checkout)")
    parser.add_argument("--output", type=Path, help="write the report here")
    parser.add_argument("--check", action="store_true", help="also fail if --output differs from the current report")
    parser.add_argument("--offline", action="store_true", help="use only the local Cargo cache")
    args = parser.parse_args()
    try:
        text = report(args.root.resolve(), args.offline)
    except Disallowed as error:
        print(f"Refused: dependency license not on the allow list: {error}", file=sys.stderr)
        return 1
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"License report failed: {error}", file=sys.stderr)
        return 1
    if args.check and args.output:
        if not args.output.is_file() or args.output.read_text() != text:
            print(f"{args.output} is out of date; regenerate it with scripts/ops/public/licenses.py --output", file=sys.stderr)
            return 1
    elif args.output:
        args.output.write_text(text)
    print("Every dependency license is on the allow list.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
