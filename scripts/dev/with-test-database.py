#!/usr/bin/env python3
"""Run a command against a new disposable pgvector database; never use live URLs."""
import os
import json
from pathlib import Path
import re
import secrets
import socket
import subprocess
import sys
import tempfile
import threading
import time

IMAGE = "pgvector/pgvector:0.8.3-pg18-trixie"
# Removal can outlive 15s on a contended validation host. Never accept an
# unconfirmed cleanup or raise the validation admission/resource limits.
CLEANUP_TIMEOUT = 60



def relay(host, port):
    """Forward a new loopback port to host:port for this process's lifetime."""
    listener = socket.create_server(("127.0.0.1", 0))

    def pump(source, target):
        try:
            while data := source.recv(65536):
                target.sendall(data)
        except OSError:
            pass
        finally:
            for end in (source, target):
                try:
                    end.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass

    def serve():
        while True:
            client, _ = listener.accept()
            try:
                server = socket.create_connection((host, port), timeout=10)
            except OSError:
                client.close()
                continue
            server.settimeout(None)
            for source, target in ((client, server), (server, client)):
                threading.Thread(target=pump, args=(source, target), daemon=True).start()

    threading.Thread(target=serve, daemon=True).start()
    return listener.getsockname()[1]

def ci_labels(env, required=False):
    if env.get("GITHUB_ACTIONS") != "true":
        if required:
            raise RuntimeError("CI cleanup requires an exact GitHub job identity")
        return {}
    repo = env.get("GITHUB_REPOSITORY", "").lower()
    run, attempt, job = (env.get(key, "") for key in
                         ("GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT", "GITHUB_JOB"))
    if (repo != "trickticai/brainory" or not re.fullmatch(r"[1-9][0-9]*", run)
            or not re.fullmatch(r"[1-9][0-9]*", attempt)
            or not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_-]*", job)):
        raise RuntimeError("CI cleanup requires a complete TrickTic Memory run/attempt/job identity")
    return {"tricktic-memory.repository": repo, "tricktic-memory.run-id": run,
            "tricktic-memory.run-attempt": attempt, "tricktic-memory.job": job}


def cleanup_ci(env):
    labels = {"tricktic-memory.purpose": "isolated-test", **ci_labels(env, required=True)}
    filters = [part for key, value in labels.items() for part in ("--filter", f"label={key}={value}")]
    ids = quiet(["docker", "ps", "--all", "--quiet", *filters], env=env, timeout=15).decode().split()
    for container in ids:
        if not re.fullmatch(r"[0-9a-f]{12,64}", container):
            raise RuntimeError("invalid container identity in CI cleanup")
        observed = json.loads(quiet(["docker", "inspect", "--format", "{{json .Config.Labels}}",
                                     container], env=env, timeout=15))
        if not isinstance(observed, dict) or any(observed.get(k) != v for k, v in labels.items()):
            raise RuntimeError("refused CI cleanup of a container owned by another run/attempt/job")
        quiet(["docker", "rm", "--force", "--volumes", container], env=env, timeout=CLEANUP_TIMEOUT)
    print(json.dumps({"ci_scratch_cleanup": "passed", "containers_removed": len(ids)}))
    return 0


def quiet(command, **kwargs):
    result = subprocess.run(command, capture_output=True, **kwargs)
    if result.returncode:
        raise RuntimeError(f"disposable database operation failed ({command[0]} {command[1]}; details suppressed)")
    return result.stdout


class ScratchStore(threading.Thread):
    """Samples how full the scratch store gets while the command runs."""

    def __init__(self, container, env):
        super().__init__(daemon=True)
        self.container, self.env, self.done = container, env, threading.Event()
        self.peak = self.size = 0

    def sample(self):
        try:
            used, size = quiet(["docker", "exec", self.container, "df", "-B1", "--output=used,size",
                                "/var/lib/postgresql"], env=self.env, timeout=10).decode().split()[-2:]
            self.peak, self.size = max(self.peak, int(used)), int(size)
        except (RuntimeError, ValueError, subprocess.SubprocessError):
            pass  # one missed sample; an unmeasured run fails below

    def run(self):
        while not self.done.is_set():
            self.sample()
            self.done.wait(1)
        self.sample()

    def within(self, budget):
        self.done.set()
        self.join(timeout=15)
        if not self.size:
            print("Scratch store use was not measured.", file=sys.stderr)
            return False
        mib, used = 1024 * 1024, self.peak * 100 / self.size
        print(f"Scratch store peak: {self.peak // mib} MiB of {self.size // mib} MiB "
              f"({used:.0f}%); budget {budget}%.", file=sys.stderr)
        if used > budget:
            print("Scratch store budget exceeded: the database tests need more of the store than "
                  "the gate allows; see docs/ops/ci-validation.md.", file=sys.stderr)
        return used <= budget


