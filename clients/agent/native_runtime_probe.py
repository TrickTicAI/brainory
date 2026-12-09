"""Read-only Codex hook capability probe; never attaches to a running session.

A fresh app-server loads the specified configuration. Its answer is diagnostic,
not proof of the trust/features loaded by an already-running provider process.
Only initialize, config/read and hooks/list are sent. No hook/model is invoked.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shlex
import signal
import subprocess

EVENTS = {'sessionStart', 'userPromptSubmit'}
SCRIPTS = {'codex_session_hook.py', 'memory_session_hook.py'}


def summarize(config, listed):
    rows = listed.get('data', [])
    hooks = []
    for row in rows:
        for hook in row.get('hooks', []):
            try:
                argv = shlex.split(hook.get('command', ''))
            except ValueError:
                continue
            if (len(argv) >= 2 and Path(argv[0]).name in {'python', 'python3'}
                    and Path(argv[1]).name in SCRIPTS and hook.get('eventName') in EVENTS):
                hooks.append({'event': hook['eventName'], 'enabled': hook.get('enabled') is True,
                              'trust': hook.get('trustStatus') if hook.get('trustStatus') in
                              {'trusted', 'managed', 'untrusted'} else 'unknown',
                              'definition_sha256': hashlib.sha256(hook['command'].encode()).hexdigest()})
    features = config.get('config', {}).get('features', {})
    enabled = features.get('hooks') if isinstance(features.get('hooks'), bool) else None
    errors = not rows or any(row.get('errors') for row in rows)
    complete = len(hooks) == 2 and {h['event'] for h in hooks} == EVENTS
    state = ('unavailable' if errors else 'missing_or_duplicate_handler' if not complete else
             'disabled' if enabled is False or any(not h['enabled'] for h in hooks) else
             'untrusted_or_unknown' if any(h['trust'] not in {'trusted', 'managed'} for h in hooks) else
             'feature_unknown' if enabled is None else 'enabled_trusted')
    return {'contract': 'memory.native-runtime-probe/v1', 'provider': 'codex',
            'observation': 'fresh_diagnostic_process', 'active_runtime_state': 'unavailable',
            'state': state, 'hooks_feature': enabled, 'handlers': hooks}


def probe(binary, home, cwd):
    process = subprocess.Popen([str(binary), 'app-server', '--stdio'], cwd=cwd,
        env={**os.environ, 'CODEX_HOME': str(home)}, stdin=subprocess.PIPE,
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    def rpc(sequence, method, params):
        process.stdin.write(json.dumps({'id': sequence, 'method': method, 'params': params}) + '\n')
        process.stdin.flush()
        for _ in range(100):
            line = process.stdout.readline(2 * 1024 * 1024)
            if not line.endswith('\n'):
                raise ValueError('unavailable')
            response = json.loads(line)
            if response.get('id') == sequence:
                if 'error' in response:
                    raise ValueError('unavailable')
                return response['result']
        raise ValueError('unavailable')
    try:
        rpc(1, 'initialize', {'clientInfo': {'name': 'memory-native-readonly-probe', 'version': '1'},
                              'capabilities': {'experimentalApi': True}})
        config = rpc(2, 'config/read', {'includeLayers': False})
        listed = rpc(3, 'hooks/list', {'cwds': [str(cwd)]})
        return summarize(config, listed)
    finally:
        process.terminate()
        try:
            process.wait(timeout=1)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        process.stdin.close()
        process.stdout.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', required=True, type=Path)
    parser.add_argument('--codex-home', required=True, type=Path)
    parser.add_argument('--cwd', required=True, type=Path)
    args = parser.parse_args()
    def timeout(*_):
        raise TimeoutError()
    signal.signal(signal.SIGALRM, timeout)
    signal.alarm(10)
    try:
        result = probe(args.binary, args.codex_home, args.cwd)
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        result = {'contract': 'memory.native-runtime-probe/v1', 'provider': 'codex',
                  'observation': 'fresh_diagnostic_process', 'active_runtime_state': 'unavailable',
                  'state': 'unavailable'}
    finally:
        signal.alarm(0)
    print(json.dumps(result, sort_keys=True))


if __name__ == '__main__':
    main()
