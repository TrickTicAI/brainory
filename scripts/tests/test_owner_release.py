"""Consumer release integrity and interrupted lifecycle, without host services."""
import importlib.util
import json
import os
from pathlib import Path
import pwd
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import uuid
import shutil

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / 'scripts/ops/release'))
import artifact

spec = importlib.util.spec_from_file_location('owner_install', REPO / 'scripts/ops/release/install.py')
install = importlib.util.module_from_spec(spec)
spec.loader.exec_module(install)


def package(root, commit='a' * 40, extra_migration=False):
    root.mkdir()
    (root / 'bin').mkdir()
    for name in artifact.BINARIES:
        path = root / 'bin' / name
        path.write_text('invented non-executable fixture content\n')
        path.chmod(0o755)
    (root / 'migrations').mkdir()
    (root / 'migrations/001_original.sql').write_text('-- invented schema\n')
    if extra_migration:
        (root / 'migrations/002_next.sql').write_text('-- invented additive update\n')
    deps = {'database_image': 'fixture@sha256:' + 'f' * 64}
    (root / 'dependencies.json').write_text(json.dumps(deps))
    value = dict(format=artifact.FORMAT, platform=artifact.PLATFORM, edition='release', commit=commit,
                 version='v0.1.0' if commit[0] == 'a' else 'v0.2.0', dependencies=deps, files=artifact.inventory(root))
    (root / 'release.json').write_text(json.dumps(value))
    return root


class ArtifactTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = package(Path(self.tmp.name) / 'package')

    def test_all_binaries_migrations_and_permissions_are_bound(self):
        artifact.verify(self.root)
        binary = self.root / 'bin/memory-worker'
        binary.chmod(0o644)
        with self.assertRaisesRegex(artifact.Refused, 'integrity'):
            artifact.verify(self.root)
        binary.chmod(0o755)
        binary.write_text('changed')
        with self.assertRaisesRegex(artifact.Refused, 'integrity'):
            artifact.verify(self.root)

    def test_extra_file_and_symlink_are_not_trusted(self):
        extra = self.root / 'extra'
        extra.write_text('unexpected')
        with self.assertRaisesRegex(artifact.Refused, 'integrity'):
            artifact.verify(self.root)
        extra.unlink()
        extra.symlink_to('/etc/passwd')
        with self.assertRaisesRegex(artifact.Refused, 'link'):
            artifact.verify(self.root)

    def test_personal_edition_is_refused(self):
        path = self.root / 'release.json'
        value = json.loads(path.read_text())
        value['edition'] = 'personal'
        path.write_text(json.dumps(value))
        with self.assertRaisesRegex(artifact.Refused, 'supported'):
            artifact.verify(self.root)

    def test_installer_import_does_not_mutate_the_package(self):
        for name in ('artifact.py', 'install.py'):
            shutil.copyfile(REPO / 'scripts/ops/release' / name, self.root / name)
        before = artifact.inventory(self.root)
        subprocess.run([sys.executable, str(self.root / 'install.py'), '--help'], check=True, capture_output=True)
        self.assertEqual(artifact.inventory(self.root), before)

    def test_paths_cannot_escape(self):
        for name in ('../escape', '/escape', 'a/../../b', 'a\\b', 'a\nb', './file'):
            with self.subTest(name=name), self.assertRaises(artifact.Refused):
                artifact.relative(name)


