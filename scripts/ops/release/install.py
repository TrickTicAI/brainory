#!/usr/bin/env python3
"""One owner's install, upgrade and uninstall. Run only on the intended computer."""
import argparse
import fcntl
import json
import os
from pathlib import Path
import platform
import pwd
import secrets
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import time
import urllib.request
import uuid

# Installing must not add unmanifested bytecode to the verified package.
sys.dont_write_bytecode = True
from artifact import Refused, need, verify

STATE = Path('/var/lib/tricktic-memory-installer')
ROOT = Path('/opt/tricktic-memory')
CONFIG = Path('/etc/tricktic-memory')
DB_CONFIG = Path('/etc/tricktic-memory-database')
HOME = Path('/var/lib/tricktic-memory')
UNITS = Path('/etc/systemd/system')
CONTROL = Path('/usr/local/sbin/tricktic-memory')
USER = 'tricktic-memory'
CONTAINER = 'tricktic-memory-release-db'
VOLUME = 'tricktic-memory-release-data'
LABEL = 'com.tricktic.memory.installation'
DB_UNIT = 'tricktic-memory-release-db.service'
SERVICES = ('tricktic-memory.service', 'tricktic-memory-worker.service')
PORTS = (8190, 8191, 8192)
ENV = {'PATH': '/usr/sbin:/usr/bin:/sbin:/bin', 'LANG': 'C.UTF-8'}


def platform_check(release=None, machine=None, system=None):
    release = platform.freedesktop_os_release() if release is None else release
    need((system or platform.system()) == 'Linux' and (machine or platform.machine()) == 'x86_64'
         and release.get('ID') == 'ubuntu' and release.get('VERSION_ID') == '24.04',
         'This release supports only Ubuntu 24.04 on x86-64.')


def run(argv, *, data=None, timeout=180, env=None, user=None, ok=(0,)):
    options = {}
    if user is not None:
        account = pwd.getpwnam(user)
        options.update(user=account.pw_uid, group=account.pw_gid, extra_groups=[], cwd=account.pw_dir)
    try:
        result = subprocess.run(argv, input=data, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                env=env or ENV, timeout=timeout, **options)
    except (OSError, subprocess.TimeoutExpired):
        raise Refused(f'{Path(argv[0]).name} could not complete. Run the install step again after checking the service.') from None
    # Never include subprocess output: database URLs, setup codes and provider keys may occur there.
    need(result.returncode in ok, f'{Path(argv[0]).name} failed. Memory has not been reported ready; run the install step again after checking the service.')
    return result


def docker(*args, **kwargs):
    return run(['/usr/bin/docker', '--host', 'unix:///var/run/docker.sock', *args], **kwargs)


def systemctl(*args, **kwargs):
    return run(['/usr/bin/systemctl', *args], **kwargs)


