import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from host.instructions import fingerprint, fingerprints
from host import hook, memory
from test_host import Fixture


class Fingerprints(unittest.TestCase):
    def test_loaded_instructions_and_explicit_includes_are_content_free(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            text = 'Keep database backups encrypted with managed keys.'
            (root / 'AGENTS.md').write_text('@rules.md\n[Reference only](unloaded.md)\n')
            (root / 'rules.md').write_text(text + '\n@AGENTS.md\n')
            (root / 'unloaded.md').write_text('Never send this unrelated fact to a service.')
            hashes = fingerprints(root)
            self.assertIn(fingerprint(text), hashes)
            self.assertNotIn(fingerprint((root / 'unloaded.md').read_text()), hashes)
            self.assertTrue(all(len(value) == 64 for value in hashes))
            self.assertEqual(fingerprint(text), fingerprint('KEEP database backups encrypted with managed keys'))

    def test_empty_recall_has_no_header_or_json_fallback(self):
        self.assertEqual(memory.format_items([], 'Relevant memory:'), '')


class HookPrecision(Fixture):
    def test_all_automatic_events_use_fingerprints_and_no_item_quota(self):
        (self.repo / 'AGENTS.md').write_text('Keep database backups encrypted with managed keys.')
        for event, source in [('SessionStart', 'startup'), ('SessionStart', 'resume'),
                              ('SessionStart', 'compact'), ('SessionStart', 'clear'),
                              ('UserPromptSubmit', None)]:
            payload = {'cwd': str(self.repo), 'session_id': 'synthetic-session',
                       'hook_event_name': event, 'source': source,
                       'prompt': 'Work on EX-74 database backup encryption'}
            with patch('host.memory.recall', return_value={'result': {'structuredContent': {}}}) as recall:
                self.assertIsNone(hook.session(payload, 'claude'))
                args = recall.call_args.args[0]
                self.assertTrue(args['automatic'])
                self.assertTrue(args['chooser_excerpt'])
                self.assertNotIn('max_items', args['budget'])
                # EX-170: each of the two scopes gets half, and after the standing
                # reserve (at most half of that, plus 128) three memory lines fit.
                # A line is at most 180 characters of text and about 100 of ids.
                self.assertGreaterEqual(args['budget']['max_chars'] // 2 // 2 - 128, 3 * 280)
                self.assertIn(fingerprint('Keep database backups encrypted with managed keys.'), args['instruction_fingerprints'])

    def test_excerpt_opt_in_uses_call_metadata_and_keeps_the_legacy_arguments(self):
        from host.client import HostClient
        client = HostClient('project:fixture', {'url': 'http://localhost'})
        for automatic, opt_in in [(True, True), (True, False), (False, True)]:
            args = {'query': 'test', 'automatic': automatic, 'chooser_excerpt': opt_in}
            with patch.object(client, 'request', return_value={}) as request:
                client._rpc('recall', args, True)
                params = request.call_args.args[1]['params']
            self.assertEqual(params['arguments'], {'query': 'test', 'automatic': automatic})
            self.assertEqual(params.get('_meta'), {'tricktic.memory/chooser-excerpt': 'v1'}
                             if automatic and opt_in else None)

    def test_compaction_history_does_not_cut_delivered_feedback_ids(self):
        import uuid
        receipt = str(uuid.uuid4())
        found = [{'id': 'mem_synthetic_' + str(i), 'title': 'x' * 180} for i in range(20)]
        reply = {'result': {'structuredContent': {'recall': {'recall_id': receipt, 'items': found}}}}
        with patch('host.memory.recall', return_value=reply), patch('host.capture.recent_prompts', return_value=['Earlier question']):
            text = hook.session({'cwd': str(self.repo), 'session_id': 'synthetic-session',
                                 'first_prompt':'Repair the backup encryption',
                                 'hook_event_name': 'SessionStart', 'source': 'compact'}, 'claude')
        self.assertIn('Earlier question', text)
        self.assertIn('memory_item_id=mem_synthetic_19, recall_id=' + receipt + ')', text)
        self.assertEqual(text.count('recall_id=' + receipt), 20)

    def test_old_receipts_survive_more_than_256_lookups_and_session_changes(self):
        import uuid
        receipt = str(uuid.uuid4())
        memory.remember_receipt('project:my-repo', {'recall_id': receipt, 'memory_item_ids': ['mem_old']})
        for _ in range(260):
            memory.remember_receipt('project:my-repo', {'recall_id': str(uuid.uuid4()), 'memory_item_ids': []})
        self.assertEqual(memory._receipt_scope(receipt, 'mem_old'), 'project:my-repo')
        self.assertIsNone(memory._receipt_scope(receipt, 'mem_wrong'))
