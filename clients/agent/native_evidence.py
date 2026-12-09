"""Opt-in, content-free hook evidence. Never a source-native denominator.

An owner-provisioned private regular journal is required. No file is created,
no request is added, and a full/busy/unavailable journal never delays recall.
"""
import contextvars
import datetime
import hashlib
import json
import marshal
import os
from pathlib import Path
import stat
import sys
import types
import uuid

_ACTIVE = contextvars.ContextVar('native_evidence', default=None)
LIMIT = 16 * 1024 * 1024
CLASSIFICATIONS = {'task_start', 'session_task_start', 'task_change',
                  'skip_awaiting_task', 'skip_empty_prompt', 'skip_slash_command',
                  'skip_acknowledgement', 'skip_status_question', 'skip_conversation',
                  'skip_missing_session', 'skip_task_unchanged', 'skip_state_unavailable'}


def identifier(value):
    try:
        return str(uuid.UUID(value)) if isinstance(value, str) else None
    except ValueError:
        return None


def native_event_id(payload, provider):
    """Independent observers can derive the same key without reading content.

    Startup/resume occurrences without a provider occurrence ID stay unknown.
    An adapter-supplied UUID is correlation only, never authorization or proof
    that the source is native/organic.
    """
    supplied = identifier(payload.get('memory_native_event_id'))
    if supplied:
        return supplied
    session = identifier(payload.get('session_id'))
    # Claude's hook prompt_id matches the native prompt record's promptId.
    # A turn_id from another interface is not a substitute for that identity.
    turn = identifier(payload.get('prompt_id' if provider == 'claude' else 'turn_id'))
    event = payload.get('hook_event_name')
    if session and turn and event == 'UserPromptSubmit':
        key = '|'.join(('memory.native-event/v1', provider, session, event, turn))
        return str(uuid.uuid5(uuid.NAMESPACE_URL, key))
    return None


def _code(code):
    # File paths differ across immutable installs and may be private. Fingerprint
    # loaded code objects, not files that could have changed after import.
    constants = tuple(_code(v) if isinstance(v, types.CodeType) else v for v in code.co_consts)
    return code.replace(co_filename='', co_consts=constants)


def runtime_revision():
    import automatic_context
    session_module = sys.modules.get('__main__')
    if os.path.basename(getattr(session_module, '__file__', '')) != 'memory_session_hook.py':
        import memory_session_hook as session_module
    from capture import profiles
    from host import hook, memory
    modules = ((automatic_context.__name__, automatic_context),
               ('memory_session_hook', session_module), (profiles.__name__, profiles),
               (hook.__name__, hook), (memory.__name__, memory), (__name__, sys.modules[__name__]))
    digest = hashlib.sha256()
    for label, module in modules:
        digest.update(label.encode())
        for name, value in sorted(vars(module).items()):
            if isinstance(value, types.FunctionType) and value.__module__ == module.__name__:
                digest.update(name.encode())
                digest.update(marshal.dumps(_code(value.__code__)))
    return digest.hexdigest()


def _write(stage, **fields):
    active = _ACTIVE.get()
    if active is None:
        return
    fd = None
    try:
        import fcntl
        fd = os.open(active['path'], os.O_WRONLY | os.O_APPEND | os.O_NOFOLLOW | os.O_NONBLOCK)
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        info = os.fstat(fd)
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
                or info.st_mode & 0o077 or info.st_nlink != 1):
            return
        row = {'contract': 'memory.native-hook/v1', 'invocation_id': active['id'],
               'at': datetime.datetime.now(datetime.timezone.utc).isoformat(),
               'stage': stage, **fields}
        data = (json.dumps(row, separators=(',', ':')) + '\n').encode()
        if len(data) <= 4096 and info.st_size + len(data) <= LIMIT:
            os.write(fd, data)
    except (OSError, ValueError, TypeError):
        pass
    finally:
        if fd is not None:
            os.close(fd)


