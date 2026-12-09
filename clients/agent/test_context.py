"""Private client homes, real temporary Git worktrees and isolated loopback HTTP."""
import json
from unittest.mock import patch
from context.client import ContextClient
from capture.transport import ClientError
from test_capture import Fixture, Server


class ContextServer(Server):
    def do_POST(self):
        if not any(self.path.endswith(p) for p in ('/context-pack', '/context/deliveries', '/context/task-ready-evidence')):
            return super().do_POST()
        s = self.server
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        s.requests.append((self.path, body, dict(self.headers)))
        if s.mode == 'off' or s.erased:
            self.send_error(403)
            return
        if self.path.endswith('/context-pack'):
            result = dict(schema_version='task-context-pack/v1', pack_id='ctxpack_fixture', reference_snapshot=dict(repository=body['repository']), budget=dict(used_tokens=1))
        elif self.path.endswith('/context/deliveries'):
            if s.fail_delivery:
                self.send_error(503)
                return
            result = dict(body, receipt_id=self.headers['Idempotency-Key'], injected=True)
        else:
            first = next((e['sequence'] for e in body['events'] if e['kind'] == 'mutation'), None)
            result = dict(evidence=body, eligible=body['transcript_complete_through_first_edit'] and first is not None and first > 3)
        raw = json.dumps(result).encode()
        self.send_response(200)
        self.send_header('Content-Length', str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)


class ContextTests(Fixture):
    def setUp(self):
        super().setUp()
        self.server.RequestHandlerClass = ContextServer

    def client_context(self):
        return ContextClient(self.client, str(self.repo))

    def test_http_composition_delivery_and_ordered_evidence_in_read_only(self):
        self.server.mode = 'read_only'
        c = self.client_context()
        pack = c.compose(dict(kind='free_text', text='Fixture task'), 'fixture-key', 'fixture')
        receipt = c.delivered(pack['pack_id'], 3, 'managed_launch')
        result = c.evidence(receipt, [dict(sequence=5, kind='mutation', tool_name='apply_patch')], True)
        self.assertTrue(result['eligible'])
        requests = [r for r in self.server.requests if '/context' in r[0]]
        self.assertEqual(len(requests), 3)
        for _, body, headers in requests:
            self.assertEqual(body['source_id'], self.entry['source_id'])
            self.assertEqual(body['observation_id'], self.entry['observation_id'])
            self.assertEqual(headers['X-Memory-Binding'], self.config['binding_id'])
            self.assertTrue(headers['Idempotency-Key'])
        self.assertFalse(self.server.delivered, 'recall and observed delivery create no learned handoff')

    def test_reused_checkout_or_changed_commit_denies_before_send(self):
        c = self.client_context()
        self.git('-c', 'user.email=fixture@example.invalid', '-c', 'user.name=Fixture', 'commit', '--allow-empty', '-qm', 'different')
        with patch.object(self.client, 'request') as request:
            with self.assertRaises(ClientError):
                c.delivered('ctxpack_fixture', 0)
            request.assert_not_called()

    def test_parallel_worktree_is_not_canonical_context(self):
        other = self.home/'other'
        self.git('worktree', 'add', '-q', '--detach', str(other))
        with self.assertRaises(ClientError):
            ContextClient(self.client, str(other))

    def test_late_composition_response_is_rechecked(self):
        c = self.client_context()
        def request(*args):
            self.config['workspaces'][str(self.repo)]['observation_id'] = 'changed'
            return dict(schema_version='task-context-pack/v1', pack_id='ctxpack_fixture', reference_snapshot=dict(repository='fixture'), budget=dict(used_tokens=1))
        with patch.object(self.client, 'request', side_effect=request):
            with self.assertRaises(ClientError):
                c.compose(dict(kind='free_text', text='fixture'), 'key', 'fixture')

    def test_http_failed_delivery_and_off_never_fabricate_receipt(self):
        c = self.client_context()
        self.server.fail_delivery = True
        with self.assertRaises(ClientError):
            c.delivered('ctxpack_fixture', 1)
        self.server.fail_delivery = False
        self.server.mode = 'off'
        with self.assertRaises(ClientError):
            c.compose(dict(kind='free_text', text='fixture'), 'key', 'fixture')

    def test_delivery_ack_only_after_observed_injection(self):
        c = self.client_context()
        calls = []
        def inject(pack):
            calls.append(pack['pack_id'])
            self.assertFalse(any(p.endswith('/context/deliveries') for p, _, _ in self.server.requests))
            return True
        pack, receipt = c.inject(dict(kind='free_text', text='fixture'), 'key', 'fixture', inject, 3)
        self.assertEqual(calls, [pack['pack_id']])
        self.assertTrue(receipt['injected'])
        before = len(self.server.requests)
        with self.assertRaises(ClientError):
            c.inject(dict(kind='free_text', text='fixture'), 'other-key', 'fixture', lambda _: False, 4)
        self.assertEqual(len(self.server.requests), before+1, 'failed injection only composed a pack')

    def test_real_first_edit_keeps_evidence_identity_but_denies_new_injection(self):
        c = self.client_context()
        pack = c.compose(dict(kind='free_text', text='Fixture task'), 'fixture-key', 'fixture')
        receipt = c.delivered(pack['pack_id'], 3, 'prompt')
        (self.repo/'changed.txt').write_text('Synthetic first edit')
        result = c.evidence(receipt, [dict(sequence=5, kind='mutation', tool_name='apply_patch', target='changed.txt')], True)
        self.assertTrue(result['eligible'])
        with self.assertRaises(ClientError):
            c.delivered(pack['pack_id'], 6)
        self.config['workspaces'][str(self.repo)]['observation_id'] = 'reused-observation'
        with self.assertRaises(ClientError):
            c.evidence(receipt, [dict(sequence=5, kind='mutation', tool_name='apply_patch')], True)

    def test_duplicate_sequence_and_secret_evidence_rejected(self):
        c = self.client_context()
        receipt = dict(pack_id='ctxpack_fixture', receipt_id=self.source, source_id=self.source, observation_id=self.entry['observation_id'])
        events = [dict(sequence=1, kind='mutation', tool_name='apply_patch')]*2
        with self.assertRaises(ClientError):
            c.evidence(receipt, events, True)
        with self.assertRaises(ClientError):
            c.evidence(receipt, [dict(sequence=1, kind='mutation', tool_name='apply_patch', target='password=do-not-retain')], True)


if __name__ == '__main__':
    import unittest
    unittest.main()
