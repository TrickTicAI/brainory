"""Bounded local work context and conservative non-task prompt classification.

No board/network calls, transcript reads or file contents. Unknown prompts remain
eligible: short work requests such as 'fix auth' must not disappear by length.
"""
import re
import subprocess
import hashlib
import json
import os
import stat
import time
import uuid
from pathlib import Path
from capture.redaction import redact_secret_spans

ACK = re.compile(r"(?:ok(?:ay)?|yes|no|yep|nope|sure|thanks?(?: you)?|thank you|great|good|nice|cool|done|go|go ahead|continue|proceed|sounds good|looks good|understood|got it)[.!?\s]*", re.I)
ACK_SEQUENCE = re.compile(r"(?:(?:great|okay|ok|yes|sure|thanks|good|nice|cool)[ ,.!;]+)*(?:go(?: ahead)?|continue|proceed)(?: then)?[.!?\s]*", re.I)
STATUS = re.compile(r"(?:status(?: update)?|any (?:news|updates?|progress)|how (?:are we doing|is it going|is that going)|where are we|are (?:you|we) (?:done|finished)(?: yet)?|what(?:'s| is) (?:the )?(?:status|progress))[.!?\s]*", re.I)
CHAT = re.compile(r"(?:hi|hello|hey|good morning|good evening|how are you|bye|goodbye)[.!?\s]*", re.I)
CARD_LAUNCH = re.compile(r"^Work on (?:board )?card ([A-Za-z][A-Za-z0-9]*-\d+(?:-[A-Za-z0-9-]+)?):[ \t]*(.+)$", re.I | re.M)


UNIT = re.compile(r'[A-Za-z][A-Za-z0-9]*-\d+(?:-[A-Za-z0-9-]+)?')
TASK_NAMESPACE = 'tricktic-memory/causal-ab/task/v1'
DEFAULT_BRANCHES = {'main', 'master', 'trunk', 'develop', 'HEAD'}


def branch_identity(branch):
    """An agent/MEM-NN branch names its board unit; other work branches name themselves."""
    branch = branch.strip()[:160] if isinstance(branch, str) else ''
    if re.fullmatch(r'agent/[A-Za-z][A-Za-z0-9]*-\d+', branch):
        return 'board_unit', branch[6:].upper()
    if branch and branch not in DEFAULT_BRANCHES:
        return 'branch', branch
    return None


def task_identity(payload=None, cwd=None):
    """EX-95: (kind, value) naming this session's task, or None. Local only:
    the board unit or task id from the hook payload or environment, else the
    current Git branch. A default branch names no task."""
    payload = payload if isinstance(payload, dict) else {}
    unit = payload.get('board_unit_id') or payload.get('unit_id') or os.environ.get('TRICKTIC_MEMORY_BOARD_UNIT')
    if isinstance(unit, str) and UNIT.fullmatch(unit.strip()):
        return 'board_unit', unit.strip().upper()
    task = payload.get('task_id') or os.environ.get('TRICKTIC_MEMORY_TASK_ID')
    if isinstance(task, str) and 0 < len(task.strip()) <= 200:
        return 'task', task.strip()
    return branch_identity(git(cwd or payload.get('cwd') or '.', 'branch', '--show-current'))


def task_key(kind, value):
    """SHA-256 of the namespaced identity, shaped as a UUID (version 8).

    The raw board unit, task id or branch never leaves this machine. The UUID
    form keeps the key out of high-entropy secret screens on capture."""
    digest = bytearray(hashlib.sha256('\0'.join([TASK_NAMESPACE, kind, value]).encode()).digest()[:16])
    digest[6] = (digest[6] & 0x0f) | 0x80
    digest[8] = (digest[8] & 0x3f) | 0x80
    return str(uuid.UUID(bytes=bytes(digest)))


def task_fields(payload=None, cwd=None):
    """Effort metadata for the A/B experiment: a hashed key and its kind only."""
    try:
        identity = task_identity(payload, cwd)
    except (OSError, ValueError, TypeError):
        identity = None
    return {'task_key': task_key(*identity), 'task_kind': identity[0]} if identity else {'task_kind': 'unknown'}