def atomic(path, content, mode=0o600, owner=None):
    path = Path(path)
    need(not path.is_symlink(), 'An install file was replaced by a link; no file was overwritten.')
    fd, temporary = tempfile.mkstemp(prefix='.pending-', dir=path.parent)
    try:
        with os.fdopen(fd, 'wb') as stream:
            stream.write(content if isinstance(content, bytes) else content.encode())
            stream.flush()
            os.fsync(stream.fileno())
            os.fchmod(stream.fileno(), mode)
            if owner:
                os.fchown(stream.fileno(), owner.pw_uid, owner.pw_gid)
        os.replace(temporary, path)
        descriptor = os.open(path.parent, os.O_DIRECTORY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


def directory(path, mode=0o700, owner=None):
    need(not path.is_symlink(), 'An install directory was replaced by a link.')
    path.mkdir(parents=True, exist_ok=True, mode=mode)
    need(not path.is_symlink() and path.is_dir(), 'An install directory was replaced by a link.')
    path.chmod(mode)
    if owner:
        os.chown(path, owner.pw_uid, owner.pw_gid)


def once(path, content, owner=None):
    if path.exists() or path.is_symlink():
        info = path.lstat()
        need(stat.S_ISREG(info.st_mode) and info.st_mode & 0o077 == 0
             and info.st_uid == (owner.pw_uid if owner else 0),
             'An existing private install file has unsafe ownership or permissions.')
        return
    atomic(path, content, owner=owner)


def save(state):
    atomic(STATE / 'state.json', json.dumps(state, indent=2) + '\n')


def load():
    path = STATE / 'state.json'
    if not path.exists():
        return None
    info = path.lstat()
    need(stat.S_ISREG(info.st_mode) and info.st_uid == 0 and info.st_mode & 0o077 == 0,
         'The install record is not a private root-owned file.')
    state = json.loads(path.read_text())
    need(state.get('format') == 'tricktic-memory-install/1' and str(uuid.UUID(state['id'])) == state['id'],
         'The install record is not recognized.')
    return state


def fresh_preflight():
    for path in (ROOT, CONFIG, DB_CONFIG, HOME, CONTROL, *(UNITS / name for name in (*SERVICES, DB_UNIT))):
        need(not path.exists() and not path.is_symlink(), 'An existing Memory install was found. This installer will not adopt or overwrite it.')
    try:
        pwd.getpwnam(USER)
    except KeyError:
        pass
    else:
        raise Refused('The tricktic-memory system account already exists; this installer will not adopt it.')
    for port in PORTS:
        with socket.socket() as probe:
            try:
                probe.bind(('127.0.0.1', port))
            except OSError:
                raise Refused(f'Port {port} is already in use. Free it before installing Memory.') from None


def dependencies():
    # Install only on the new owner's explicit install command, never on the build host.
    packages = [package for command, package in (('docker', 'docker.io'), ('curl', 'curl'), ('git', 'git'))
                if shutil.which(command, path=ENV['PATH']) is None]
    for package in ('libsqlite3-0', 'ca-certificates'):
        installed = run(['dpkg-query', '-W', '-f=${db:Status-Status}', package], ok=(0, 1))
        if installed.stdout != b'installed':
            packages.append(package)
    if packages:
        print('Installing the packages Memory needs.', flush=True)
        apt_env = dict(ENV, DEBIAN_FRONTEND='noninteractive', NEEDRESTART_MODE='l')
        run(['apt-get', 'update', '-qq'], timeout=600, env=apt_env)
        run(['apt-get', 'install', '-y', '--no-install-recommends', *packages], timeout=900, env=apt_env)
    systemctl('enable', '--now', 'docker.service', timeout=180)
    docker('info', '--format', '{{.ServerVersion}}')


def account_and_secrets():
    try:
        account = pwd.getpwnam(USER)
    except KeyError:
        run(['useradd', '--system', '--user-group', '--home-dir', str(HOME), '--shell', '/usr/sbin/nologin', USER])
        account = pwd.getpwnam(USER)
    need(account.pw_dir == str(HOME) and account.pw_shell == '/usr/sbin/nologin', 'The Memory system account does not match its install record.')
    directory(HOME, owner=account)
    directory(CONFIG, owner=account)
    directory(DB_CONFIG)
    directory(HOME / 'scratch', owner=account)
    directory(HOME / 'tls', owner=account)
    once(CONFIG / 'custody.key', secrets.token_bytes(32), owner=account)
    once(CONFIG / 'database-password', secrets.token_hex(32) + '\n', owner=account)
    once(DB_CONFIG / 'database.env', 'POSTGRES_PASSWORD=' + secrets.token_hex(32) + '\nPOSTGRES_DB=postgres\n')
    once(CONFIG / 'providers.json', json.dumps({
        'contract': 'tricktic.memory.subscription-worker.v1',
        'custody_key': str(CONFIG / 'custody.key'),
        'scratch_directory': str(HOME / 'scratch'),
        'claude_subscription': 'off',
    }, indent=2) + '\n', owner=account)
    password = (CONFIG / 'database-password').read_text().strip()
    need(len(password) == 64 and all(c in '0123456789abcdef' for c in password), 'The saved database password is invalid; it was not replaced.')
    url = f'postgresql://memory:{password}@127.0.0.1:8191/memory'
    service = dict(TRICKTIC_MEMORY_MODE='serving', TRICKTIC_MEMORY_DATABASE_URL=url,
                   TRICKTIC_MEMORY_LISTEN='127.0.0.1:8190', TRICKTIC_MEMORY_SETTINGS='on',
                   TRICKTIC_MEMORY_SETTINGS_LISTEN='127.0.0.1:8192',
                   TRICKTIC_MEMORY_SETTINGS_ORIGIN='http://127.0.0.1:8192',
                   TRICKTIC_MEMORY_SERVICE_PROFILE=str(CONFIG / 'providers.json'),
                   TRICKTIC_MEMORY_TLS_DIR=str(HOME / 'tls'))
    worker = dict(REMOTE_SESSION_MEMORY_WORKER_MODE='serving', REMOTE_SESSION_MEMORY_DATABASE_URL=url,
                  TRICKTIC_MEMORY_WORKER_PROFILE=str(CONFIG / 'providers.json'))
    for name, values in (('service.env', service), ('worker.env', worker)):
        once(CONFIG / name, ''.join(f'{key}={value}\n' for key, value in values.items()), owner=account)


def inspect(kind, name):
    result = docker(kind, 'inspect', name, ok=(0, 1))
    return json.loads(result.stdout)[0] if result.returncode == 0 else None


def owned(value, state, kind):
    labels = value.get('Labels') if kind == 'volume' else value.get('Config', {}).get('Labels')
    need((labels or {}).get(LABEL) == state['id'], 'An existing database resource belongs to another install; it was not changed.')


def database(state, image):
    existing = inspect('container', CONTAINER)
    volume = inspect('volume', VOLUME)
    if volume:
        owned(volume, state, 'volume')
    if existing:
        owned(existing, state, 'container')
        need(existing['Config']['Image'] == image, 'Changing the database image needs a separately tested database upgrade.')
        need(existing['HostConfig']['PortBindings'] == {'5432/tcp': [{'HostIp': '127.0.0.1', 'HostPort': '8191'}]}
             and any(m.get('Name') == VOLUME and m.get('Destination') == '/var/lib/postgresql'
                     for m in existing.get('Mounts', [])),
             'The private database container configuration changed; it was not adopted.')
    else:
        docker('pull', image, timeout=600)
        if not volume:
            need(not state.get('database_ready'), 'The retained database volume is missing. Restore it before continuing; a replacement was not created.')
            docker('volume', 'create', '--label', f'{LABEL}={state["id"]}', VOLUME)
        docker('create', '--name', CONTAINER, '--label', f'{LABEL}={state["id"]}', '--restart=no',
               '--publish', '127.0.0.1:8191:5432', '--mount', f'type=volume,src={VOLUME},dst=/var/lib/postgresql',
               '--env-file', str(DB_CONFIG / 'database.env'),
               image, 'postgres', '-c', 'password_encryption=scram-sha-256')


def unit_text(binary, env):
    return f'''[Unit]
Description=TrickTic Memory {binary}
Requires={DB_UNIT}
After={DB_UNIT} network-online.target

[Service]
Type=simple
User={USER}
Group={USER}
UMask=0077
Environment=HOME={HOME}
EnvironmentFile={CONFIG / env}
WorkingDirectory={HOME}
ExecStart={ROOT}/current/bin/{binary}
Restart=on-failure
RestartSec=5
TimeoutStopSec=120
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths={HOME} {CONFIG}

[Install]
WantedBy=multi-user.target
'''


def units():
    db = f'''[Unit]
Description=TrickTic Memory private PostgreSQL database
Requires=docker.service
After=docker.service

[Service]
ExecStart=/usr/bin/docker --host unix:///var/run/docker.sock start --attach {CONTAINER}
ExecStop=/usr/bin/docker --host unix:///var/run/docker.sock stop --time 60 {CONTAINER}
Restart=on-failure
RestartSec=5
TimeoutStopSec=120

[Install]
WantedBy=multi-user.target
'''
    for name, text in ((DB_UNIT, db), (SERVICES[0], unit_text('memory-service', 'service.env')),
                       (SERVICES[1], unit_text('memory-worker', 'worker.env'))):
        path = UNITS / name
        if path.exists():
            need(path.read_text() == text, f'{name} has local changes. Review them before upgrading; they were not overwritten.')
        else:
            atomic(path, text, mode=0o644)
    systemctl('daemon-reload')
    systemctl('enable', '--now', DB_UNIT)
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        # The service connects over TCP; a local bootstrap socket is insufficient.
        ready = docker('exec', CONTAINER, 'pg_isready', '-q', '-h', '127.0.0.1', '-U', 'postgres', timeout=10, ok=(0, 1, 2))
        if ready.returncode == 0:
            return
        time.sleep(1)
    raise Refused('The private database did not become ready. Your data was retained; run the install step again after checking it.')


def sql(statement, database='postgres'):
    return docker('exec', '-i', '--user', 'postgres', CONTAINER, 'psql', '-X', '-qAt', '-v', 'ON_ERROR_STOP=1',
                  '-U', 'postgres', '-d', database, data=statement.encode()).stdout


def prepare_database(state):
    if sql("SELECT count(*) FROM pg_roles WHERE rolname='memory';").strip() == b'0':
        need(not state.get('database_ready'), 'The saved database role is missing; it was not recreated.')
        password = (CONFIG / 'database-password').read_text().strip()
        sql(f"CREATE ROLE memory LOGIN PASSWORD '{password}' NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS;")
    if sql("SELECT count(*) FROM pg_database WHERE datname='memory';").strip() == b'0':
        need(not state.get('database_ready'), 'The saved Memory database is missing; it was not recreated.')
        sql('CREATE DATABASE memory OWNER memory;')
    sql('CREATE EXTENSION IF NOT EXISTS vector; CREATE EXTENSION IF NOT EXISTS pgcrypto;', 'memory')
    state['database_ready'] = True
    save(state)


def service_env():
    values = dict(ENV, HOME=str(HOME))
    for line in (CONFIG / 'service.env').read_text().splitlines():
        if line and not line.startswith('#'):
            key, value = line.split('=', 1)
            values[key] = value
    return values


def first_run(release):
    return run([str(release / 'bin/memory-service'), 'first-run'], env=service_env(), user=USER, timeout=180).stdout


def ready():
    deadline = time.monotonic() + 90
    while time.monotonic() < deadline:
        try:
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
            with opener.open('http://127.0.0.1:8190/health/runtime', timeout=3) as response:
                healthy = response.status == 204
            with opener.open('http://127.0.0.1:8192/', timeout=3) as response:
                healthy = healthy and response.status == 200
            if healthy and all(systemctl('is-active', '--quiet', name, ok=(0, 3)).returncode == 0 for name in SERVICES):
                return
        except OSError:
            pass
        time.sleep(1)
    raise Refused('Memory did not become ready. Your data and secrets were retained. Check the Memory services, then run the install step again.')


def backup(state):
    directory(STATE / 'backups')
    path = STATE / 'backups' / f'{state["current"]}-{uuid.uuid4()}.dump'
    with path.open('xb') as output:
        os.chmod(path, 0o600)
        # The dump remains on the owner's computer. Never print its contents.
        result = subprocess.run(['/usr/bin/docker', '--host', 'unix:///var/run/docker.sock', 'exec', '--user', 'postgres',
                                 CONTAINER, 'pg_dump', '-U', 'postgres', '-Fc', 'memory'],
                                stdout=output, stderr=subprocess.PIPE, env=ENV, timeout=300)
        need(result.returncode == 0, 'The pre-upgrade backup failed. The schema was not changed.')
        output.flush()
        os.fsync(output.fileno())
    state['last_backup'] = str(path)
    save(state)


def install(package, state):
    manifest = verify(package)
    if state is None:
        fresh_preflight()
        state = dict(format='tricktic-memory-install/1', id=str(uuid.uuid4()), phase='preparing', current=None)
        save(state)
    if state['current']:
        current = verify(ROOT / 'releases' / state['current'])
        for name, entry in current['files'].items():
            if name.startswith('migrations/'):
                need(manifest['files'].get(name) == entry,
                     'This package removes or changes an installed schema migration. The upgrade was refused before stopping Memory.')
    dependencies()
    if state.get('secrets_ready'):
        need(all(path.is_file() and not path.is_symlink() for path in (
            CONFIG / 'custody.key', CONFIG / 'database-password', CONFIG / 'providers.json',
            CONFIG / 'service.env', CONFIG / 'worker.env', DB_CONFIG / 'database.env')),
            'A saved private configuration file is missing. Restore it before continuing; no secrets were replaced.')
    account_and_secrets()
    state['secrets_ready'] = True
    save(state)
    image = manifest['dependencies']['database_image']
    database(state, image)
    units()
    prepare_database(state)
    directory(ROOT, 0o755)
    directory(ROOT / 'releases', 0o755)
    candidate = ROOT / 'releases' / manifest['commit']
    if candidate.exists():
        need(verify(candidate) == manifest, 'An installed release with the same commit has different contents.')
    else:
        pending = ROOT / 'releases' / ('.pending-' + str(uuid.uuid4()))
        shutil.copytree(package, pending)
        verify(pending)
        pending.rename(candidate)
    # Safe archive extraction can leave every directory root-private. Repair
    # those traversal modes even when resuming an already copied candidate.
    # File modes are manifest-bound and remain unchanged.
    for path in (candidate, *candidate.rglob('*')):
        if path.is_dir():
            path.chmod(0o755)
    # A failed upgrade stays fenced until the same install is retried; it never
    # silently runs older binaries against a newer schema.
    changing = state['current'] != manifest['commit']
    if changing or state['phase'] != 'ready':
        for service in SERVICES:
            systemctl('stop', service)
        state.update(phase='migrating', candidate=manifest['commit'])
        save(state)
        if state['current'] and changing:
            backup(state)
        output = first_run(candidate)
        link = ROOT / ('.current-' + str(uuid.uuid4()))
        link.symlink_to('releases/' + manifest['commit'])
        os.replace(link, ROOT / 'current')
        state.update(current=manifest['commit'], version=manifest['version'], phase='starting')
        save(state)
    else:
        output = first_run(candidate)
    control = f'#!/bin/sh\nexec /usr/bin/python3 {ROOT}/current/install.py "$@"\n'
    if not CONTROL.exists() or CONTROL.read_text() != control:
        atomic(CONTROL, control, mode=0o755)
    systemctl('enable', '--now', *SERVICES)
    ready()
    state.update(phase='ready', database_image=image)
    save(state)
    print('Memory is running and will start again after a reboot.')
    print(output.decode(), end='')
    print('To show a new setup code: sudo tricktic-memory setup')
    print('To uninstall and keep your data: sudo tricktic-memory uninstall')


def uninstall(state, purge=False):
    need(state is not None, 'No install managed by this installer was found.')
    existing = inspect('container', CONTAINER)
    if existing:
        owned(existing, state, 'container')
    volume = inspect('volume', VOLUME)
    if volume:
        owned(volume, state, 'volume')
    for name in (*SERVICES, DB_UNIT):
        if (UNITS / name).exists():
            systemctl('disable', '--now', name)
    for name in (*SERVICES, DB_UNIT):
        path = UNITS / name
        need(not path.is_symlink(), 'An installed unit was replaced by a link; it was not removed.')
        path.unlink(missing_ok=True)
    systemctl('daemon-reload')
    if existing:
        docker('rm', CONTAINER)
    state['phase'] = 'uninstalled'
    save(state)
    if purge:
        if volume:
            docker('volume', 'rm', VOLUME)
        for path in (CONFIG, DB_CONFIG, HOME, ROOT, STATE / 'backups'):
            need(not path.is_symlink(), 'An installed directory was replaced by a link; it was not removed.')
            if path.exists():
                shutil.rmtree(path)
        CONTROL.unlink(missing_ok=True)
        run(['userdel', USER])
        (STATE / 'state.json').unlink()
        print('Memory services, data, secrets and local upgrade backups were removed.')
    else:
        print('Memory services were removed. Your database, secrets, backups and release files were kept. Run the install step again to restore the services.')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(dest='action', required=True)
    installing = actions.add_parser('install')
    installing.add_argument('--package', type=Path, default=Path(__file__).resolve().parent)
    removing = actions.add_parser('uninstall')
    removing.add_argument('--purge-data', action='store_true', help='also permanently remove this install\'s data, secrets and backups')
    actions.add_parser('setup')
    actions.add_parser('status')
    args = parser.parse_args()
    platform_check()
    need(os.geteuid() == 0, 'Run this command with sudo.')
    need(Path('/run/systemd/system').is_dir(), 'Memory needs Ubuntu running systemd to start its background services.')
    os.umask(0o077)
    directory(STATE)
    lock = os.open(STATE / 'lock', os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise Refused('Another Memory install command is running. Wait for it to finish.') from None
        state = load()
        if args.action == 'install':
            install(args.package.resolve(), state)
        elif args.action == 'uninstall':
            uninstall(state, args.purge_data)
        elif args.action == 'setup':
            need(state and state['phase'] == 'ready', 'Finish the install before requesting a setup code.')
            print(first_run(ROOT / 'current').decode(), end='')
        else:
            need(state is not None, 'Memory is not installed.')
            print(f'Memory install: {state["phase"]}.')
            if state['phase'] == 'ready':
                ready()
                print('The service, worker and settings site are running.')
    finally:
        os.close(lock)


if __name__ == '__main__':
    try:
        main()
    except (Refused, OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        print(str(error) if isinstance(error, Refused) else 'The install could not finish. Your existing data was retained; check the install and try again.', file=sys.stderr)
        sys.exit(1)
