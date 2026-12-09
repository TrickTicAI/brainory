"""Consumer release integrity; intentionally separate from memory-host artifacts."""
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import stat

FORMAT = 'tricktic-memory-owner-release/1'
PLATFORM = 'ubuntu-24.04-x86_64'
BINARIES = ('memory-service', 'memory-worker', 'memory-migrate')


class Refused(Exception):
    """A safe, owner-facing error, never a subprocess output or credential."""


def need(condition, message):
    if not condition:
        raise Refused(message)


def digest(path):
    with Path(path).open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def relative(name):
    need(isinstance(name, str), 'The package contains an invalid path.')
    path = PurePosixPath(name)
    need(name and not path.is_absolute() and '..' not in path.parts and str(path) == name
         and '\\' not in name and not any(ord(c) < 32 for c in name),
         'The package contains an invalid path.')
    return name


def inventory(root):
    result = {}
    for path in sorted(Path(root).rglob('*')):
        mode = path.lstat().st_mode
        need(stat.S_ISREG(mode) or stat.S_ISDIR(mode), 'The package contains a link or special file.')
        if stat.S_ISDIR(mode):
            continue
        name = relative(path.relative_to(root).as_posix())
        if name != 'release.json':
            result[name] = {'sha256': digest(path), 'mode': stat.S_IMODE(mode)}
    return result


def verify(root):
    root = Path(root)
    need(root.is_dir() and not root.is_symlink(), 'A release package directory is required.')
    manifest = root / 'release.json'
    need(manifest.is_file() and not manifest.is_symlink(), 'The release manifest is missing.')
    value = json.loads(manifest.read_text())
    need(value.get('format') == FORMAT and value.get('platform') == PLATFORM
         and value.get('edition') == 'release' and re.fullmatch(r'[0-9a-f]{40}', value.get('commit', ''))
         and re.fullmatch(r'v[0-9][A-Za-z0-9.-]{0,80}', value.get('version', '')),
         'This is not a supported Memory release package.')
    need(value.get('files') == inventory(root), 'The release package failed its integrity check.')
    for name in BINARIES:
        need(value['files'].get('bin/' + name, {}).get('mode') == 0o755,
             'The release package is missing an executable.')
    need(value.get('dependencies') == json.loads((root / 'dependencies.json').read_text()),
         'The release dependencies do not match the manifest.')
    return value
