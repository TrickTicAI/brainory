"""Private-home writes: no symlink traversal, permission widening or raw errors."""
import json
import os
from pathlib import Path
import stat
import tempfile


def checked(home, relative, directory=False):
    path = home
    parts = Path(relative).parts
    if Path(relative).is_absolute() or any(p in {"..", "."} for p in parts):
        raise ValueError("invalid_path")
    for i, part in enumerate(parts):
        path = path / part
        try:
            info = path.lstat()
        except FileNotFoundError:
            if i != len(parts) - 1 or directory:
                path.mkdir(mode=0o700)
                info = path.lstat()
            else:
                return path
        if stat.S_ISLNK(info.st_mode):
            raise ValueError("unsafe_symlink")
        if info.st_uid != os.getuid():
            raise ValueError("unsafe_owner")
        if i != len(parts) - 1 or directory:
            if not stat.S_ISDIR(info.st_mode):
                raise ValueError("unsafe_directory")
            if info.st_mode & 0o022:
                tighten(path, info)
        elif not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise ValueError("unsafe_file")
    return path


def tighten(path, seen):
    """Remove group/other write from the owner's own directory, never via a link.

    A default umask of 002 leaves such directories behind. Everything below one
    is still checked afterwards, so content planted while it was open is refused.
    """
    try:
        fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    except OSError:
        raise ValueError("unsafe_directory") from None
    try:
        info = os.fstat(fd)
        if info.st_uid != os.getuid() or (info.st_dev, info.st_ino) != (seen.st_dev, seen.st_ino):
            raise ValueError("unsafe_directory")
        os.fchmod(fd, stat.S_IMODE(info.st_mode) & ~0o022)
    finally:
        os.close(fd)


def read(path, default=None):
    try:
        with path.open("rb") as f:
            raw = f.read(1024 * 1024 + 1)
        if len(raw) > 1024 * 1024:
            raise ValueError("oversized_config")
        return json.loads(raw)
    except FileNotFoundError:
        return default


def atomic(path, data):
    raw = data if isinstance(data, bytes) else (json.dumps(data, sort_keys=True) + "\n").encode()
    # A no-op must preserve mtime, especially for native settings watchers.
    if path.exists() and path.read_bytes() == raw and path.stat().st_mode & 0o077 == 0:
        return
    fd, name = tempfile.mkstemp(prefix=".memory-", dir=path.parent)
    try:
        with os.fdopen(fd, "wb") as out:
            out.write(raw)
            out.flush()
            os.fsync(out.fileno())
        os.replace(name, path)
        fd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
    finally:
        if os.path.exists(name):
            os.unlink(name)
