"""One home with separate global and two project credentials; no live service."""
import copy
import json
import os
from pathlib import Path
import tempfile
import time
import unittest
import uuid
from unittest.mock import patch
from capture.transport import Client, ClientError
from capture.profiles import CONTRACT
from capture.state import State
from installer import main
import test_installer


def uid(): return str(uuid.uuid4())


class ProfileTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.home = Path(self.temp.name)
        self.path = self.home / 'config.json'
        self.a, self.b, self.g = uid(), uid(), uid()
        common = {k: uid() for k in ('tenant_id', 'installation_id', 'authority_id', 'upstream_owner_id')}
        self.root = {'version': 2, 'legacy_binding': self.a, 'profiles': {}}
        self.scopes = {}
        for binding, project in ((self.a, 'A'), (self.b, 'B'), (self.g, None)):
            self.root['profiles'][binding] = {'version': 1, 'binding_id': binding, 'client_id': uid(), 'credential_id': uid(),
                'token': 'rsm_' + binding, 'url': 'https://example.invalid', 'workspaces': {project: {}} if project else {}}
            self.scopes[binding] = {**common, 'binding_id': binding, 'actor_kind': 'agent', 'actor_id': uid(),
                'scope_type': 'project' if project else 'global_user', 'repository_id': uid() if project else None,
                'read_only': not project, 'authority_epoch': 1, 'upstream_project_id': project or common['upstream_owner_id']}
        self.fence = {'policy_epochs': [1], 'permission_revision': 1, 'deletion_watermark': 0, 'mode': 'read_only', 'paused': False}
        self.calls = []
        self.receipts = {b: uid() for b in self.scopes}
        self.items = {b: uid() for b in self.scopes}
        self.save()
        for mock in (patch.dict(os.environ, {'REMOTE_SESSION_MEMORY_CONFIG': str(self.path), 'REMOTE_SESSION_MEMORY_STATE': str(self.home / 'spool')}),
                     patch.object(Client, 'request', lambda client, *a, **kw: self.request(client, *a, **kw)),
                     patch('capture.collector.workspace', self.workspace)):
            mock.start()
            self.addCleanup(mock.stop)

    def save(self):
        self.path.write_text(json.dumps(self.root))
        self.path.chmod(0o600)

    def workspace(self, config, cwd):
        if cwd not in config.get('workspaces', {}): raise ClientError('unverified_workspace')
        return {'repository_id': self.scopes[config['binding_id']]['repository_id']}

    def request(self, client, path, body=None, key=None):
        if path == "/recall-events":
            raise ClientError("not_found", False, 404)
        client.assert_current()
        b = client.config['binding_id']
        self.calls.append((b, path, copy.deepcopy(body)))
        if path == '/binding': return {'scope': copy.deepcopy(self.scopes[b]), 'expires_at': time.time() + 30}
        if path == '/controls/capabilities': return {'scope': copy.deepcopy(self.scopes[b]), 'fence': copy.deepcopy(self.fence), 'expires_at': time.time() + 30}
        if path == '/mcp':
            if body['params']['name'] != 'recall': return {'result': {'content': []}}
            data = {'recall_id': self.receipts[b], 'event_id': self.receipts[b], 'memory_item_ids': [self.items[b]],
                    'items': [{'id': self.items[b], 'sources': [{'id': uid()}]}], 'snapshot': {'fixture': b}, 'reranking': {'mode': 'fixture'}}
            return {'jsonrpc': '2.0', 'id': 1, 'result': {'content': [{'type': 'text', 'text': b}], 'structuredContent': {'event_id': self.receipts[b], 'recall': data}}}
        raise AssertionError(path)

    def test_a_global_b_global_preserve_receipts_metadata_and_spools(self):
        a = Client(cwd='A')
        result = a.rpc('recall', {'query': 'hello', 'workspace_id': 'A', 'observation_id': uid(), 'session_id': 'A'})['result']['structuredContent']
        self.assertEqual(result['contract'], CONTRACT)
        self.assertEqual([r['binding_id'] for r in result['results']], [self.a, self.g])
        for leg in result['results']:
            self.assertEqual(leg['result']['structuredContent']['recall']['snapshot'], {'fixture': leg['binding_id']})
        calls = [c for c in self.calls if c[1] == '/mcp']
        self.assertNotIn('workspace_id', calls[1][2]['params']['arguments'])
        self.assertEqual(calls[1][2]['params']['arguments']['session_id'], 'A')
        self.assertEqual(a.state_root(), self.home / 'spool')
        b = Client(cwd='B')
        self.assertNotEqual(a.state_root(), b.state_root())
        self.assertEqual([r['binding_id'] for r in b.rpc('recall', {'query': 'hi'})['result']['structuredContent']['results']], [self.b, self.g])
        self.assertNotIn('recall_id', result)

    def test_unattested_workspace_global_recall_only_ambiguous_project_denied(self):
        client = Client(cwd='unknown')
        self.assertEqual(client.config['binding_id'], self.g)
        self.assertEqual(len(client.rpc('recall', {'query': 'preferences'})['result']['structuredContent']['results']), 1)
        with self.assertRaises(ClientError): client.rpc('remember', {'idempotency_key': uid()})
        with self.assertRaises(ClientError): client.rpc('recall', {'query': 'hello', 'scope': {'type': 'project', 'id': 'A'}})
        self.root['profiles'][self.b]['workspaces'] = {'A': {}}
        self.save()
        with self.assertRaises(ClientError): Client(cwd='A')

    def test_cross_owner_origin_epoch_and_owner_bearer_are_denied(self):
        for field, value in (('upstream_owner_id', uid()), ('authority_epoch', 2), ('actor_kind', 'owner')):
            old = self.scopes[self.g][field]
            self.scopes[self.g][field] = value
            with self.assertRaises(ClientError): Client(cwd='A')
            self.scopes[self.g][field] = old
        self.root['profiles'][self.g]['url'] = 'https://different.invalid'
        self.save()
        with self.assertRaises(ClientError): Client(cwd='A')
        self.assertFalse(any(c[1] == '/mcp' for c in self.calls))

    def test_rotate_revoke_does_not_fence_sibling(self):
        a, b = Client(cwd='A'), Client(cwd='B')
        self.root['profiles'][self.a]['token'] = 'rsm_rotated'
        self.save()
        with self.assertRaises(ClientError): a.assert_current()
        b.assert_current()
        del self.root['profiles'][self.a]
        self.save()
        b.assert_current()
        with self.assertRaises(ClientError): a.assert_current()

    def test_feedback_exact_receipt_no_project_fallback_for_global(self):
        a = Client(cwd='A')
        a.rpc('recall', {'query': 'hello'})
        args = {'recall_id': self.receipts[self.a], 'memory_item_id': self.items[self.a], 'verdict': 'useful', 'idempotency_key': uid()}
        a.rpc('memory.mark_useful', args)
        self.assertEqual(self.calls[-1][0], self.a)
        with self.assertRaises(ClientError): Client(cwd='B').rpc('memory.mark_useful', args)
        args.update(recall_id=self.receipts[self.g], memory_item_id=self.items[self.g])
        count = sum(c[1] == '/mcp' for c in self.calls)
        with self.assertRaises(ClientError): a.rpc('memory.mark_useful', args)
        self.assertEqual(count, sum(c[1] == '/mcp' for c in self.calls))

    def test_feedback_survives_credential_rotation_but_never_uses_other_binding(self):
        a = Client(cwd='A')
        a.rpc('recall', {'query': 'hello'})
        args = {'recall_id': self.receipts[self.a], 'memory_item_id': self.items[self.a], 'verdict': 'not_useful', 'idempotency_key': uid()}
        self.root['profiles'][self.a]['credential_id'] = uid()
        self.root['profiles'][self.a]['token'] = 'rsm_rotated'
        self.save()
        Client(cwd='A').rpc('memory.mark_useful', args)
        self.assertEqual(self.calls[-1][0], self.a)
        with self.assertRaises(ClientError):
            Client(cwd='B').rpc('memory.mark_useful', args)

    def test_global_feedback_requires_its_own_current_capability(self):
        self.scopes[self.g]['read_only'] = False
        self.scopes[self.g]['capabilities'] = ['recall', 'memory.mark_useful']
        a = Client(cwd='A')
        a.rpc('recall', {'query': 'hello'})
        args = {'recall_id': self.receipts[self.g], 'memory_item_id': self.items[self.g], 'verdict': 'not_useful', 'idempotency_key': uid()}
        a.rpc('memory.mark_useful', args)
        self.assertEqual(self.calls[-1][0], self.g)
        with self.assertRaises(ClientError):
            a.global_profiles[0]._rpc('remember', {'idempotency_key':uid()})

    def test_wrong_repository_attestation_is_denied(self):
        with patch('capture.collector.workspace', return_value={'repository_id': uid()}):
            with self.assertRaises(ClientError): Client(cwd='A')

    def test_prior_leg_revoked_during_global_response_is_not_published(self):
        a = Client(cwd='A')
        original = self.request
        def request(client, path, body=None, key=None):
            result = original(client, path, body, key)
            if path == '/mcp' and client.config['binding_id'] == self.g:
                self.root['profiles'][self.a]['token'] = 'rsm_revoked'
                self.save()
            return result
        with patch.object(Client, 'request', request):
            with self.assertRaises(ClientError): a.rpc('recall', {'query': 'hello'})
        self.assertFalse((a.state_root() / 'state.sqlite3').exists())

    def test_same_token_workspace_repair_invalidates_long_lived_client(self):
        a = Client(cwd='A')
        self.root['profiles'][self.a]['workspaces'] = {'B': {}}
        self.save()
        with self.assertRaises(ClientError): a.assert_current()

    def test_rpc_failure_preserves_safe_code_without_publishing_prior_leg(self):
        original = self.request
        for failing in (self.a, self.g):
            for code, reason, retryable in (("provider_timeout", "provider_timeout", True),
                    ("capability_denied", "capability_denied", False),
                    ("private upstream detail", "internal", True)):
                with self.subTest(binding=failing, code=code):
                    self.calls.clear()
                    client = Client(cwd='A')
                    def request(leg, path, body=None, key=None):
                        result = original(leg, path, body, key)
                        if path == '/mcp' and leg.config['binding_id'] == failing:
                            return {'jsonrpc': '2.0', 'id': 1, 'error': {'code': -32000,
                                'message': 'private upstream detail', 'data': {'code': code}}}
                        return result
                    with patch.object(Client, 'request', request):
                        with self.assertRaises(ClientError) as caught:
                            client.rpc('recall', {'query': 'hello', 'automatic': False})
                    self.assertEqual(caught.exception.reason, reason)
                    self.assertEqual(caught.exception.retryable, retryable)
                    self.assertNotIn('private upstream detail', str(caught.exception))
                    self.assertEqual([b for b, path, _ in self.calls if path == '/mcp'],
                                     [self.a] if failing == self.a else [self.a, self.g])
                    for leg in [client] + client.global_profiles:
                        self.assertFalse((leg.state_root() / 'state.sqlite3').exists())

    def test_implicit_deliberate_pair_uses_five_project_slots(self):
        a = Client(cwd='A')
        for opts, expected in [({}, [5, 3]), ({"budget": {}}, [4, 4]),
                               ({"automatic": True}, [None, None])]:
            with self.subTest(opts=opts):
                self.calls.clear()
                a.rpc('recall', {'query': 'hello', **opts})
                caps = [body['params']['arguments']['budget'].get('max_items')
                        for _, path, body in self.calls if path == '/mcp']
                self.assertEqual(caps, expected)

    def test_budget_split_and_explicit_scope_filter_are_not_widened(self):
        a = Client(cwd='A')
        a.rpc('recall', {'query': 'hello', 'budget': {'max_items': 5, 'max_tokens': 100}})
        calls = [c[2]['params']['arguments']['budget'] for c in self.calls if c[1] == '/mcp']
        self.assertEqual(sum(c['max_items'] for c in calls), 5)
        self.assertEqual(sum(c['max_tokens'] for c in calls), 100)
        self.calls.clear()
        result = a.rpc('recall', {'query': 'hello', 'scope': {'type': 'project', 'id': 'A'}, 'budget': {'max_items': 1}})
        self.assertEqual(len(result['result']['structuredContent']['results']), 1)
        self.assertEqual([c[0] for c in self.calls if c[1] == '/mcp'], [self.a])
        with self.assertRaises(ClientError): a.rpc('recall', {'query': 'hello', 'scope': {'type': 'project', 'id': 'B'}})

    def test_profile_outbox_replay_never_reads_sibling_rows(self):
        a, b = Client(cwd='A'), Client(cwd='B')
        first, second = State(a.state_root()), State(b.state_root())
        try:
            source = uid()
            with first.locked():
                first.enqueue(source, {'generation': uid(), 'start': 0, 'end': 1, 'phase': 'capture'})
            with second.locked():
                self.assertEqual(second.drain(b), 0)
            self.assertEqual(first.db.execute('SELECT count(*) FROM outbox').fetchone()[0], 1)
            self.assertFalse(any(c[1] == '/working-set-handoff' for c in self.calls))
        finally:
            first.close()
            second.close()

    def test_expired_global_profile_degrades_only_its_own_leg(self):
        self.root['profiles'][self.g]['expires_at'] = int(time.time()) - 1
        self.save()
        a = Client(cwd='A')
        self.assertEqual(a.config['binding_id'], self.a)
        self.assertEqual(a.global_profiles, [])
        self.assertEqual(a.degraded_profiles, [{'binding_id': self.g, 'reason': 'credential_expired'}])
        self.assertFalse(any(c[0] == self.g for c in self.calls))
        result = a.rpc('recall', {'query': 'hello'})['result']['structuredContent']
        self.assertEqual([r['binding_id'] for r in result['results']], [self.a])
        self.assertEqual(a.request('/controls/capabilities')['fence'], self.fence)
        # Outside an attested project nothing is left; the cause is named.
        with self.assertRaises(ClientError) as raised: Client(cwd='unknown')
        self.assertEqual(raised.exception.reason, 'credential_expired')

    def test_denied_global_grant_degrades_but_project_denial_stays_fatal(self):
        serve = self.request
        def request(client, path, body=None, key=None):
            if client.config['binding_id'] == denied and path == '/binding':
                raise ClientError('capability_denied', False, 403)
            return serve(client, path, body, key)
        self.request = request
        denied = self.g
        a = Client(cwd='A')
        self.assertEqual(a.degraded_profiles, [{'binding_id': self.g, 'reason': 'capability_denied'}])
        self.assertEqual(len(a.rpc('recall', {'query': 'hello'})['result']['structuredContent']['results']), 1)
        denied = self.a
        with self.assertRaises(ClientError): Client(cwd='A')
        # A lapsed grant reported by the service itself is the same condition.
        denied = None
        self.request = lambda client, path, body=None, key=None: (
            {'scope': copy.deepcopy(self.scopes[self.g]), 'expires_at': time.time() - 1}
            if client.config['binding_id'] == self.g and path == '/binding' else serve(client, path, body, key))
        self.assertEqual(Client(cwd='A').degraded_profiles, [{'binding_id': self.g, 'reason': 'credential_expired'}])

    def test_fence_change_aborts_before_recall(self):
        a = Client(cwd='A')
        self.fence['permission_revision'] += 1
        with self.assertRaises(ClientError): a.rpc('recall', {'query': 'hello'})
        self.assertFalse(any(c[1] == '/mcp' for c in self.calls))