def main():
    command = sys.argv[1:]
    budget = None
    if command[:1] == ["--scratch-budget"]:
        if not re.fullmatch(r"[1-9][0-9]?", "".join(command[1:2])):
            raise RuntimeError("--scratch-budget takes a whole percentage from 1 to 99")
        budget, command = int(command[1]), command[2:]
        if os.environ.get("TRICKTIC_TEST_STORE") == "disk":
            raise RuntimeError("--scratch-budget measures the store in memory; it says nothing about the disk")
    if command[:1] == ["--"]:
        command = command[1:]
    if not command:
        raise RuntimeError("usage: with-test-database.py --prepare-image | --cleanup-ci | "
                           "[--scratch-budget PERCENT] -- COMMAND [ARG ...]")
    # Public test images must not inherit Desktop's Windows credential helper
    # (unexecutable in a WSL runner), private auth, or a remote Docker context.
    # Never rewrite the owner's Docker configuration or select a live database.
    with tempfile.TemporaryDirectory(prefix="tricktic-mem-docker-") as config:
        (Path(config) / "config.json").write_text('{"auths": {}}\n')
        env = os.environ.copy()
        for key in ("DOCKER_CONTEXT", "DOCKER_TLS_VERIFY", "DOCKER_CERT_PATH"):
            env.pop(key, None)
        env.update(DOCKER_CONFIG=config, DOCKER_HOST="unix:///var/run/docker.sock")
        if command == ["--prepare-image"]:
            return subprocess.run(["docker", "pull", IMAGE], env=env, timeout=300).returncode
        if command == ["--cleanup-ci"]:
            return cleanup_ci(env)
        return run_with_database(command, env, budget)


def scratch_size(env):
    """Data-directory tmpfs and the container memory that must also hold it.

    tmpfs pages are charged to the container's memory cgroup, so a larger store
    (deployment rehearsal sizes it from the backup) raises the limit with it.
    Defaults stay 4g/6g for the test suites."""
    store = env.get("TRICKTIC_TEST_TMPFS_SIZE", "4g")
    match = re.fullmatch(r"([1-9][0-9]?)g", store)
    if not match:
        raise RuntimeError("TRICKTIC_TEST_TMPFS_SIZE takes whole gibibytes, for example 8g")
    return store, f"{max(6, int(match.group(1)) + 2)}g"


def data_directory(env, store):
    """A bounded tmpfs, or for a measurement that is about the disk (EX-295) the image's
    own volume on it, which goes away together with the container."""
    place = env.get("TRICKTIC_TEST_STORE", "memory")
    if place not in ("memory", "disk"):
        raise RuntimeError("TRICKTIC_TEST_STORE takes memory or disk")
    return [] if place == "disk" else ["--tmpfs", "/var/lib/postgresql:rw,size=" + store]


def statement_counters(env):
    """Opt-in for the speed measurement (EX-294): PostgreSQL's own counters per
    statement. They need a start option, so a running container cannot add them."""
    if env.get("TRICKTIC_TEST_STATEMENTS") != "1":
        return []
    return ["-c", "shared_preload_libraries=pg_stat_statements", "-c", "pg_stat_statements.max=10000"]