def start(payload, provider):
    _ACTIVE.set(None)
    path = journal_path(provider)
    if not path:
        return
    _ACTIVE.set({'path': path, 'id': str(uuid.uuid4())})
    try:
        revision = runtime_revision()
    except (OSError, ValueError, TypeError, AttributeError):
        revision = None
    _write('invoked', diagnostic=diagnostic(), provider=provider if provider in {'claude', 'codex', 'muse', 'agy'} else 'unknown',
           native_event_id=native_event_id(payload, provider),
           event=payload.get('hook_event_name') if payload.get('hook_event_name') in
           {'SessionStart', 'UserPromptSubmit'} else 'unknown',
           runtime_revision=revision, python_version='.'.join(map(str, sys.version_info[:3])))


def journal_path(provider):
    # An explicit environment value, including empty (off), takes precedence.
    name = 'TRICKTIC_MEMORY_NATIVE_EVIDENCE'
    if name in os.environ:
        return os.environ[name]
    fd = None
    try:
        home = Path.home()
        parent = home / '.config' / 'tricktic-memory'
        for directory in (home, home / '.config', parent):
            info = directory.lstat()
            if (not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid()
                    or info.st_mode & 0o022):
                return None
        fd = os.open(parent / 'native-evidence.json', os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        info = os.fstat(fd)
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
                or info.st_mode & 0o077 or info.st_nlink != 1 or info.st_size > 4096):
            return None
        config = json.loads(os.read(fd, 4097))
        if not isinstance(config, dict) or set(config) != {'version', 'journal', 'providers', 'started_at', 'expires_at'}:
            return None
        now = datetime.datetime.now(datetime.timezone.utc).timestamp()
        start, end = config['started_at'], config['expires_at']
        providers = config['providers']
        if (config['version'] != 1 or type(start) is not int or type(end) is not int
                or not start <= now < end <= start + 7 * 86400
                or not isinstance(providers, list) or not providers
                or any(p not in ('codex', 'claude', 'muse', 'agy') for p in providers)
                or provider not in providers or not isinstance(config['journal'], str)
                or not Path(config['journal']).is_absolute()):
            return None
        return config['journal']
    except (OSError, ValueError, TypeError):
        return None
    finally:
        if fd is not None:
            os.close(fd)


def diagnostic():
    return os.environ.get('TRICKTIC_MEMORY_NATIVE_DIAGNOSTIC') == '1'


def route(value):
    _write('route', route=value if value in {'managed_profile', 'host'} else 'unknown')


def degraded(profiles):
    # Binding ids and allowlisted reasons only; a lost global leg is never silent.
    _write('degraded', profiles=[{'binding_id': identifier(p.get('binding_id')),
                                  'reason': p.get('reason') if p.get('reason') in
                                  {'credential_expired', 'capability_denied', 'policy_denied'} else 'unknown'}
                                 for p in profiles[:32]])


def withheld(reason):
    # A named, intentional reason this hook adds no memory (EX-153).
    _write('withheld', reason=reason if reason in {'causal_ab_holdout'} else 'unknown')


def refused(reason):
    # A refused automatic recall keeps only its fixed code, never upstream text.
    from capture.transport import SAFE_ERRORS
    _write('refused', reason=reason if reason in SAFE_ERRORS else 'unknown')


def classified(source):
    _write('classified', classification=source if source in CLASSIFICATIONS else 'unknown')


def request(event_id, source, count):
    _write('request', client_event_id=identifier(event_id),
           classification=source if source in CLASSIFICATIONS else 'unknown', expected_legs=count)


def composition(event):
    _write('composition', event_id=identifier(event.get('event_id')))


def output(event, rows, acknowledged):
    _write('output', event_id=identifier(event.get('event_id')), nonempty=bool(rows),
           acknowledged=bool(acknowledged))


def finish():
    _write('returned')
    _ACTIVE.set(None)
