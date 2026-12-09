#!/usr/bin/env python3
"""Consumer installer rehearsal inside the marked, disposable QEMU guest only."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import pwd
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import urllib.request

WORK = Path('/root/memory-rehearsal')


def run(args, *, data=None, secret=False):
    result = subprocess.run(args, input=data, capture_output=True, timeout=1200)
    if result.returncode:
        # Retain private diagnostics in the disposable guest, not host logs.
        (WORK / 'last-error.log').write_bytes(result.stdout + result.stderr)
        raise RuntimeError(f'{Path(args[0]).name} failed; private diagnostics remain in the disposable guest')
    return result.stdout


def secret_hashes():
    paths = ('custody.key', 'database-password', 'providers.json', 'service.env', 'worker.env')
    return {name: hashlib.sha256((Path('/etc/tricktic-memory') / name).read_bytes()).hexdigest() for name in paths}


def health():
    run(['tricktic-memory', 'status'])
    for unit in ('tricktic-memory', 'tricktic-memory-worker', 'tricktic-memory-release-db'):
        run(['systemctl', 'is-enabled', '--quiet', unit])
        run(['systemctl', 'is-active', '--quiet', unit])


def upgrade_fixture(package, installer):
    """A stopped baseline with one pending real migration, never an older binary claim."""
    sys.dont_write_bytecode = True
    sys.path.insert(0, str(package))
    import artifact
    state_path = Path('/var/lib/tricktic-memory-installer/state.json')
    state = json.loads(state_path.read_text())
    original = state['current']
    baseline_id = hashlib.sha1(b'EX-48 disposable older-schema fixture').hexdigest()
    baseline = Path('/opt/tricktic-memory/releases') / baseline_id
    run(['systemctl', 'stop', 'tricktic-memory', 'tricktic-memory-worker'])
    shutil.copytree(package, baseline)
    baseline.chmod(0o755)
    migration = 'migrations/20261021004700_memory_limit_refusals.sql'
    (baseline / migration).unlink()
    manifest = json.loads((baseline / 'release.json').read_text())
    manifest.update(commit=baseline_id, version='v0.0.0-mem48-schema-fixture', files=artifact.inventory(baseline))
    (baseline / 'release.json').write_text(json.dumps(manifest))
    artifact.verify(baseline)
    # Only the invented rehearsal database is touched. The latest migration
    # creates this empty table and replaces two checks; its real SQL can run
    # again after removing the empty table and its migration ledger entry.
    sql = ['docker', 'exec', '-i', '--user', 'postgres', 'tricktic-memory-release-db',
           'psql', '-X', '-qAt', '-v', 'ON_ERROR_STOP=1', '-U', 'postgres', '-d', 'memory']
    assert run(sql, data=b'SELECT count(*) FROM memory_provider_limit_refusals;').strip() == b'0'
    run(sql, data=b'''BEGIN;
DROP TABLE memory_provider_limit_refusals;
DELETE FROM _sqlx_migrations WHERE version = 20261021004700;
COMMIT;''')
    link = Path('/opt/tricktic-memory/current')
    link.unlink()
    link.symlink_to('releases/' + baseline_id)
    state.update(current=baseline_id, version=manifest['version'])
    state_path.write_text(json.dumps(state))
    hashes = secret_hashes()
    restored = run(installer)
    assert b'A password is already set' in restored
    assert hashes == secret_hashes()
    state = json.loads(state_path.read_text())
    assert state['current'] == original and state['phase'] == 'ready'
    assert run(sql, data=b'SELECT count(*) FROM _sqlx_migrations WHERE version = 20261021004700 AND success;').strip() == b'1'
    assert run(sql, data=b"SELECT to_regclass('memory_provider_limit_refusals') IS NOT NULL;").strip() == b't'
    backup = Path(state['last_backup'])
    assert backup.is_file() and backup.stat().st_mode & 0o777 == 0o600 and backup.stat().st_size > 0
    listing = run(['docker', 'exec', '-i', '--user', 'postgres', 'tricktic-memory-release-db', 'pg_restore', '--list'], data=backup.read_bytes())
    assert b'TABLE DATA public memory_item_versions ' in listing
    health()
    print('PASS: real schema migration from a disposable baseline, private backup, unchanged secrets and password.')


def unpack_package(install_url):
    """Unpack the package for the later phases: the uploaded one, or the same
    archive the public install.sh downloads, checked against its embedded sum."""
    if install_url:
        script = urllib.request.urlopen(install_url, timeout=300).read().decode()
        url = re.search(r"^url='([^']+)'$", script, re.M).group(1)
        expected = re.search(r"^echo '([0-9a-f]{64})  '", script, re.M).group(1)
        with urllib.request.urlopen(url, timeout=600) as response, (WORK / 'package.tar.gz').open('wb') as output:
            shutil.copyfileobj(response, output)
        with (WORK / 'package.tar.gz').open('rb') as stream:
            assert hashlib.file_digest(stream, 'sha256').hexdigest() == expected, 'public package checksum'
    package = WORK / 'package'
    package.mkdir()
    with tarfile.open(WORK / 'package.tar.gz') as archive:
        archive.extractall(package, filter='data')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--phase', choices=('install', 'after-reboot', 'upgrade', 'lifecycle'), required=True)
    parser.add_argument('--install-url', help="install with the README command from this public install.sh address")
    args = parser.parse_args()
    marker = Path('/etc/tricktic-memory-disposable-rehearsal')
    if os.geteuid() != 0 or not marker.is_file() or marker.read_text().strip() != 'EX-48-QEMU-DISPOSABLE':
        raise SystemExit('This driver runs only in the marked disposable rehearsal guest.')
    product = Path('/sys/class/dmi/id/product_name').read_text()
    if product.strip() != 'EX-48-Disposable-Rehearsal':
        raise SystemExit('A disposable QEMU machine is required.')
    os.umask(0o077)
    WORK.mkdir(exist_ok=True)
    package = WORK / 'package'
    installer = ['python3', str(package / 'install.py'), 'install', '--package', str(package)]
    if args.phase == 'install':
        if args.install_url:
            # Exactly the README's command, as a stranger runs it.
            readme = ['sh', '-c', f"curl --proto '=https' --tlsv1.2 -fsSL {shlex.quote(args.install_url)} | sudo sh"]
            first = run(readme)
            unpack_package(args.install_url)
        else:
            unpack_package(None)
            first = run(installer)
        hashes = secret_hashes()
        again = run(readme if args.install_url else installer)
        assert hashes == secret_hashes(), 'repeat changed secrets'
        assert re.search(rb'Setup code: [A-Z2-9-]+', first)
        code = re.search(rb'Setup code: ([A-Z2-9-]+)', again).group(1).decode()
        (WORK / 'browser-state.json').write_text(json.dumps({'setup_code': code}))
        health()
        # Test instrumentation: replace only the downstream CLI provider, never
        # the packaged service or worker. No real account or paid call is used.
        fixture = Path('/var/lib/tricktic-memory/rehearsal-provider')
        fixture.mkdir()
        (fixture / 'control').mkdir()
        for source, name in (('settings_fake_providers.py', 'settings_fake_providers.py'), ('fake-codex.py', 'codex')):
            shutil.copyfile(WORK / source, fixture / name)
        account = pwd.getpwnam('tricktic-memory')
        for path in (fixture, *fixture.rglob('*')):
            os.chown(path, account.pw_uid, account.pw_gid)
            path.chmod(0o700 if path.is_dir() or path.name == 'codex' else 0o600)
        profile_path = Path('/etc/tricktic-memory/providers.json')
        profile = json.loads(profile_path.read_text())
        profile['codex_executable'] = str(fixture / 'codex')
        profile_path.write_text(json.dumps(profile))
        run(['systemctl', 'restart', 'tricktic-memory', 'tricktic-memory-worker'])
        health()
        (WORK / 'secret-hashes.json').write_text(json.dumps(secret_hashes()))
        print('PASS: fresh install, repeat, persistent units and worker heartbeat.')
    elif args.phase == 'after-reboot':
        health()
        assert json.loads((WORK / 'secret-hashes.json').read_text()) == secret_hashes()
        assert b'A password is already set' in run(installer)
        print('PASS: services returned after a real VM reboot; configuration and password survived.')
    elif args.phase == 'upgrade':
        upgrade_fixture(package, installer)
    else:
        run(['tricktic-memory', 'uninstall'])
        run(['tricktic-memory', 'uninstall'])
        assert json.loads((WORK / 'secret-hashes.json').read_text()) == secret_hashes()
        for unit in ('tricktic-memory.service', 'tricktic-memory-worker.service', 'tricktic-memory-release-db.service'):
            assert not (Path('/etc/systemd/system') / unit).exists()
        restored = run(installer)
        assert b'A password is already set' in restored
        health()
        print('PASS: uninstall retained data and private configuration; reinstall restored services.')


if __name__ == '__main__':
    main()