class MultiInstallerTests(unittest.TestCase):
    def test_second_binding_preserves_spool_rotate_revoke_and_generation(self):
        fixture = test_installer.InstallerTests()
        fixture.setUp()
        self.addCleanup(fixture.doCleanups)
        fixture.apply()
        legacy = fixture.home / '.local/state/remote-session/memory-capture'
        spool = State(legacy)
        with spool.locked(): spool.db.execute("INSERT INTO boundaries VALUES ('preserved','{}')")
        spool.close()
        before = (legacy / 'state.sqlite3').read_bytes()
        second = {**fixture.r, 'binding_id': uid(), 'client_id': uid(), 'request_id': uid()}
        with patch('installer.main.configure', return_value={'fixture': main.component('healthy')}):
            main.apply(fixture.home, second, fixture.files)
            root = json.loads((fixture.home / main.CONFIG).read_text())
            self.assertEqual(root['version'], 2)
            self.assertEqual(root['legacy_binding'], fixture.r['binding_id'])
            self.assertEqual((legacy / 'state.sqlite3').read_bytes(), before)
            main.apply(fixture.home, {**second, 'generation': 2, 'action': 'rotate'}, fixture.files)
            main.apply(fixture.home, {**second, 'generation': 3, 'action': 'revoke'}, fixture.files)
            root = json.loads((fixture.home / main.CONFIG).read_text())
            self.assertEqual(list(root['profiles']), [fixture.r['binding_id']])
            self.assertEqual((legacy / 'state.sqlite3').read_bytes(), before)
            with self.assertRaises(ValueError): main.apply(fixture.home, second, fixture.files)

    def test_report_names_credential_expiry_and_expired_sibling(self):
        fixture = test_installer.InstallerTests()
        fixture.setUp()
        self.addCleanup(fixture.doCleanups)
        fixture.apply()
        second = {**fixture.r, 'binding_id': uid(), 'client_id': uid(), 'request_id': uid()}
        with patch('installer.main.configure', return_value={'fixture': main.component('healthy')}), \
                patch.object(Client, 'request', side_effect=ClientError('unavailable')):
            report = main.apply(fixture.home, second, fixture.files)
            self.assertEqual(report['components']['credential']['expires_at'], second['credential']['expires_at'])
            self.assertEqual(report['degraded_profiles'], [])
            path = fixture.home / main.CONFIG
            root = json.loads(path.read_text())
            root['profiles'][fixture.r['binding_id']]['expires_at'] = int(time.time()) - 1
            path.write_text(json.dumps(root))
            report = main.apply(fixture.home, {**second, 'generation': 2, 'request_id': uid(), 'action': 'refresh'}, fixture.files)
            self.assertEqual(report['degraded_profiles'], [fixture.r['binding_id']])
            report = main.apply(fixture.home, {**fixture.r, 'generation': 2, 'request_id': uid(), 'action': 'refresh'}, fixture.files)
            self.assertEqual(report['components']['credential']['state'], 'not_installed')
            self.assertNotEqual(report['overall_state'], 'healthy')
