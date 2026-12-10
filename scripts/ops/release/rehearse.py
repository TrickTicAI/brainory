#!/usr/bin/env python3
"""Run the real owner package in a new Ubuntu VM. Requires heavy admission."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import time
import urllib.request
import uuid

ROOT = Path(__file__).resolve().parents[3]
IMAGE_BASE = 'https://cloud-images.ubuntu.com/noble/current/'
IMAGE_NAME = 'noble-server-cloudimg-amd64.img'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument('--package', type=Path)
    source.add_argument('--public-install', metavar='URL',
                        help="the README's public install.sh address; the VM runs the README command with no sign-in")
    parser.add_argument('--sha256')
    parser.add_argument('--work', required=True, type=Path, help='new private scratch directory outside the checkout')
    args = parser.parse_args()
    if args.package:
        if not re.fullmatch('[0-9a-f]{64}', args.sha256 or ''):
            raise SystemExit('An exact package checksum is required.')
        with args.package.open('rb') as stream:
            if hashlib.file_digest(stream, 'sha256').hexdigest() != args.sha256:
                raise SystemExit('The package checksum does not match.')
    elif not re.fullmatch(r'https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/releases/[A-Za-z0-9_./-]+/install\.sh', args.public_install):
        raise SystemExit('Give the public GitHub release address of install.sh.')
    work = args.work.resolve()
    if work.exists() or work.is_relative_to(ROOT) or not Path('/dev/kvm').exists():
        raise SystemExit('Use a new external scratch directory on a host with /dev/kvm.')
    os.umask(0o077)
    work.mkdir(parents=True, mode=0o700)
    (work / 'docker').mkdir()
    run_id = str(uuid.uuid4())
    container = 'tricktic-mem48-rehearsal-' + run_id
    image = 'tricktic-mem48-vm-tools:' + run_id
    docker = ['docker', '--config', str(work / 'docker'), '--host', 'unix:///var/run/docker.sock']
    env = {'PATH': os.environ['PATH'], 'HOME': str(work), 'LANG': 'C.UTF-8'}
    log = (work / 'runner.log').open('wb')

    def run(command, timeout=1200, capture=False):
        result = subprocess.run(command, stdout=subprocess.PIPE if capture else log, stderr=log,
                                env=env, timeout=timeout)
        if result.returncode:
            raise RuntimeError(f'{Path(command[0]).name} failed; private diagnostics are in {work}')
        return result.stdout if capture else None

    def tool(*command, capture=False):
        return run([*docker, 'run', '--rm', '--network=none', '--volume', f'{work}:/work', image, *command], capture=capture)

    def download(url, name):
        with urllib.request.urlopen(url, timeout=180) as response, (work / name).open('wb') as output:
            shutil.copyfileobj(response, output)

    launched = False
    ssh = None
    try:
        print('Preparing isolated VM tools and the official Ubuntu cloud image.', flush=True)
        run([*docker, 'build', '--label', f'com.tricktic.memory.rehearsal={run_id}', '-t', image,
             '-f', str(ROOT / 'deploy/release/rehearsal.Dockerfile'), str(ROOT / 'deploy/release')])
        download(IMAGE_BASE + 'SHA256SUMS', 'ubuntu-SHA256SUMS')
        expected = next(line.split()[0] for line in (work / 'ubuntu-SHA256SUMS').read_text().splitlines()
                        if line.split()[-1].lstrip('*') == IMAGE_NAME)
        download(IMAGE_BASE + IMAGE_NAME, 'base.img')
        with (work / 'base.img').open('rb') as stream:
            if hashlib.file_digest(stream, 'sha256').hexdigest() != expected:
                raise RuntimeError('Ubuntu image checksum mismatch; no VM was booted.')
        run(['ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-f', str(work / 'key')])
        public = (work / 'key.pub').read_text().strip()
        (work / 'meta-data').write_text(f'instance-id: mem48-{run_id}\nlocal-hostname: memory-disposable\n')
        (work / 'user-data').write_text(f'''#cloud-config
disable_root: false
ssh_pwauth: false
users:
  - name: root
    ssh_authorized_keys:
      - {public}
write_files:
  - path: /etc/tricktic-memory-disposable-rehearsal
    permissions: '0600'
    content: EX-48-QEMU-DISPOSABLE
runcmd:
  - [touch, /root/cloud-init-ready]
''')
        tool('cloud-localds', '/work/seed.img', '/work/user-data', '/work/meta-data')
        tool('qemu-img', 'create', '-f', 'qcow2', '-F', 'qcow2', '-b', '/work/base.img', '/work/disk.qcow2', '24G')
        run([*docker, 'run', '-d', '--rm', '--name', container, '--label', f'com.tricktic.memory.rehearsal={run_id}',
             '--memory', '6g', '--memory-swap', '6g', '--cpus', '2', '--device', '/dev/kvm',
             '--volume', f'{work}:/work', image,
             'qemu-system-x86_64', '-enable-kvm', '-cpu', 'host', '-smp', '2', '-m', '4096', '-nographic',
             '-smbios', 'type=1,manufacturer=TrickTic,product=EX-48-Disposable-Rehearsal',
             '-drive', 'file=/work/disk.qcow2,if=virtio,format=qcow2', '-drive', 'file=/work/seed.img,if=virtio,format=raw',
             '-netdev', 'user,id=net0,hostfwd=tcp:127.0.0.1:2222-:22', '-device', 'virtio-net-pci,netdev=net0'])
        launched = True
        # Keep SSH inside this container's network namespace. Host Docker port
        # forwarding can disappear when unrelated host networking is refreshed.
        ssh = [*docker, 'exec', '-i', container, 'ssh', '-F', '/dev/null', '-i', '/work/key',
               '-p', '2222', '-o', 'BatchMode=yes', '-o', 'StrictHostKeyChecking=accept-new',
               '-o', 'UserKnownHostsFile=/work/known_hosts', '-o', 'ConnectTimeout=5',
               '-o', 'ServerAliveInterval=10', '-o', 'ServerAliveCountMax=3', 'root@127.0.0.1']

        def wait_ssh():
            deadline = time.monotonic() + 360
            while time.monotonic() < deadline:
                probe = subprocess.run([*ssh, 'test -f /root/cloud-init-ready'], stdout=subprocess.DEVNULL,
                                       stderr=subprocess.DEVNULL, env=env, timeout=10)
                if probe.returncode == 0:
                    return
                time.sleep(2)
            raise RuntimeError('The disposable VM did not become ready.')

        def upload(source, destination):
            # Both destinations are fixed by this harness, never taken from guest output.
            with Path(source).open('rb') as stream:
                result = subprocess.run([*ssh, 'cat > ' + destination], stdin=stream, stdout=log, stderr=log, env=env, timeout=600)
            if result.returncode:
                raise RuntimeError('Uploading an input to the disposable VM failed.')

        wait_ssh()
        run([*ssh, 'mkdir -m 700 /root/memory-rehearsal'])
        if args.package:
            upload(args.package, '/root/memory-rehearsal/package.tar.gz')
        upload(ROOT / 'scripts/tests/owner_release_guest.py', '/root/memory-rehearsal/guest.py')
        upload(ROOT / 'scripts/tests/owner_release_journey.mjs', '/root/memory-rehearsal/journey.mjs')
        upload(ROOT / 'scripts/tests/fixtures/settings_fake_providers.py', '/root/memory-rehearsal/settings_fake_providers.py')
        upload(ROOT / 'scripts/tests/fixtures/owner_release_codex.py', '/root/memory-rehearsal/fake-codex.py')
        if args.package:
            print('Installing the package in the clean VM and checking repeat installation.', flush=True)
            print(run([*ssh, 'python3 /root/memory-rehearsal/guest.py --phase install'], capture=True).decode(), end='', flush=True)
        else:
            # The guest holds no GitHub credentials: this is a stranger's download.
            print("Running the README's install command in the clean VM, without sign-in, twice.", flush=True)
            print(run([*ssh, 'python3 /root/memory-rehearsal/guest.py --phase install --install-url ' + shlex.quote(args.public_install)],
                      capture=True).decode(), end='', flush=True)
            args.sha256 = run([*ssh, 'sha256sum /root/memory-rehearsal/package.tar.gz'], capture=True).decode().split()[0]
        print('Preparing the browser only inside the disposable VM.', flush=True)
        run([*ssh, 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends nodejs npm'])
        run([*ssh, 'cd /root/memory-rehearsal && npm install --no-audit --no-fund --save-exact playwright-core@1.58.2 && node node_modules/playwright-core/cli.js install --with-deps chromium'])
        print(run([*ssh, 'node /root/memory-rehearsal/journey.mjs setup'], capture=True).decode(), end='', flush=True)
        old_boot = run([*ssh, 'cat /proc/sys/kernel/random/boot_id'], capture=True)
        run([*ssh, 'systemctl reboot --no-block'])
        time.sleep(5)
        wait_ssh()
        new_boot = run([*ssh, 'cat /proc/sys/kernel/random/boot_id'], capture=True)
        if old_boot == new_boot:
            raise RuntimeError('The guest did not reboot; reboot behavior is not proven.')
        print(run([*ssh, 'python3 /root/memory-rehearsal/guest.py --phase after-reboot'], capture=True).decode(), end='', flush=True)
        print(run([*ssh, 'node /root/memory-rehearsal/journey.mjs recall'], capture=True).decode(), end='', flush=True)
        print(run([*ssh, 'python3 /root/memory-rehearsal/guest.py --phase upgrade'], capture=True).decode(), end='', flush=True)
        print(run([*ssh, 'node /root/memory-rehearsal/journey.mjs recall'], capture=True).decode(), end='', flush=True)
        print(run([*ssh, 'python3 /root/memory-rehearsal/guest.py --phase lifecycle'], capture=True).decode(), end='', flush=True)
        print(run([*ssh, 'node /root/memory-rehearsal/journey.mjs recall'], capture=True).decode(), end='', flush=True)
        run([*ssh, 'tricktic-memory uninstall --purge-data'])
        run([*ssh, 'test ! -e /etc/tricktic-memory/custody.key && test ! -e /var/lib/tricktic-memory-installer/state.json && ! docker volume inspect tricktic-memory-release-data >/dev/null 2>&1'])
        evidence = dict(format='tricktic-memory-owner-rehearsal/1', package_sha256=args.sha256,
                        install=('public download with the README command, no sign-in: ' + args.public_install)
                        if args.public_install else 'uploaded package',
                        ubuntu_image_sha256=expected, platform='ubuntu-24.04-x86_64',
                        checks=['install', 'repeat', 'browser-guide-with-explicit-search-ranking-skips', 'agent-save-and-recall',
                                'worker-heartbeat', 'actual-reboot', 'older-schema-fixture-upgrade', 'private-upgrade-backup',
                                'post-upgrade-recall', 'uninstall-retains-data', 'reinstall-recall', 'explicit-purge'],
                        model_accounts='fake Codex device login, Writer and Judge; no real credentials or paid model calls',
                        provider_instrumentation='only the profile Codex path points to a downstream fake; packaged service and worker unchanged', passed=True)
        (work / 'evidence.json').write_text(json.dumps(evidence, indent=2) + '\n')
        print('PASS: clean-machine rehearsal. Sanitized evidence: ' + str(work / 'evidence.json'), flush=True)
    except Exception:
        if ssh:
            # Preserve bounded diagnostics privately before the disposable
            # container is removed. Never stream journals or setup output.
            for name, command in (
                ('guest-error.log', 'cat /root/memory-rehearsal/last-error.log'),
                ('guest-journal.log', 'journalctl --no-pager -n 600 -u tricktic-memory -u tricktic-memory-worker -u tricktic-memory-release-db'),
                ('failure.png', 'cat /root/memory-rehearsal/failure.png'),
                ('guest-worker.log', 'journalctl --no-pager -n 400 -u tricktic-memory-worker'),
                ('guest-journey.log', 'cat /root/memory-rehearsal/journey.log'),
                # Who holds what: the disposable guest's database has only invented data.
                ('guest-db-activity.log', 'docker exec --user postgres tricktic-memory-release-db psql -X -U postgres -d memory'
                 ' -c "SELECT pid, application_name, state, wait_event_type, wait_event, now()-xact_start AS xact_age,'
                 ' left(query, 300) AS query FROM pg_stat_activity WHERE datname = \'memory\' ORDER BY xact_start"'
                 ' -c "SELECT l.pid, l.mode, l.granted, c.relname FROM pg_locks l JOIN pg_class c ON c.oid = l.relation'
                 ' WHERE c.relname LIKE \'memory_%\' ORDER BY l.granted, l.pid"'
                 ' -c "SELECT kind, state, reason, attempts, available_at > now() AS later, count(*) FROM memory_jobs GROUP BY 1, 2, 3, 4, 5"'
                 ' -c "SELECT kind, state, count(*) FROM memory_learning_queue GROUP BY 1, 2"'
                 ' -c "SELECT status, count(*) FROM memory_write_candidates GROUP BY 1"'
                 ' -c "SELECT kind, reason, skips FROM memory_job_admission_skips"'
                 ' -c "SELECT b.scope_type, b.revoked_at IS NOT NULL AS revoked, s.fixture_only, e.model_allowed, e.cloud_allowed, e.revision'
                 ' FROM memory_facade_bindings b LEFT JOIN memory_item_store_state s ON s.binding_id = b.id'
                 ' LEFT JOIN memory_job_egress e ON e.binding_id = b.id ORDER BY b.scope_type"'
                 ' -c "SELECT current_database(), current_setting(\'search_path\')"'
                 ' -c "SELECT surface, state, count(*) FROM memory_provider_usage GROUP BY 1, 2"'),
            ):
                try:
                    with (work / name).open('wb') as output:
                        subprocess.run([*ssh, command], stdout=output, stderr=log, env=env, timeout=20)
                except (OSError, subprocess.SubprocessError):
                    pass
        raise
    finally:
        if launched:
            # Select only the exact name AND invocation label, never a shared resource.
            result = subprocess.run([*docker, 'inspect', '--format', '{{index .Config.Labels "com.tricktic.memory.rehearsal"}}', container],
                                    capture_output=True, env=env, timeout=15)
            if result.returncode == 0 and result.stdout.decode().strip() == run_id:
                run([*docker, 'rm', '-f', container], timeout=60)
        # The per-run tool image has no other owners and contains no runtime data.
        subprocess.run([*docker, 'image', 'rm', image], stdout=log, stderr=log, env=env, timeout=60)
        log.close()


if __name__ == '__main__':
    try:
        main()
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        raise SystemExit(str(error))
