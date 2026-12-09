import unittest
import json
import os
from pathlib import Path
import tempfile
from native_runtime_probe import probe
from native_runtime_probe import summarize


class RuntimeProbeTests(unittest.TestCase):
    def report(self, *, enabled=True, trust='trusted', handlers=True, feature=True):
        rows = [{'eventName': event, 'command': 'python3 /private/codex_session_hook.py',
                 'enabled': enabled, 'trustStatus': trust}
                for event in ('sessionStart', 'userPromptSubmit')] if handlers else []
        return summarize({'config': {'features': {'hooks': feature}}}, {'data': [{'hooks': rows}]})

    def test_enabled_disabled_untrusted_absent_and_unknown(self):
        for args, expected in (({}, 'enabled_trusted'), ({'enabled': False}, 'disabled'),
                ({'feature': False}, 'disabled'), ({'trust': 'untrusted'}, 'untrusted_or_unknown'),
                ({'handlers': False}, 'missing_or_duplicate_handler'),
                ({'feature': None}, 'feature_unknown')):
            with self.subTest(args=args):
                report = self.report(**args)
                self.assertEqual(report['state'], expected)
                self.assertEqual(report['active_runtime_state'], 'unavailable')
                self.assertNotIn('/private', str(report))

    def test_probe_sends_only_read_only_supported_methods(self):
        with tempfile.TemporaryDirectory() as root:
            home = Path(root)
            binary = home / 'fake-codex'
            binary.write_text("""#!/usr/bin/env python3
import json, sys
from pathlib import Path
for line in sys.stdin:
    request=json.loads(line)
    method=request['method']
    with Path('methods.jsonl').open('a') as stream:
        stream.write(json.dumps(method)+'\\n')
    if method=='initialize': result={}
    elif method=='config/read': result={'config':{'features':{'hooks':False}}}
    elif method=='hooks/list': result={'data':[{'hooks':[]}]}
    else: raise RuntimeError('unexpected mutation')
    print(json.dumps({'id':request['id'],'result':result}),flush=True)
""")
            binary.chmod(0o700)
            report = probe(binary, home, home)
            methods = [json.loads(line) for line in (home / 'methods.jsonl').read_text().splitlines()]
            self.assertEqual(methods, ['initialize', 'config/read', 'hooks/list'])
            self.assertEqual(report['observation'], 'fresh_diagnostic_process')
            self.assertEqual(report['active_runtime_state'], 'unavailable')

    def test_absent_interface_is_not_installation_or_invocation_evidence(self):
        report = summarize({}, {})
        self.assertEqual(report['state'], 'unavailable')
        self.assertNotIn('invoked', report)


if __name__ == '__main__':
    unittest.main()