class PlatformAndSecretsTests(unittest.TestCase):
    def test_release_does_not_require_a_host_cli_or_a_pinned_bundle(self):
        dependencies = json.loads((REPO / 'deploy/release/dependencies.json').read_text())
        self.assertFalse(any(key.startswith('codex_') for key in dependencies))
        self.assertEqual(artifact.BINARIES, ('memory-service', 'memory-worker', 'memory-migrate'))

    def test_platform_matrix_refuses_before_install(self):
        install.platform_check({'ID': 'ubuntu', 'VERSION_ID': '24.04'}, 'x86_64', 'Linux')
        for release, machine, system in (
            ({'ID': 'ubuntu', 'VERSION_ID': '24.04'}, 'aarch64', 'Linux'),
            ({'ID': 'ubuntu', 'VERSION_ID': '22.04'}, 'x86_64', 'Linux'),
            ({'ID': 'debian', 'VERSION_ID': '12'}, 'x86_64', 'Linux'),
            ({}, 'x86_64', 'Darwin'), ({}, 'AMD64', 'Windows'),
        ):
            with self.assertRaisesRegex(artifact.Refused, 'only Ubuntu 24.04 on x86-64'):
                install.platform_check(release, machine, system)

    def test_secrets_survive_repetition_and_unsafe_file_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'custody.key'
            owner = pwd.getpwuid(os.getuid())
            install.once(path, b'a' * 32, owner)
            before = path.stat().st_mtime_ns
            install.once(path, b'b' * 32, owner)
            self.assertEqual(path.read_bytes(), b'a' * 32)
            self.assertEqual(path.stat().st_mtime_ns, before)
            path.chmod(0o644)
            with self.assertRaisesRegex(artifact.Refused, 'unsafe'):
                install.once(path, b'c' * 32, owner)

    def test_private_file_symlink_and_directory_symlink_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            outside = root / 'outside'
            outside.mkdir()
            link = root / 'link'
            link.symlink_to(outside)
            with self.assertRaises(artifact.Refused):
                install.directory(link)
            with self.assertRaises(artifact.Refused):
                install.atomic(link, 'replacement')
            self.assertTrue(outside.is_dir())

    def test_subprocess_failure_never_echoes_secrets(self):
        result = subprocess.CompletedProcess(['psql'], 1, b'private-memory', b'postgres://secret')
        with patch.object(install.subprocess, 'run', return_value=result), self.assertRaises(artifact.Refused) as refused:
            install.run(['psql'])
        self.assertNotIn('secret', str(refused.exception))
        self.assertNotIn('private-memory', str(refused.exception))

    def test_foreign_database_resources_are_refused(self):
        state = {'id': str(uuid.uuid4())}
        for kind, value in (('volume', {'Labels': {install.LABEL: 'someone-else'}}),
                            ('container', {'Config': {'Labels': {install.LABEL: 'someone-else'}}})):
            with self.assertRaisesRegex(artifact.Refused, 'another install'):
                install.owned(value, state, kind)


class LifecycleTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.events = []
        self.active = set()
        for name, leaf in (('STATE', 'state'), ('ROOT', 'opt'), ('CONFIG', 'config'), ('DB_CONFIG', 'db-config'),
                           ('HOME', 'home'), ('UNITS', 'units')):
            p = patch.object(install, name, self.root / leaf)
            p.start()
            self.addCleanup(p.stop)
        install.STATE.mkdir()
        install.UNITS.mkdir()
        control = patch.object(install, 'CONTROL', self.root / 'control')
        control.start()
        self.addCleanup(control.stop)
        methods = dict(fresh_preflight=lambda: None, dependencies=lambda: None,
                       account_and_secrets=self.secrets, database=lambda *args: None,
                       units=self.units, prepare_database=lambda state: None,
                       first_run=self.first_run, ready=lambda: self.events.append('ready'),
                       backup=lambda state: self.events.append('backup'), systemctl=self.systemctl)
        for name, replacement in methods.items():
            p = patch.object(install, name, replacement)
            p.start()
            self.addCleanup(p.stop)
        self.package = package(self.root / 'package')
        self.state = dict(format='tricktic-memory-install/1', id=str(uuid.uuid4()), phase='preparing', current=None)
        self.fail_migration = False

    def secrets(self):
        install.CONFIG.mkdir(exist_ok=True)
        install.DB_CONFIG.mkdir(exist_ok=True)
        for path in (*(install.CONFIG / name for name in ('custody.key', 'database-password', 'providers.json', 'service.env', 'worker.env')),
                     install.DB_CONFIG / 'database.env'):
            if not path.exists():
                path.write_bytes(b'fixture-secret')

    def units(self):
        for name in (*install.SERVICES, install.DB_UNIT):
            (install.UNITS / name).touch(exist_ok=True)

    def first_run(self, release):
        self.events.append('first-run')
        if self.fail_migration:
            raise artifact.Refused('migration fixture failure')
        return b'Fixture first-run completed.\n'

    def systemctl(self, action, *args, **kwargs):
        self.events.append(action)
        if action in ('stop', 'disable'):
            self.active.difference_update(args)
        elif action == 'enable':
            self.active.update(arg for arg in args if not arg.startswith('--'))
        return subprocess.CompletedProcess([], 0, b'', b'')

    def test_reinstall_keeps_secrets_and_does_not_stop_working_services(self):
        self.package.chmod(0o700)
        (self.package / 'bin').chmod(0o700)
        (self.package / 'migrations').chmod(0o700)
        install.install(self.package, self.state)
        self.assertEqual((install.ROOT / 'current').stat().st_mode & 0o777, 0o755)
        for directory in ('bin', 'migrations'):
            installed = install.ROOT / 'current' / directory
            self.assertEqual(installed.stat().st_mode & 0o777, 0o755)
            installed.chmod(0o700)  # Resume a package copied by an earlier attempt.
        secret = (install.CONFIG / 'custody.key').read_bytes()
        self.events.clear()
        install.install(self.package, self.state)
        self.assertNotIn('stop', self.events)
        self.assertNotIn('backup', self.events)
        self.assertEqual((install.CONFIG / 'custody.key').read_bytes(), secret)
        for directory in ('bin', 'migrations'):
            self.assertEqual((install.ROOT / 'current' / directory).stat().st_mode & 0o777, 0o755)
        self.assertEqual(self.state['phase'], 'ready')

    def test_upgrade_backs_up_before_migration_and_retains_old_release(self):
        install.install(self.package, self.state)
        self.events.clear()
        next_package = package(self.root / 'next', 'b' * 40, extra_migration=True)
        install.install(next_package, self.state)
        self.assertLess(self.events.index('backup'), self.events.index('first-run'))
        self.assertLess(self.events.index('stop'), self.events.index('backup'))
        self.assertEqual(self.state['current'], 'b' * 40)
        self.assertTrue((install.ROOT / 'releases' / ('a' * 40)).is_dir())

    def test_migration_failure_leaves_services_stopped_and_retry_resumes(self):
        install.install(self.package, self.state)
        next_package = package(self.root / 'next', 'b' * 40, extra_migration=True)
        self.fail_migration = True
        with self.assertRaisesRegex(artifact.Refused, 'migration fixture failure'):
            install.install(next_package, self.state)
        self.assertEqual(self.state['phase'], 'migrating')
        self.assertEqual(self.state['current'], 'a' * 40)
        self.assertFalse(set(install.SERVICES) & self.active)
        self.fail_migration = False
        install.install(next_package, self.state)
        self.assertEqual(self.state['phase'], 'ready')
        self.assertTrue(set(install.SERVICES) <= self.active)

    def test_removed_migration_refused_before_stopping_services(self):
        newer = package(self.root / 'next', 'b' * 40, extra_migration=True)
        install.install(newer, self.state)
        self.events.clear()
        with self.assertRaisesRegex(artifact.Refused, 'schema migration'):
            install.install(self.package, self.state)
        self.assertNotIn('stop', self.events)

    def test_missing_custody_key_is_not_regenerated(self):
        install.install(self.package, self.state)
        key = install.CONFIG / 'custody.key'
        key.unlink()
        with self.assertRaisesRegex(artifact.Refused, 'no secrets were replaced'):
            install.install(self.package, self.state)
        self.assertFalse(key.exists())

    def test_uninstall_retains_data_and_secrets_and_reinstall_restores_services(self):
        install.install(self.package, self.state)
        with patch.object(install, 'inspect', return_value=None):
            install.uninstall(self.state)
        self.assertEqual(self.state['phase'], 'uninstalled')
        self.assertTrue((install.CONFIG / 'custody.key').exists())
        self.assertTrue((install.ROOT / 'current').exists())
        self.assertFalse(any((install.UNITS / name).exists() for name in install.SERVICES))
        install.install(self.package, self.state)
        self.assertEqual(self.state['phase'], 'ready')


if __name__ == '__main__':
    unittest.main()
