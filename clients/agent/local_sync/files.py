"""Canonical path identity and bounded descriptor reads; no slug-based trust."""
from __future__ import annotations
import hashlib
import json
import os
from pathlib import Path
import re
import stat
from capture.redaction import scan_for_secret
from capture.transport import ClientError

MAX_BYTES = 256 * 1024


def file_id(info):
    return f"{info.st_dev}:{info.st_ino}:{info.st_uid}"


def checked_directory(root):
    directory = Path(root["directory"]).expanduser()
    if not directory.is_absolute() or directory != directory.resolve(strict=True):
        raise ClientError("unsafe_path")
    # Canonical attestation does not authorize later symlink substitution.
    for part in [directory, *directory.parents]:
        if part.is_symlink():
            raise ClientError("unsafe_path")
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    info = os.fstat(fd)
    if info.st_uid != os.getuid() or info.st_mode & 0o022 or file_id(info) != root["directory_file_id"]:
        os.close(fd)
        raise ClientError("source_changed")
    return fd


def checked_path(root, path):
    path = Path(path).expanduser()
    if (str(path) != os.path.normpath(str(path)) or path.parent != Path(root["directory"])
            or path.name.upper() == "MEMORY.MD" or path.suffix.lower() != ".md"
            or len(str(path).encode()) > 4096 or any(ord(c) < 32 for c in str(path))
            or scan_for_secret(str(path))):
        raise ClientError("unsafe_path")
    return path


def guard(root, path):
    path = checked_path(root, path)
    fd = checked_directory(root)
    try:
        try:
            info = os.stat(path.name, dir_fd=fd, follow_symlinks=False)
        except FileNotFoundError:
            return "deleted"
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
                or info.st_nlink != 1 or info.st_mode & 0o022 or info.st_size > MAX_BYTES):
            raise ClientError("unsafe_file")
        return file_id(info)
    finally:
        os.close(fd)


def read(root, path, expected=None):
    path = checked_path(root, path)
    current = guard(root, path)
    if expected is not None and current != expected:
        raise ClientError("source_changed")
    if current == "deleted":
        return None
    directory = checked_directory(root)
    fd = None
    try:
        fd = os.open(path.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
        info = os.fstat(fd)
        if (file_id(info) != current or not stat.S_ISREG(info.st_mode)
                or info.st_nlink != 1 or info.st_uid != os.getuid() or info.st_size > MAX_BYTES):
            raise ClientError("source_changed")
        with os.fdopen(fd, "rb", closefd=False) as stream:
            raw = stream.read(MAX_BYTES + 1)
        after = os.fstat(fd)
        if (len(raw) > MAX_BYTES or (info.st_mtime_ns, info.st_ctime_ns, info.st_size) !=
                (after.st_mtime_ns, after.st_ctime_ns, after.st_size) or guard(root, path) != current):
            raise ClientError("source_changed")
        try:
            text = raw.decode("utf-8")
        except UnicodeError:
            raise ClientError("invalid_utf8") from None
        if scan_for_secret(text):
            raise ClientError("secret_prohibited")
        return parse(text, path.name)
    finally:
        if fd is not None:
            os.close(fd)
        os.close(directory)


def parse(raw, filename):
    # Path.read_text in the accepted client used universal newline translation.
    raw = raw.replace("\r\n", "\n").replace("\r", "\n")
    lines = raw.split("\n")
    metadata = {}
    def scalar(value):
        value = value.strip()
        if len(value) >= 2 and value[0] == value[-1] == '"':
            try:
                parsed = json.loads(value)
                return parsed if isinstance(parsed, str) else value
            except ValueError:
                return value[1:-1]
        if len(value) >= 2 and value[0] == value[-1] == "'":
            return value[1:-1].replace("''", "'")
        return value
    if lines and lines[0].strip() == "---":
        end = next((i for i in range(1, len(lines)) if lines[i].strip() == "---"), None)
        if end is not None:
            in_metadata = False
            for line in lines[1:end]:
                key, sep, value = line.strip().partition(":")
                if not sep:
                    continue
                if not line.startswith(" "):
                    in_metadata = key == "metadata"
                    if key in {"name", "description"}:
                        metadata[key] = scalar(value)
                elif in_metadata and key == "type":
                    metadata["type"] = scalar(value).lower()
            lines = lines[end+1:]
    def escaped(value):
        return "".join(c if c in "\n\t" or ord(c) >= 32 and ord(c) != 127 else f"\\u{ord(c):04x}" for c in value)
    body = escaped("\n".join(lines).strip())
    heading = next((m.group(1) for line in lines if (m := re.match(r"^#{1,3}\s+(.+?)\s*$", line))), "")
    title = re.sub(r"[-_]+", " ", metadata.get("name") or heading or Path(filename).stem).strip()
    title = " ".join(title.split())
    title = title[:1].upper()+title[1:]
    memory_type = metadata.get("type") or "project"
    if not body or len(body) > 20_000 or len(memory_type) > 128 or any(ord(c)<32 for c in memory_type):
        raise ClientError("invalid_memory")
    return {"source_sha256": hashlib.sha256(raw.encode()).hexdigest(), "title": escaped(title)[:220],
            "summary": escaped(metadata.get("description", ""))[:800], "content": body,
            "memory_type": memory_type}


def discover(roots, directory=None, all_projects=False, cwd=None):
    if directory and all_projects:
        raise ClientError("choose_directory_or_all")
    if len(roots) > 128:
        raise ClientError("too_many_projects")
    selected = []
    for root in roots:
        matches = all_projects or directory and Path(directory).expanduser().resolve() in {
            Path(root["directory"]), Path(root.get("workspace_root", "/unavailable"))}
        matches = matches or not directory and Path(cwd or os.getcwd()).resolve() == Path(root.get("workspace_root", "/unavailable"))
        if matches:
            fd = checked_directory(root)
            os.close(fd)
            selected.append(root)
    if not selected:
        raise ClientError("select_attested_project")
    return selected
