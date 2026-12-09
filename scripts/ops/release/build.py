#!/usr/bin/env python3
"""Build a local, release-edition Ubuntu package. Never publishes or installs."""
import argparse
import gzip
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

from artifact import BINARIES, FORMAT, PLATFORM, Refused, digest, inventory, need, verify

ROOT = Path(__file__).resolve().parents[3]


def archive(source, destination, epoch):
    with destination.open('xb') as output, gzip.GzipFile(filename='', fileobj=output, mode='wb', mtime=epoch) as zipped:
        with tarfile.open(fileobj=zipped, mode='w') as tar:
            for path in sorted(source.rglob('*')):
                info = tar.gettarinfo(str(path), path.relative_to(source).as_posix())
                info.uid = info.gid = 0
                info.uname = info.gname = ''
                info.mtime = epoch
                if path.is_file():
                    with path.open('rb') as stream:
                        tar.addfile(info, stream)
                else:
                    tar.addfile(info)


def third_party_licenses():
    """The dependency license report; refuses a license outside the Apache-2.0 allow list."""
    sys.path.insert(0, str(ROOT / 'scripts/ops/public'))
    import licenses
    try:
        return licenses.report(ROOT)
    except licenses.Disallowed as error:
        raise Refused(f'A dependency license is not on the allow list: {error}') from None


def stage(destination, binaries, version, commit, dependencies):
    destination.mkdir(mode=0o755)
    (destination / 'bin').mkdir()
    for name in BINARIES:
        shutil.copyfile(binaries / name, destination / 'bin' / name)
    for name in BINARIES:
        (destination / 'bin' / name).chmod(0o755)
    for name in ('artifact.py', 'install.py'):
        shutil.copyfile(ROOT / 'scripts/ops/release' / name, destination / name)
    shutil.copyfile(ROOT / 'deploy/release/dependencies.json', destination / 'dependencies.json')
    shutil.copytree(ROOT / 'migrations', destination / 'migrations')
    for name in ('LICENSE', 'NOTICE'):
        shutil.copyfile(ROOT / name, destination / name)
    (destination / 'THIRD-PARTY-LICENSES.md').write_text(third_party_licenses())
    shutil.copyfile(ROOT / 'docs/ops/release-install.md', destination / 'README.md')
    for path in destination.rglob('*'):
        if path.is_dir():
            path.chmod(0o755)
        elif path.is_file() and path.parent.name != 'bin':
            path.chmod(0o644)
    manifest = dict(format=FORMAT, platform=PLATFORM, edition='release', version=version,
                    commit=commit, dependencies=dependencies, files=inventory(destination))
    (destination / 'release.json').write_text(json.dumps(manifest, indent=2) + '\n')
    verify(destination)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--version', required=True, help='GitHub release tag, e.g. v0.1.0')
    parser.add_argument('--output', required=True, type=Path, help='new directory outside the checkout')
    parser.add_argument('--target-dir', type=Path, help='reuse an admitted Cargo build cache; binaries are rebuilt for this source')
    args = parser.parse_args()
    need(re.fullmatch(r'v[0-9][A-Za-z0-9.-]{0,80}', args.version), 'Use a version such as v0.1.0.')
    from install import platform_check
    platform_check()
    need(not subprocess.check_output(['git', 'status', '--porcelain'], cwd=ROOT), 'Build from a clean committed task or release checkout.')
    commit = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=ROOT, text=True).strip()
    epoch = int(subprocess.check_output(['git', 'show', '-s', '--format=%ct', 'HEAD'], cwd=ROOT, text=True))
    output = args.output.resolve()
    need(not output.exists() and not output.is_relative_to(ROOT), 'Choose a new output directory outside the checkout.')
    dependencies = json.loads((ROOT / 'deploy/release/dependencies.json').read_text())
    output.mkdir(parents=True)
    # The caller must obtain the documented shared-host admission before this command.
    target = args.target_dir.resolve() if args.target_dir else output / 'target'
    env = {k: v for k, v in os.environ.items() if k not in ('RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER', 'RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS')}
    env.update(TRICKTIC_MEMORY_EDITION='release', CARGO_TARGET_DIR=str(target), CARGO_BUILD_JOBS='2', CARGO_INCREMENTAL='0')
    subprocess.run(['cargo', 'build', '--locked', '--release', '-p', 'tricktic-memory',
                    *[arg for name in BINARIES for arg in ('--bin', name)]], cwd=ROOT, env=env, check=True)
    with tempfile.TemporaryDirectory(prefix='memory-package-', dir=output) as temporary:
        work = Path(temporary)
        stage(work / 'package', target / 'release', args.version, commit, dependencies)
        name = f'tricktic-memory-{args.version}-{PLATFORM}.tar.gz'
        archive(work / 'package', output / name, epoch)
        checksum = digest(output / name)
    template = (ROOT / 'deploy/release/install.sh.in').read_text()
    installer = template.replace('@VERSION@', args.version).replace('@ARCHIVE@', name).replace('@SHA256@', checksum)
    (output / 'install.sh').write_text(installer)
    (output / 'install.sh').chmod(0o755)
    (output / 'SHA256SUMS').write_text(f'{checksum}  {name}\n{digest(output / "install.sh")}  install.sh\n')
    (output / 'build.json').write_text(json.dumps(dict(commit=commit, edition='release', platform=PLATFORM,
        version=args.version, archive=name, sha256=checksum), indent=2) + '\n')
    print(f'Prepared {name}, install.sh and SHA256SUMS. Nothing was published.')


if __name__ == '__main__':
    try:
        main()
    except (Refused, OSError, ValueError, subprocess.SubprocessError) as error:
        raise SystemExit(str(error) if isinstance(error, Refused) else 'The release build failed; no release was published.')