def skip_reason(prompt):
    if not isinstance(prompt, str) or not prompt.strip():
        return 'empty_prompt'
    value = prompt.strip()
    if value.startswith('/') and '\n' not in value and ' ' not in value:
        return 'slash_command'
    # Common Hebrew conversational turns; do not infer tasklessness from length.
    plain = value.rstrip('.!? ').strip()
    if plain in {'כן', 'לא', 'תודה', 'אוקיי', 'בסדר', 'מעולה', 'מצוין', 'קדימה', 'תמשיך', 'המשך', 'סבבה'}:
        return 'acknowledgement'
    if plain in {'מה המצב', 'מה הסטטוס', 'איך מתקדם', 'איך מתקדמים', 'סיימת', 'יש עדכון'}:
        return 'status_question'
    if plain in {'שלום', 'היי', 'בוקר טוב', 'ערב טוב', 'מה שלומך'}:
        return 'conversation'
    for pattern, reason in ((ACK, 'acknowledgement'), (ACK_SEQUENCE, 'acknowledgement'), (STATUS, 'status_question'), (CHAT, 'conversation')):
        if pattern.fullmatch(value):
            return reason
    return None


def git(cwd, *args):
    try:
        result = subprocess.run(['git', *args], cwd=cwd, capture_output=True,
                                text=True, timeout=0.5, check=False)
        return result.stdout[:8192].strip() if result.returncode == 0 else ''
    except (OSError, ValueError, subprocess.SubprocessError):
        return ''


def prompt_query(payload, project=None):
    if skip_reason(payload.get('prompt') or payload.get('user_prompt') or ''):
        return context_query(payload, project)
    return context_query(local_context(payload), project)


def changed_files(cwd):
    """Can take as long as `git` allows in a fresh or large checkout."""
    return git(cwd, 'diff', '--name-only', 'HEAD', '--').splitlines()


def branch_context(payload):
    return dict(payload, branch=git(payload.get('cwd') or '.', 'branch', '--show-current')[:160])


def files_context(payload, changed=changed_files):
    files = payload.get('recently_touched_files') or payload.get('path_hints')
    return dict(payload, recently_touched_files=(files if isinstance(files, list) else []) + changed(payload.get('cwd') or '.'))


def local_context(payload):
    return files_context(branch_context(payload))


def context_query(payload, project=None):
    """Pure historical reconstruction by default; never borrow today's Git state."""
    prompt = payload.get('prompt') or payload.get('user_prompt') or ''
    reason = skip_reason(prompt)
    if reason:
        # A content-free request records a skip receipt without model/search work.
        return 'Automatic memory skipped', 'skip_' + reason
    cwd = payload.get('cwd') or '.'
    branch = payload.get('branch') if isinstance(payload.get('branch'), str) else ''
    branch = branch[:160]
    launch = CARD_LAUNCH.search(prompt[:8000])
    unit = payload.get('board_unit_id') or payload.get('unit_id')
    if not isinstance(unit, str) or not re.fullmatch(r'[A-Za-z][A-Za-z0-9]*-\d+(?:-[A-Za-z0-9-]+)?', unit):
        unit = launch.group(1).upper() if launch else branch[6:].upper() if re.fullmatch(r'agent/[A-Za-z][A-Za-z0-9]*-\d+', branch) else ''
    title = payload.get('board_unit_title') or payload.get('task_title')
    if not title and launch and launch.group(1).upper() == unit.upper():
        title = launch.group(2)
    files = payload.get('recently_touched_files') or payload.get('path_hints')
    if not isinstance(files, list):
        files = []
    # Relative names only; never ingest file contents, remote URLs or untracked files.
    safe_files = [p[:160] for p in files if isinstance(p, str) and not Path(p).is_absolute()
                  and '..' not in Path(p).parts][:8]
    parts = [prompt.strip()[:1200]]
    for label, value in [('Repository', project or Path(cwd).name), ('Task', unit),
                         ('Title', title), ('Branch', branch), ('Files', ' '.join(safe_files)),
                         ('Tool context', payload.get('tool_context'))]:
        if isinstance(value, str) and value.strip():
            parts.append(label + ': ' + value.strip()[:320])
    query, _ = redact_secret_spans('\n'.join(parts)[:3000])
    return query, 'work_context'


