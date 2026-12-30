"""Explicit marks through real client transports, with synthetic receipts only."""
import contextlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import uuid
from unittest.mock import Mock, patch

from host import cli, hook, memory
from tricktic_memory_mcp import call_tool
from test_host import Fixture
from test_agy import AgyFixture, request

PAIR = re.compile(r'memory_item_id=([^, )]+), recall_id=([a-f0-9-]{36})')


class MarkTransports(Fixture):
    def command(self, *args):
        return subprocess.run([sys.executable, str(Path(__file__).parent / 'tricktic-mem'), *args],
                              cwd=self.repo, env=os.environ.copy(), stdin=subprocess.DEVNULL,
                              capture_output=True, text=True, timeout=60)

    def mark(self, item, receipt, verdict='useful'):
        return self.command('mark', item, '--recall-id', receipt, '--verdict', verdict)

    def test_cli_recall_can_be_marked_from_another_process(self):
        recalled = self.command('recall', 'synthetic facts')
        self.assertEqual(recalled.returncode, 0, recalled.stderr)
        pairs = PAIR.findall(recalled.stdout)
        self.assertEqual(len(pairs), 2)
        for (item, receipt), verdict in zip(pairs, ['useful', 'not_useful']):
            marked = self.mark(item, receipt, verdict)
            self.assertEqual(marked.returncode, 0, marked.stderr)
            self.assertIn('Recorded', marked.stdout)
        self.assertEqual([s for s, _ in self.server.feedback], ['project:my-repo', 'global_user'])
        failed = self.mark(pairs[0][0], str(uuid.uuid4()))
        self.assertEqual(failed.returncode, 1)
        self.assertIn('never shown to this caller', failed.stderr)
        self.assertIn('take the one for the label', failed.stderr)
        self.assertNotIn('Recorded', failed.stdout)

    def test_startup_hook_pairs_route_mcp_marks_to_their_origin(self):
        text = hook.session({'cwd': str(self.repo), 'session_id': 'synthetic-startup',
                             'first_prompt':'Work on synthetic project facts',
                             'hook_event_name': 'SessionStart'}, 'claude')
        pairs = PAIR.findall(text)
        self.assertEqual(len(pairs), 2)
        ade = Mock()
        for item, receipt in pairs:
            result = call_tool('memory.mark_useful', {'memory_item_id': item, 'recall_id': receipt,
                               'verdict': 'useful'}, ade, self.repo, False)
            self.assertEqual(result['structuredContent']['mark_useful']['source'], 'explicit.v1')
        ade.rpc.assert_not_called()
        self.assertEqual([s for s, _ in self.server.feedback], ['project:my-repo', 'global_user'])

    def test_mcp_recall_then_mark_and_ade_mark_gets_transport_key(self):
        result = call_tool('recall', {'query': 'synthetic', 'format': 'json'}, None, self.repo, True)
        item = memory.recall_items(result['structuredContent'])[1]
        # The default answer is reading text that still carries both ids.
        text = call_tool('recall', {'query': 'synthetic'}, None, self.repo, True)
        self.assertNotIn('structuredContent', text)
        self.assertIn(f"memory_item_id={item['id']} recall_id=", text['content'][0]['text'])
        marked = call_tool('memory.mark_useful', {'memory_item_id': item['id'],
                           'recall_id': item['recall_id'], 'verdict': 'not_useful'}, None, self.repo, False)
        self.assertEqual(marked['structuredContent']['mark_useful']['helpful_signal'], 'negative')
        ade = Mock()
        ade.rpc.return_value = {'result': {'structuredContent': {'mark_useful': {'helpful_signal': 'positive'}}}}
        args = {'memory_item_id': 'mem_synthetic', 'recall_id': str(uuid.uuid4()), 'verdict': 'useful'}
        call_tool('memory.mark_useful', args, ade, self.repo, False)
        self.assertTrue(ade.rpc.call_args.args[1]['idempotency_key'])
        self.assertNotIn('idempotency_key', args)
        with patch('capture.transport.Client', return_value=ade), contextlib.redirect_stdout(io.StringIO()) as out:
            cli.ade_run(cli.parser().parse_args(['mark', args['memory_item_id'], '--recall-id', args['recall_id']]), self.repo)
        self.assertIn('Recorded positive feedback', out.getvalue())

    def test_briefing_budget_preserves_complete_pairs(self):
        receipt = str(uuid.uuid4())
        found = [{'id': 'mem_synthetic', 'recall_id': receipt, 'title': 'x' * 2000},
                 {'id': 'mem_synthetic', 'recall_id': receipt, 'title': 'Complete qualified context'}] * 30
        text = memory.format_items(found, 'Memory:', 500)
        self.assertLessEqual(len(text), 500)
        self.assertGreater(len(PAIR.findall(text)), 0)
        self.assertEqual(len(PAIR.findall(text)), 1)
        for line in text.splitlines()[1:]:
            self.assertEqual(PAIR.findall(line), [('mem_synthetic', receipt)])
            self.assertTrue(line.endswith(')'))

    def test_context_pack_memory_keeps_receipt_provenance_and_routing(self):
        recalled = memory.recall({'query': 'synthetic'}, self.repo)
        item = memory.items(recalled)[0]
        pack = {'sections': {'experiential_gotchas': {'entries': [{'memory_item_id': item['id'],
            'title': 'x' * 4000, 'provenance': [{'source_kind': 'memory_recall_receipt_v1', 'source_ref': item['recall_id']}]}]},
            'history': {'entries': [{'summary': 'y' * 4000}]}}}
        # Remove the original route, so only the context pack can provide it.
        state = memory._receipts()
        with state.locked():
            state.db.execute('DELETE FROM recall_routes')
        state.close()
        with patch('host.client.HostClient.request', return_value=pack):
            self.assertEqual(memory.context_pack({'text': 'synthetic'}, self.repo), pack)
        text = memory.format_pack(pack, 500)
        self.assertLessEqual(len(text), 500)
        self.assertNotIn(item['id'], text, 'oversized entries are omitted whole, never sliced')
        expanded = memory.format_pack(pack, 10000)
        self.assertIn(item['id'], expanded)
        self.assertIn(item['recall_id'], expanded)
        marked = self.mark(item['id'], item['recall_id'])
        self.assertEqual(marked.returncode, 0, marked.stderr)


class AgyMarks(AgyFixture):
    def test_ephemeral_briefing_can_be_marked_with_cli(self):
        self.write(request(0, 'What do we know about the deploy route?'))
        text = self.hook('PreInvocation', self.payload(self.repo, 1))['injectSteps'][0]['ephemeralMessage']
        pairs = PAIR.findall(text)
        self.assertEqual(len(pairs), 2)
        for item, receipt in pairs:
            result = subprocess.run([sys.executable, str(Path(__file__).parent / 'tricktic-mem'),
                'mark', item, '--recall-id', receipt, '--verdict', 'useful'], cwd=self.repo,
                env=os.environ.copy(), capture_output=True, text=True, timeout=60)
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.server.feedback), 2)