def run_with_database(command, env, budget=None):
    name = "tricktic-mem-test-" + secrets.token_hex(8)
    store, memory = scratch_size(env)
    labels = [part for key, value in ci_labels(env).items() for part in ("--label", f"{key}={value}")]
    env["POSTGRES_PASSWORD"] = secrets.token_hex(32)
    password = secrets.token_hex(32)
    created = False
    watchdog = None
    try:
        quiet(["docker", "run", "--detach", "--name", name,
               "--label", "tricktic-memory.purpose=isolated-test",
               *labels,
               "--memory", memory, "--memory-swap", memory, "--cpus", "6" if budget is not None else "2",
               "--publish", "127.0.0.1::5432", *data_directory(env, store), "--env", "POSTGRES_PASSWORD",
               # The data directory is a bounded tmpfs: keep only the WAL a
               # disposable database needs, so the suite has headroom in it.
               IMAGE, "postgres", "-c", "max_connections=256", "-c", "wal_level=minimal",
               "-c", "max_wal_senders=0", "-c", "max_wal_size=256MB", "-c", "min_wal_size=32MB",
               # The server names its own container: test cleanup drops scratch
               # databases only where this matches, which no live server does.
               "-c", "tricktic.scratch_container=" + name, *statement_counters(env)], env=env)
        created = True
        # If our owner dies, EOF removes only this invocation's scratch container.
        watchdog = subprocess.Popen([sys.executable, "-c",
            "import subprocess,sys; name=sys.argv[1]; "
            "data=sys.stdin.buffer.read(); "
            "subprocess.run(['docker','rm','--force','--volumes',name],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,timeout=int(sys.argv[2])) if not data else None",
            name, str(CLEANUP_TIMEOUT)], stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL, start_new_session=True, env=env)
        for attempt in range(60):
            check = subprocess.run(["docker", "exec", name, "pg_isready", "-h", "127.0.0.1", "-U", "postgres"],
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
            if check.returncode == 0:
                break
            if attempt == 59:
                raise RuntimeError("disposable database did not become ready")
            time.sleep(0.5)
        # Extension is installed into template1 so creator-only test databases
        # inherit it. The test role cannot administer roles or bypass RLS.
        statement = ("CREATE EXTENSION IF NOT EXISTS vector; CREATE EXTENSION IF NOT EXISTS pgcrypto; "
                     f"CREATE ROLE memory_test LOGIN CREATEDB NOSUPERUSER NOCREATEROLE NOREPLICATION NOBYPASSRLS PASSWORD '{password}';")
        quiet(["docker", "exec", "-i", name, "psql", "-X", "-q", "-U", "postgres",
               "-d", "template1", "-v", "ON_ERROR_STOP=1"], input=statement.encode(), env=env)
        quiet(["docker", "exec", "-i", name, "psql", "-X", "-q", "-U", "postgres",
               "-v", "ON_ERROR_STOP=1"], input=b"CREATE DATABASE memory_test OWNER memory_test;", env=env)
        port = quiet(["docker", "port", name, "5432/tcp"], env=env).decode().strip().rsplit(":", 1)[1]
        # The port is published on loopback. A command in a host-network container
        # on Docker Desktop cannot reach that; "container" relays loopback to the
        # database container's own address, a host name to the published port.
        # Either way the tests see the loopback address they accept as disposable.
        host = os.environ.get("TRICKTIC_TEST_DATABASE_HOST", "127.0.0.1")
        if not re.fullmatch(r"[A-Za-z0-9.-]+", host):
            raise RuntimeError("TRICKTIC_TEST_DATABASE_HOST must be a host name or address")
        if host == "container":
            address = quiet(["docker", "inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}",
                             name], env=env).decode().strip()
            port = relay(address, 5432)
        elif host != "127.0.0.1":
            port = relay(host, int(port))
        url = f"postgres://memory_test:{password}@127.0.0.1:{port}/memory_test"
        for key in list(env):
            if "DATABASE_URL" in key or key.startswith("PG"):
                env.pop(key, None)
        env.pop("POSTGRES_PASSWORD", None)
        for key in ("METRIX_INTERNAL_EXECUTION", "REMOTE_SESSION_INTERNAL_EXECUTION", "METRIX_MEMORY_INTERNAL"):
            env.pop(key, None)
        env.update(REMOTE_SESSION_TEST_DATABASE_URL=url, REMOTE_SESSION_REQUIRE_DB_TESTS="1",
                   TRICKTIC_MEMORY_DATABASE_URL=url, TRICKTIC_MEMORY_MODE="owned-fixture",
                   REMOTE_SESSION_MEMORY_DATABASE_URL=url, REMOTE_SESSION_MEMORY_WORKER_MODE="owned-fixture",
                   TRICKTIC_TEST_CONTAINER=name)
        if budget is None:
            return subprocess.run(command, env=env).returncode
        store = ScratchStore(name, env)
        store.start()
        try:
            result = subprocess.run(command, env=env).returncode
        finally:
            fits = store.within(budget)
        return result or (0 if fits else 1)
    finally:
        cleanup_ok = not created
        try:
            if created:
                result = subprocess.run(["docker", "rm", "--force", "--volumes", name],
                                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                        env=env, timeout=CLEANUP_TIMEOUT)
                cleanup_ok = result.returncode == 0
        finally:
            if watchdog:
                if cleanup_ok:
                    watchdog.stdin.write(b"done")
                watchdog.stdin.close()
                watchdog.wait(timeout=CLEANUP_TIMEOUT + 5)
        if not cleanup_ok:
            raise RuntimeError("disposable container cleanup failed; watchdog retry requested")


if __name__ == "__main__":
    diagnostics = sys.argv[1:2] == ['--rehearsal-diagnostics']
    if diagnostics:
        del sys.argv[1]
    try:
        sys.exit(main())
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        if diagnostics:
            cleanup = isinstance(error, RuntimeError) and str(error).startswith('disposable container cleanup failed')
            value = {'format': 'tricktic-memory-rehearsal-failure/1',
                     'step': 'database_cleanup' if cleanup else 'database_setup',
                     'reason': 'scratch_database_cleanup_failed' if cleanup else 'scratch_database_setup_failed'}
            print('MEMORY_REHEARSAL_FAILURE ' + json.dumps(value, sort_keys=True), file=sys.stderr)
        else:
            print(f"Disposable database failed: {error}", file=sys.stderr)
        sys.exit(1)