def boundary_query(payload, project=None, agent='unknown', changed=changed_files):
    result = _boundary_query(payload, project, agent, changed)
    payload["_search_hint_classified"] = result[1] != "skip_state_unavailable"
    from native_evidence import classified
    classified(result[1])
    return result


def boundary_path(root, payload, project, agent):
    identity = [agent, payload['session_id'], project or str(Path(payload.get('cwd') or '.').resolve())]
    return root / (hashlib.sha256(json.dumps(identity, sort_keys=True).encode()).hexdigest() + '.json')


def starts_session(payload, project=None, agent='unknown'):
    """Whether this prompt will likely be its session's first task start. A hint
    for reading ahead only: `boundary_query` decides, under its lock."""
    from host.client import state_path
    if (not isinstance(payload.get('session_id'), str) or not payload['session_id']
            or skip_reason(payload.get('prompt') or payload.get('user_prompt') or '')):
        return False
    return not boundary_path(state_path() / 'automatic-boundaries', payload, project, agent).exists()


# Longest wait for another hook of the same session to read or write its state.
HOLD_SECONDS = 5


def _hold(path):
    """The session's state file, locked until it is closed, and what it says.
    No file while an earlier prompt is still asking: it keeps the lock until its
    text is out, and nobody waits for that (EX-301)."""
    import fcntl
    deadline = time.monotonic() + HOLD_SECONDS
    while True:
        state = open(os.open(path, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600), 'rb+', buffering=0)
        try:
            info = os.fstat(state.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077 or info.st_size > 1024:
                raise ValueError('unsafe boundary state')
            try:
                fcntl.flock(state, fcntl.LOCK_EX | fcntl.LOCK_NB)
                locked = True
            except BlockingIOError:
                locked = False
            try:
                value = json.loads(state.read())
            except ValueError:
                value = None  # New, or cut off while it was written: nothing was shown.
            if locked and path.exists() and os.path.samestat(path.lstat(), info):
                return state, value
            if not locked and isinstance(value, dict) and value.get('shown') == 0:
                state.close()
                return None, value
        except BaseException:
            state.close()
            raise
        state.close()
        if time.monotonic() >= deadline:
            raise ValueError('busy boundary state')
        time.sleep(0.01)


def _write_boundary(state, value):
    """"Asked, not shown". What cannot be written is left empty, which reads as
    never asked."""
    raw = json.dumps(value).encode()
    try:
        if os.pwrite(state.fileno(), raw, 0) != len(raw):
            raise OSError('short write')
        os.ftruncate(state.fileno(), len(raw))
        os.fsync(state.fileno())
    except OSError:
        os.ftruncate(state.fileno(), 0)
        raise


def settle_task(payload, shown):
    """The end of a prompt that asked for its task's briefing. `shown`: the text
    is out, or there was nothing to show. Anything else, also a stopped hook,
    leaves the task open and the next prompt asks again (EX-301)."""
    state, value = payload.pop('_boundary', None) or (None, None)
    if state is None:
        return  # An ordinary prompt of a task that had its briefing.
    try:
        if shown:  # Only the last digit, in place: it needs no room on the disk.
            os.pwrite(state.fileno(), b'1', len(json.dumps(value)) - 2)
    except OSError:
        pass  # Rather one briefing too many than one too few.
    finally:
        state.close()


def _boundary_query(payload, project=None, agent='unknown', changed=changed_files):
    """R-6: one attempt per session/task boundary, never per ordinary prompt.

    State contains only identity hashes. Holding the private file lock from
    before the attempt is recorded until its text is out prevents simultaneous
    hook processes from injecting twice. Failure is an explicit skip. The state
    says "asked, not shown" until `settle_task`; a prompt that finds it so, and
    nobody asking any more, asks again: once per prompt, never in a loop.
    """
    startup = payload.get('hook_event_name') == 'SessionStart'
    prompt = payload.get('first_prompt') if startup else None
    prompt = prompt or payload.get('prompt') or payload.get('user_prompt') or ''
    if startup and not prompt:
        unit = payload.get('board_unit_id') or payload.get('unit_id')
        title = payload.get('board_unit_title') or payload.get('task_title')
        if isinstance(unit, str) and isinstance(title, str) and unit.strip() and title.strip():
            prompt = 'Work on board card ' + unit + ': ' + title
        else:
            return 'Automatic memory skipped', 'skip_awaiting_task'
    reason = skip_reason(prompt)
    if reason:
        return 'Automatic memory skipped', 'skip_' + reason
    session = payload.get('session_id')
    if not isinstance(session, str) or not session:
        return 'Automatic memory skipped', 'skip_missing_session'
    # Only the branch identifies a task. The changed files, which can be slow to
    # read, are left until this is known to be a task start (EX-299).
    local = branch_context(dict(payload, prompt=prompt))
    launch = CARD_LAUNCH.search(prompt[:8000])
    unit = local.get('board_unit_id') or local.get('unit_id')
    explicit_unit = isinstance(unit,str) and bool(re.fullmatch(r'[A-Za-z][A-Za-z0-9]*-\d+(?:-[A-Za-z0-9-]+)?',unit)) or launch is not None
    if not isinstance(unit, str) or not re.fullmatch(r'[A-Za-z][A-Za-z0-9]*-\d+(?:-[A-Za-z0-9-]+)?',unit):
        unit = launch.group(1).upper() if launch else local['branch'][6:].upper() if re.fullmatch(r'agent/[A-Za-z][A-Za-z0-9]*-\d+',local['branch']) else ''
    task = local.get('task_id')
    task = task if isinstance(task,str) else ''
    explicit_anchor = explicit_unit or bool(task) or bool(local.get('task_title'))
    identity = [project or '', unit.upper(), task if isinstance(task,str) else '',
                '' if unit or task else local['branch'],
                '' if unit or task else local.get('task_title') or '']
    digest = lambda value: hashlib.sha256(json.dumps(value,sort_keys=True).encode()).hexdigest()
    try:
        from host.client import state_path
        root = state_path() / 'automatic-boundaries'
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        info = root.lstat()
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise ValueError('unsafe boundary state')
        path = boundary_path(root, payload, project, agent)
        state, old = _hold(path)
        try:
            key = digest(identity)
            branch_key = digest(local['branch'])
            if old is not None and (not isinstance(old,dict) or old.get('version') != 1 or not isinstance(old.get('task'),str)):
                raise ValueError('invalid boundary state')
            unchanged = bool(old) and (old['task'] == key or (not explicit_anchor and (not local['branch'] or old.get('branch') == branch_key)))
            # An agent waits for its hook, so two prompts of one session hardly
            # ever overlap. If they do, only the first asks, whatever its task.
            if state is None or unchanged and old.get('shown') != 0:  # Older clients write no `shown`.
                return 'Automatic memory skipped', 'skip_task_unchanged'
            source = 'task_change' if old and not unchanged else 'session_task_start' if startup else 'task_start'
            if unchanged:  # Still the task whose briefing was lost, however this prompt names it.
                key, branch_key = old['task'], old.get('branch')
            value = {'version':1,'task':key,'branch':branch_key,'shown':0}
            _write_boundary(state, value)
            payload['_boundary'], state = (state, value), None
            from memory_search_hint import new_task
            new_task(payload, agent)
        finally:
            if state is not None:
                state.close()
        query, _ = context_query(files_context(local, changed), project)
        return query, source
    except (ImportError,OSError,ValueError,TypeError):
        return 'Automatic memory skipped', 'skip_state_unavailable'
