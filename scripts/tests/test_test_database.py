"""Exercise the real bootstrap CLI with a fake Docker daemon client."""
import json
import os
from pathlib import Path
import subprocess
import sys
import socket
import tempfile
import threading
import unittest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/dev/with-test-database.py"


class DatabaseBootstrapTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.original = self.root / "owner-docker"
        self.original.mkdir()
        self.original_config = '{"credsStore":"desktop.exe","auths":{"private":"sentinel"}}'
        (self.original / "config.json").write_text(self.original_config)
        self.log = self.root / "calls.jsonl"
        fake = self.root / "docker"
        fake.write_text('''#!/usr/bin/env python3
import json, os, pathlib, sys, time
config = pathlib.Path(os.environ["DOCKER_CONFIG"])
entry = {"argv": sys.argv[1:], "config_path": str(config),
         "config": json.loads((config / "config.json").read_text()),
         "private": config.stat().st_mode & 0o777 == 0o700,
         "host": os.environ.get("DOCKER_HOST"),
         "context": os.environ.get("DOCKER_CONTEXT"),
         "tls": os.environ.get("DOCKER_TLS_VERIFY"),
         "cert": os.environ.get("DOCKER_CERT_PATH")}
with open(os.environ["FAKE_DOCKER_LOG"], "a") as log:
    log.write(json.dumps(entry) + "\\n")
op = sys.argv[1]
if op == "pull":
    sys.exit(int(os.environ.get("FAKE_PULL_RESULT", "0")))
if op == "ps":
    print("abc123abc123")
elif op == "inspect" and "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}" in sys.argv:
    print(os.environ["FAKE_CONTAINER_IP"])
elif op == "inspect":
    print(os.environ["FAKE_CONTAINER_LABELS"])
if op == "run":
    print("synthetic-container-id")
elif op == "port":
    print("127.0.0.1:" + os.environ.get("FAKE_PORT", "15432"))
elif op == "exec" and "df" in sys.argv:
    if not os.environ.get("FAKE_SCRATCH_USE"):
        sys.exit(1)
    print("       Used   1B-blocks\\n" + os.environ["FAKE_SCRATCH_USE"])
elif op == "exec" and "psql" in sys.argv:
    sys.stdin.buffer.read()
    sys.exit(int(os.environ.get("FAKE_SETUP_RESULT", "0")))
elif op == "rm":
    time.sleep(float(os.environ.get("FAKE_CLEANUP_DELAY", "0")))
    sys.exit(int(os.environ.get("FAKE_CLEANUP_RESULT", "0")))
''')
        fake.chmod(0o755)
        self.env = {**os.environ, "PATH": str(self.root) + os.pathsep + os.environ["PATH"],
                    "DOCKER_CONFIG": str(self.original), "DOCKER_CONTEXT": "production",
                    "DOCKER_HOST": "tcp://remote.invalid:2376", "DOCKER_TLS_VERIFY": "1",
                    "DOCKER_CERT_PATH": "/private", "FAKE_DOCKER_LOG": str(self.log),
                    "REMOTE_SESSION_TEST_DATABASE_URL": "forbidden-inherited-database"}
        self.env.pop("GITHUB_ACTIONS", None)
        self.env.pop("TRICKTIC_TEST_DATABASE_HOST", None)  # set by the clean-container runner
        self.env.pop("TRICKTIC_TEST_TMPFS_SIZE", None)  # sized explicitly per test
        self.env.pop("TRICKTIC_TEST_STORE", None)

    def run_bootstrap(self, *args, timeout=15):
        result = subprocess.run([sys.executable, str(SCRIPT), *args], env=self.env,
                                text=True, capture_output=True, timeout=timeout)
        entries = [json.loads(line) for line in self.log.read_text().splitlines()] if self.log.exists() else []
        for entry in entries:
            self.assertEqual(entry["config"], {"auths": {}})
            self.assertTrue(entry["private"])
            self.assertEqual(entry["host"], "unix:///var/run/docker.sock")
            self.assertIsNone(entry["context"])
            self.assertIsNone(entry["tls"])
            self.assertIsNone(entry["cert"])
            self.assertFalse(Path(entry["config_path"]).exists())
        self.assertEqual((self.original / "config.json").read_text(), self.original_config)
        self.assertNotIn("sentinel", result.stdout + result.stderr)
        self.assertNotIn("forbidden-inherited-database", result.stdout + result.stderr)
        return result, entries

    def test_public_pull_never_invokes_owner_credentials_or_context(self):
        result, entries = self.run_bootstrap("--prepare-image")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(entries[0]["argv"], ["pull", "pgvector/pgvector:0.8.3-pg18-trixie"])

    def test_pull_failure_is_not_a_success_and_config_is_removed(self):
        self.env["FAKE_PULL_RESULT"] = "23"
        result, _ = self.run_bootstrap("--prepare-image")
        self.assertEqual(result.returncode, 23)

    def test_failed_command_preserves_failure_and_removes_only_its_container(self):
        result, entries = self.run_bootstrap("--", sys.executable, "-c",
            "import os,sys; assert os.environ['REMOTE_SESSION_TEST_DATABASE_URL'].startswith('postgres://memory_test:'); sys.exit(19)")
        self.assertEqual(result.returncode, 19, result.stderr)
        create = next(entry["argv"] for entry in entries if entry["argv"][0] == "run")
        name = create[create.index("--name") + 1]
        self.assertTrue(name.startswith("tricktic-mem-test-"))
        self.assertEqual(create[create.index("--publish") + 1], "127.0.0.1::5432")
        self.assertEqual(create[create.index("--memory") + 1], "6g")
        self.assertEqual(create[create.index("--memory-swap") + 1], "6g")
        self.assertEqual(create[create.index("--cpus") + 1], "2")
        removed = [entry["argv"] for entry in entries if entry["argv"][0] == "rm"]
        self.assertEqual(removed, [["rm", "--force", "--volumes", name]])

    def test_larger_scratch_store_raises_the_memory_that_must_hold_it(self):
        # EX-244: tmpfs pages are charged to the container; a rehearsal sized
        # from a larger backup must not trade disk-full for an OOM kill.
        self.env["TRICKTIC_TEST_TMPFS_SIZE"] = "9g"
        result, entries = self.run_bootstrap("--", sys.executable, "-c", "pass")
        self.assertEqual(result.returncode, 0, result.stderr)
        create = next(entry["argv"] for entry in entries if entry["argv"][0] == "run")
        self.assertEqual(create[create.index("--tmpfs") + 1], "/var/lib/postgresql:rw,size=9g")
        self.assertEqual(create[create.index("--memory") + 1], "11g")
        self.assertEqual(create[create.index("--memory-swap") + 1], "11g")

    def test_the_store_is_on_the_disk_only_when_asked_and_goes_with_its_container(self):
        for place, in_memory in ((None, True), ("memory", True), ("disk", False)):
            if place:
                self.env["TRICKTIC_TEST_STORE"] = place
            result, entries = self.run_bootstrap("--", sys.executable, "-c", "pass")
            self.assertEqual(result.returncode, 0, result.stderr)
            create = [entry["argv"] for entry in entries if entry["argv"][0] == "run"][-1]
            self.assertEqual("--tmpfs" in create, in_memory)
            self.assertFalse({"--volume", "-v", "--mount"} & set(create))
            self.assertEqual(entries[-1]["argv"][:3], ["rm", "--force", "--volumes"])
        self.env["TRICKTIC_TEST_STORE"] = "disk"
        with_budget = self.run_bootstrap("--scratch-budget", "50", "--", sys.executable, "-c", "pass")[0]
        self.assertNotEqual(with_budget.returncode, 0)
        self.assertIn("--scratch-budget", with_budget.stderr)
        self.env["TRICKTIC_TEST_STORE"] = "/home"
        self.assertNotEqual(self.run_bootstrap("--", sys.executable, "-c", "pass")[0].returncode, 0)

    def test_statement_counters_load_only_when_asked(self):
        counters = "shared_preload_libraries=pg_stat_statements"
        for asked in (None, "1"):
            if asked:
                self.env["TRICKTIC_TEST_STATEMENTS"] = asked
            result, entries = self.run_bootstrap("--", sys.executable, "-c", "pass")
            self.assertEqual(result.returncode, 0, result.stderr)
            create = [entry["argv"] for entry in entries if entry["argv"][0] == "run"][-1]
            self.assertEqual(counters in create, bool(asked))

    def test_malformed_scratch_store_size_creates_no_container(self):
        self.env["TRICKTIC_TEST_TMPFS_SIZE"] = "9g; rm"
        result, entries = self.run_bootstrap("--", sys.executable, "-c", "pass")
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(any(entry["argv"][0] == "run" for entry in entries))

    def test_database_host_defaults_to_loopback_and_a_named_host_is_relayed(self):
        show = [sys.executable, "-c", "import os; print(os.environ['TRICKTIC_MEMORY_DATABASE_URL'].split('@')[1])"]
        result, _ = self.run_bootstrap("--", *show)
        self.assertEqual(result.stdout.strip(), "127.0.0.1:15432/memory_test", result.stderr)
        # A named host is reached through a loopback relay, so the URL stays loopback.
        server = socket.create_server(("localhost", 0))
        self.addCleanup(server.close)
        def echo():
            connection, _ = server.accept()
            with connection:
                connection.sendall(connection.recv(64).upper())
        threading.Thread(target=echo, daemon=True).start()
        self.log.unlink()
        self.env.update(TRICKTIC_TEST_DATABASE_HOST="localhost", FAKE_PORT=str(server.getsockname()[1]))
        talk = ("import os, socket; address = os.environ['TRICKTIC_MEMORY_DATABASE_URL'].split('@')[1].split('/')[0]; "
                "host, port = address.split(':'); s = socket.create_connection((host, int(port)), timeout=5); "
                "s.sendall(b'ping'); print(host, s.recv(64).decode())")
        result, _ = self.run_bootstrap("--", sys.executable, "-c", talk)
        self.assertEqual(result.stdout.strip(), "127.0.0.1 PING", result.stderr)

    def test_container_route_relays_loopback_to_the_database_containers_address(self):
        try:
            server = socket.create_server(("127.0.0.3", 5432))
        except OSError:
            self.skipTest("127.0.0.3:5432 is not free here")
        self.addCleanup(server.close)
        def echo():
            connection, _ = server.accept()
            with connection:
                connection.sendall(connection.recv(64).upper())
        threading.Thread(target=echo, daemon=True).start()
        self.env.update(TRICKTIC_TEST_DATABASE_HOST="container", FAKE_CONTAINER_IP="127.0.0.3")
        talk = ("import os, socket; address = os.environ['TRICKTIC_MEMORY_DATABASE_URL'].split('@')[1].split('/')[0]; "
                "host, port = address.split(':'); s = socket.create_connection((host, int(port)), timeout=5); "
                "s.sendall(b'pong'); print(host, s.recv(64).decode())")
        result, _ = self.run_bootstrap("--", sys.executable, "-c", talk)
        self.assertEqual(result.stdout.strip(), "127.0.0.1 PONG", result.stderr)

    def test_a_malformed_database_host_is_refused_and_cleaned_up(self):
        self.env["TRICKTIC_TEST_DATABASE_HOST"] = "evil@host/x"
        result, entries = self.run_bootstrap("--", sys.executable, "-c", "raise SystemExit(0)")
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue(any(entry["argv"][0] == "rm" for entry in entries))

    def test_partial_database_setup_failure_cleans_up(self):
        self.env["FAKE_SETUP_RESULT"] = "7"
        result, entries = self.run_bootstrap("--", sys.executable, "-c", "raise AssertionError('must not run')")
        self.assertEqual(result.returncode, 1)
        self.assertIn("details suppressed", result.stderr)
        self.assertEqual(entries[-1]["argv"][0], "rm")

    def test_rehearsal_setup_failure_has_safe_protocol(self):
        self.env["FAKE_SETUP_RESULT"] = "7"
        result, entries = self.run_bootstrap("--rehearsal-diagnostics", "--", sys.executable, "-c", "pass")
        self.assertEqual(result.returncode, 1)
        prefix = "MEMORY_REHEARSAL_FAILURE "
        self.assertTrue(result.stderr.startswith(prefix))
        value = json.loads(result.stderr[len(prefix):])
        self.assertEqual(value["step"], "database_setup")
        self.assertEqual(value["reason"], "scratch_database_setup_failed")
        self.assertEqual(entries[-1]["argv"][0], "rm")

    def test_slow_owned_cleanup_completes_before_success(self):
        self.env["FAKE_CLEANUP_DELAY"] = "16"
        result, entries = self.run_bootstrap("--", sys.executable, "-c", "pass", timeout=40)
        self.assertEqual(result.returncode, 0, result.stderr)
        create = next(entry["argv"] for entry in entries if entry["argv"][0] == "run")
        name = create[create.index("--name") + 1]
        removes = [entry["argv"] for entry in entries if entry["argv"][0] == "rm"]
        self.assertEqual(removes, [["rm", "--force", "--volumes", name]])

    def test_cleanup_failure_cannot_report_a_green_command(self):
        self.env["FAKE_CLEANUP_RESULT"] = "9"
        result, entries = self.run_bootstrap("--", sys.executable, "-c", "pass")
        self.assertEqual(result.returncode, 1)
        self.assertIn("cleanup failed", result.stderr)
        removes = [entry["argv"] for entry in entries if entry["argv"][0] == "rm"]
        self.assertEqual(len(removes), 2)
        self.assertEqual(removes[0], removes[1])

    def test_scratch_server_names_its_own_container(self):
        result, entries = self.run_bootstrap("--", sys.executable, "-c", "pass")
        self.assertEqual(result.returncode, 0, result.stderr)
        create = next(entry["argv"] for entry in entries if entry["argv"][0] == "run")
        name = create[create.index("--name") + 1]
        self.assertRegex(name, r"^tricktic-mem-test-[0-9a-f]{16}$")
        self.assertIn("tricktic.scratch_container=" + name, create)
        self.assertFalse(any("df" in entry["argv"] for entry in entries))

    def test_scratch_budget_reports_the_peak_and_passes_within_it(self):
        self.env["FAKE_SCRATCH_USE"] = f"{1024 ** 3} {4 * 1024 ** 3}"
        result, _ = self.run_bootstrap("--scratch-budget", "50", "--", sys.executable, "-c", "pass")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Scratch store peak: 1024 MiB of 4096 MiB (25%); budget 50%.", result.stderr)

    def test_parallel_rust_suite_gets_six_database_cpus(self):
        self.env["FAKE_SCRATCH_USE"] = f"{1024 ** 3} {4 * 1024 ** 3}"
        result, entries = self.run_bootstrap("--scratch-budget", "50", "--", sys.executable, "-c", "pass")
        self.assertEqual(result.returncode, 0, result.stderr)
        create = next(entry["argv"] for entry in entries if entry["argv"][0] == "run")
        self.assertEqual(create[create.index("--cpus") + 1], "6")

    def test_scratch_budget_fails_a_green_command_that_used_too_much(self):
        self.env["FAKE_SCRATCH_USE"] = f"{3 * 1024 ** 3} {4 * 1024 ** 3}"
        result, entries = self.run_bootstrap("--scratch-budget", "50", "--", sys.executable, "-c", "pass")
        self.assertEqual(result.returncode, 1)
        self.assertIn("(75%); budget 50%.", result.stderr)
        self.assertIn("Scratch store budget exceeded", result.stderr)
        self.assertEqual(entries[-1]["argv"][0], "rm")

    def test_scratch_budget_keeps_the_commands_own_failure(self):
        self.env["FAKE_SCRATCH_USE"] = f"{3 * 1024 ** 3} {4 * 1024 ** 3}"
        result, _ = self.run_bootstrap("--scratch-budget", "50", "--", sys.executable, "-c",
                                       "import sys; sys.exit(19)")
        self.assertEqual(result.returncode, 19, result.stderr)

    def test_scratch_budget_fails_when_the_store_was_not_measured(self):
        result, _ = self.run_bootstrap("--scratch-budget", "50", "--", sys.executable, "-c", "pass")
        self.assertEqual(result.returncode, 1)
        self.assertIn("was not measured", result.stderr)

    def test_scratch_budget_must_be_a_percentage(self):
        for value in ("0", "100", "half", "--"):
            result, entries = self.run_bootstrap("--scratch-budget", value, "--", sys.executable, "-c", "pass")
            self.assertEqual(result.returncode, 1)
            self.assertEqual(entries, [])

    def github_job(self):
        self.env.update(GITHUB_ACTIONS="true", GITHUB_REPOSITORY="TrickTicAI/brainory",
                        GITHUB_RUN_ID="1234", GITHUB_RUN_ATTEMPT="2", GITHUB_JOB="validate")
        labels = {"tricktic-memory.purpose": "isolated-test",
                  "tricktic-memory.repository": "trickticai/brainory",
                  "tricktic-memory.run-id": "1234", "tricktic-memory.run-attempt": "2",
                  "tricktic-memory.job": "validate"}
        self.env["FAKE_CONTAINER_LABELS"] = json.dumps(labels)
        return labels

    def test_interrupted_ci_job_cleanup_is_exactly_scoped(self):
        labels = self.github_job()
        result, entries = self.run_bootstrap("--cleanup-ci")
        self.assertEqual(result.returncode, 0, result.stderr)
        for key, value in labels.items():
            self.assertIn(f"label={key}={value}", entries[0]["argv"])
        self.assertEqual(entries[-1]["argv"], ["rm", "--force", "--volumes", "abc123abc123"])

    def test_ci_cleanup_without_identity_never_lists_or_removes_containers(self):
        result, entries = self.run_bootstrap("--cleanup-ci")
        self.assertEqual(result.returncode, 1)
        self.assertEqual(entries, [])

    def test_ci_cleanup_refuses_another_attempt_even_if_listing_is_wrong(self):
        labels = self.github_job()
        labels["tricktic-memory.run-attempt"] = "1"
        self.env["FAKE_CONTAINER_LABELS"] = json.dumps(labels)
        result, entries = self.run_bootstrap("--cleanup-ci")
        self.assertEqual(result.returncode, 1)
        self.assertFalse(any(entry["argv"][0] == "rm" for entry in entries))

    def test_ci_database_carries_cleanup_ownership(self):
        labels = self.github_job()
        result, entries = self.run_bootstrap("--", sys.executable, "-c", "pass")
        self.assertEqual(result.returncode, 0, result.stderr)
        create = next(entry["argv"] for entry in entries if entry["argv"][0] == "run")
        for key, value in labels.items():
            self.assertIn(f"{key}={value}", create)


if __name__ == "__main__":
    unittest.main()
