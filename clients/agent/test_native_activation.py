"""Owner activation controls in a temporary home; no service or provider calls."""
import datetime
import json
import os
from pathlib import Path
import tempfile
import types
import unittest
from unittest.mock import patch

import native_evidence as evidence


class ActivationTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.home = Path(self.temp.name)
        self.config = self.home / '.config/tricktic-memory/native-evidence.json'
        self.config.parent.mkdir(parents=True, mode=0o700)
        self.config.parent.parent.chmod(0o700)
        self.journal = self.home / 'journal.jsonl'
        self.journal.touch(mode=0o600)
        self.value = dict(version=1, journal=str(self.journal), providers=['codex'],
                          started_at=1000, expires_at=1300)
        env = patch.dict(os.environ, {'HOME': str(self.home)})
        env.start()
        self.addCleanup(env.stop)
        os.environ.pop('TRICKTIC_MEMORY_NATIVE_EVIDENCE', None)
        clock = patch.object(evidence, 'datetime', types.SimpleNamespace(
            timezone=datetime.timezone, datetime=types.SimpleNamespace(
                now=lambda _: datetime.datetime.fromtimestamp(1100, datetime.timezone.utc))))
        clock.start()
        self.addCleanup(clock.stop)
        self.addCleanup(evidence.finish)

    def save(self):
        self.config.write_text(json.dumps(self.value))
        self.config.chmod(0o600)

    def invoke(self, provider='codex'):
        evidence.start({'hook_event_name': 'UserPromptSubmit'}, provider)
        evidence.finish()
        return [json.loads(x) for x in self.journal.read_text().splitlines()]

    def test_next_callback_observes_activation_and_expiry_without_provider_restart(self):
        self.assertEqual(self.invoke(), [])
        self.save()
        self.assertEqual([x['stage'] for x in self.invoke()], ['invoked', 'returned'])
        self.value['expires_at'] = 1050
        self.save()
        self.assertEqual(len(self.invoke()), 2)

    def test_provider_scope_and_explicit_environment_off(self):
        self.save()
        self.assertEqual(self.invoke('claude'), [])
        with patch.dict(os.environ, {'TRICKTIC_MEMORY_NATIVE_EVIDENCE': ''}):
            self.assertEqual(self.invoke(), [])
        self.assertEqual(len(self.invoke()), 2)

    def test_unsafe_or_unbounded_activation_is_inert(self):
        for mode in ('public', 'future', 'too_long', 'bad_provider', 'relative', 'extra', 'malformed', 'hardlink', 'symlink', 'unsafe_parent'):
            with self.subTest(mode=mode):
                self.value = dict(version=1, journal=str(self.journal), providers=['codex'],
                                  started_at=1000, expires_at=1300)
                self.config.unlink(missing_ok=True)
                self.config.parent.chmod(0o700)
                self.save()
                if mode == 'public':
                    self.config.chmod(0o644)
                elif mode == 'malformed':
                    self.config.write_text('{')
                elif mode in ('hardlink', 'symlink'):
                    target = self.home / mode
                    self.config.rename(target)
                    if mode == 'symlink':
                        self.config.symlink_to(target)
                    else:
                        os.link(target, self.config)
                elif mode == 'unsafe_parent':
                    self.config.parent.chmod(0o777)
                else:
                    if mode == 'future': self.value['started_at'] = 1200
                    if mode == 'too_long': self.value['expires_at'] = 1000 + 7 * 86400 + 1
                    if mode == 'bad_provider': self.value['providers'] = ['any']
                    if mode == 'relative': self.value['journal'] = 'journal.jsonl'
                    if mode == 'extra': self.value['unbounded'] = True
                    self.save()
                self.assertEqual(self.invoke(), [])


if __name__ == '__main__':
    unittest.main()
